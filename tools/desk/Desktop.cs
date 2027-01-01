using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text.Json.Nodes;
using System.Threading;
using System.Windows.Automation;
using static TachyonDesk.WindowApi;

namespace TachyonDesk;

// A viewer action invalidates the entire pending batch, including anything after a wait.
sealed class Turn
{
    internal string Mode { get; private set; } = "agent";
    internal string Task { get; private set; } = "";
    internal string? Owner { get; private set; }
    internal int Revision { get; private set; }

    internal bool Claim(string client, string label)
    {
        if (Mode != "agent" || (Owner != null && Owner != client))
            throw new DeskBusy();
        if (string.IsNullOrWhiteSpace(client) || string.IsNullOrWhiteSpace(label) || label.Length > 48 || label.Any(char.IsControl))
            throw new ArgumentException("Supply a short task label.");
        bool acquired = Owner == null;
        Owner = client;
        Task = label;
        return acquired;
    }

    internal void Check(string client, int revision)
    {
        if (Mode != "agent" || Owner != client || Revision != revision)
            throw new InvalidOperationException("Desktop control changed. Stop and read status.");
    }

    internal void Release(string client)
    {
        if (client != Owner) return;
        Owner = null;
        Task = "";
        Revision++;
    }

    internal void Switch(string mode)
    {
        Mode = mode;
        if (mode == "stopped" && Owner != null) Release(Owner);
        Revision++;
    }
}

sealed partial class Desktop(Pair pair)
{
    [DllImport("user32.dll")] static extern bool SetProcessDPIAware();

    static readonly int Session = Process.GetCurrentProcess().SessionId;
    static Desktop() { SetProcessDPIAware(); }

    internal static void CheckSession(Pair pair) => CheckPairedSession(pair, false);

    internal static void CheckApprovedSession(Pair pair) => CheckPairedSession(pair, true);

    static void CheckPairedSession(Pair pair, bool approvedApp)
    {
        using var user = WindowsIdentity.GetCurrent();
        if (!ValidSession(pair, Session, SessionList.ConsoleId(), SessionList.ActiveRdp(Session), CurrentClient()) ||
            user.User?.Value != pair.workerSid || (approvedApp && !pair.SameLogin) ||
            new WindowsPrincipal(user).IsInRole(WindowsBuiltInRole.Administrator) != approvedApp)
            throw new UnauthorizedAccessException(approvedApp ? "The approved app requires its paired administrator session."
                : "Desk input is only allowed in the paired, non-elevated background session.");
        if (GetSystemMetrics(0) != Input.Width || GetSystemMetrics(1) != Input.Height)
            throw new InvalidOperationException($"A {Input.Width} by {Input.Height} remote desktop is required.");
    }

    readonly Turn turn = new();
    readonly object gate = new();
    readonly object commands = new();
    Dictionary<string, AutomationElement> elements = new();
    Dictionary<string, (string id, string fingerprint)> previous = new();
    IntPtr observed, snapshotWindow;
    long nextElement;
    AdminApp? admin;

    void EndAdmin()
    {
        admin?.Stop();
        admin = null;
    }

    void SwitchViewer(string mode)
    {
        EndAdmin();
        turn.Switch(mode);
        Input.Release();
        observed = IntPtr.Zero;
        elements.Clear();
    }

    internal object View(JsonObject op, out byte[]? frame)
    {
        frame = null;
        string verb = op["viewer"]!.ToString();
        string? stamp = null;
        lock (gate)
        {
            lastActivity = Environment.TickCount64;
            switch (verb)
            {
                case "view":
                    frame = Input.Frame(op["stamp"]?.ToString(), out stamp);
                    break;
                case "leave": if (turn.Mode != "human") break; goto case "pause";
                case "stop":
                case "take":
                case "pause":
                case "resume":
                    SwitchViewer(verb switch { "stop" => "stopped", "take" => "human", "pause" => "paused", _ => "agent" });
                    break;
                case "down":
                case "wheel":
                    if (turn.Mode != "human") SwitchViewer("human");
                    goto case "move";
                case "key":
                case "move":
                case "up":
                    if (turn.Mode != "human") throw new InvalidOperationException("Take control before sending input.");
                    Input.Viewer(verb, op);
                    break;
                default: throw new ArgumentException("Unknown viewer action.");
            }
            return new { mode = turn.Mode, task = turn.Task, pixels = frame?.Length ?? 0, stamp };
        }
    }

    // Read under gate so a claim reports the same ownership and mode that it acquired.
    JsonObject State(string client)
    {
        var state = new JsonObject
        {
            ["mode"] = turn.Mode,
            ["task"] = turn.Task,
            ["occupied"] = turn.Owner != null,
            ["mine"] = client == turn.Owner,
            ["width"] = Input.Width,
            ["height"] = Input.Height,
            ["session"] = Session,
            ["mainAccount"] = pair.SameLogin,
            ["accountSharing"] = Pool.Sharing(pair.SameLogin),
            ["workerBuild"] = Pool.Build
        };
        if (client == turn.Owner && admin != null) state["administrator"] = admin.Status();
        return state;
    }

    internal object Agent(JsonObject op, int caller, Action<AdminApp>? retain = null)
    {
        string tool = op["tool"]!.ToString();
        string client = op["client"]?.ToString() ?? "";
        var args = op["args"]?.AsObject() ?? new JsonObject();
        lock (commands)
        {
            int revision;
            lock (gate)
            {
                if (tool == "status") return State(client);
                lastActivity = Environment.TickCount64;
                if (tool == "claim")
                {
                    bool acquired = turn.Claim(client, args["label"]?.ToString() ?? "");
                    if (acquired)
                    {
                        ownerPid = caller;
                        observed = IntPtr.Zero;
                        elements.Clear();
                        previous.Clear();
                    }
                    var state = State(client);
                    state["acquired"] = acquired;
                    return state;
                }
                if (tool == "release")
                {
                    if (turn.Owner == client) EndAdmin();
                    turn.Release(client);
                    return new { released = true };
                }
                revision = turn.Revision;
                turn.Check(client, revision);
                if (ownerPid != caller) throw new UnauthorizedAccessException("This request belongs to a different process.");
                if (admin?.Pending == true && tool is not ("listen" or "files"))
                    throw new InvalidOperationException("The private approval viewer is active. Desktop input and capture resume after the decision. desk_status reports progress.");
            }
            if (tool == "listen")
            {
                var clip = LocalLink.Listen(pair, args["ms"]?.GetValue<int>() ?? 2000);
                lock (gate) turn.Check(client, revision);
                return clip;
            }
            if (tool != "perform")
            {
                var outcome = Step(client, revision, tool, args);
                if (outcome is JsonObject failure && Failure(failure) != null) return failure;
                if (outcome is JsonObject pending && pending["pendingApproval"] != null)
                {
                    if (admin is { } app) retain?.Invoke(app);
                    return pending;
                }
                if (Mcp.BatchTools.Contains(tool))
                    return WithChanges(client, revision, outcome);
                return outcome;
            }
            var actions = args["actions"]?.AsArray() ?? throw new ArgumentException("Missing actions.");
            if (actions.Count is < 1 or > 20) throw new ArgumentException("Supply 1 to 20 actions.");
            var completed = new List<object>();
            for (int i = 0; i < actions.Count; i++)
            {
                try { ValidateAction(actions[i]?.AsObject() ?? throw new ArgumentException("Missing action.")); }
                catch (Exception e) { return new { completed, failedStep = i + 1, reason = e.Message, preflight = true }; }
            }
            var clock = Stopwatch.StartNew();
            foreach (var item in actions)
            {
                try
                {
                    var step = item!.AsObject();
                    var key = step["tool"]!.ToString();
                    if (clock.ElapsedMilliseconds > 15000)
                        throw new InvalidOperationException("The 15-second limit for starting another action has passed.");
                    var done = Step(client, revision, key, step);
                    if (done is JsonObject failed && Failure(failed) is { } problem)
                        return new { completed, failedStep = completed.Count + 1, reason = problem,
                            outcome = failed, retryInput = false };
                    completed.Add(done);
                    // Later steps would act on whatever window happens to be in front.
                    if (done is JsonObject pending && pending["pendingApproval"] != null)
                    {
                        if (admin is { } app) retain?.Invoke(app);
                        return new { completed, pendingStep = completed.Count, pendingApproval = true, retryInput = false };
                    }
                    if (done is JsonObject opened && opened["ready"]?.GetValue<bool>() == false)
                        return new { completed, failedStep = completed.Count, reason = opened["detail"]?.ToString(),
                            delivery = "sent", retryInput = false };
                }
                catch (Exception e) { return new { completed, failedStep = completed.Count + 1, reason = e.Message,
                    delivery = "notAttempted", retryInput = false }; }
            }
            return WithChanges(client, revision, new { completed });
        }
    }

    // A failed observation must never turn a completed input into a retryable input failure.
    object WithChanges(string client, int revision, object outcome)
    {
        lock (gate)
        {
            try
            {
                turn.Check(client, revision);
                CheckSession(pair);
                var after = Snapshot(true);
                return new { outcome, changes = after };
            }
            catch (Exception e)
            {
                observed = IntPtr.Zero;
                return new { outcome, observationError = e.Message, retryInput = false };
            }
        }
    }

    static string? Failure(JsonObject result) => (result["editError"] ?? result["inputError"])?.ToString();

    object Step(string client, int revision, string tool, JsonObject a) =>
        Deliver(tool, mark => DispatchStep(client, revision, tool, a, mark));

    object DispatchStep(string client, int revision, string tool, JsonObject a, Action mark)
    {
        string Text(string key) => a[key]?.GetValue<string>() ?? throw new ArgumentException("Missing " + key);
        int Number(string key) => a[key]?.GetValue<int>() ?? throw new ArgumentException("Missing " + key);
        int ms = Duration(a, tool);
        if (tool == "focus") return Focus(client, revision, new IntPtr(Number("window")));
        if (tool == "open")
        {
            string app = Text("app");
            if (Administrator(a))
            {
                app = AdminApp.ValidatePath(app);
                lock (gate)
                {
                    turn.Check(client, revision);
                    CheckSession(pair);
                    if (admin?.Busy == true)
                        throw new InvalidOperationException("An administrator app is pending or active. Close it or release this Desk before requesting another.");
                    admin = AdminApp.Start(pair, app);
                    observed = IntPtr.Zero;
                    return new JsonObject { ["ready"] = false, ["pendingApproval"] = true, ["retryInput"] = false };
                }
            }
            ValidateOpen(app, ms);
            return OpenApp(client, revision, app, ms, mark);
        }
        if (tool == "wait")
        {
            string target = Text("text");
            ValidateWait(target, ms);
            bool found = WaitForText(ms, budget =>
            {
                lock (gate)
                {
                    turn.Check(client, revision);
                    var foreground = GetForegroundWindow();
                    if (foreground == IntPtr.Zero) return (null, false);
                    try
                    {
                        bool matched = false;
                        var scan = ReadControls(foreground, c => c.Current.Name.Contains(target, StringComparison.OrdinalIgnoreCase)
                            ? () => matched = true : null, budget, () => matched);
                        return (scan, matched);
                    }
                    catch (FocusChanged)
                    {
                        // A launcher handing off to its window is expected during a wait.
                        turn.Check(client, revision);
                        return (null, false);
                    }
                }
            }, out bool partial);
            if (found) return new { verified = true, matched = target };
            lock (gate) observed = IntPtr.Zero;
            throw new TimeoutException(partial
                ? "Text was not found in an incomplete accessibility scan. Some controls were not checked."
                : "Text did not appear in the foreground window.");
        }
        lock (gate)
        {
            turn.Check(client, revision);
            CheckSession(pair);
            switch (tool)
            {
                case "files":
                    return Exchange.Run(a);
                case "windows":
                    var windows = AutomationElement.RootElement.FindAll(TreeScope.Children, Condition.TrueCondition);
                    var rows = new List<object>();
                    int skipped = 0;
                    foreach (AutomationElement w in windows.Cast<AutomationElement>().Take(80))
                    {
                        try { rows.Add(new { id = w.Current.NativeWindowHandle, title = w.Current.Name }); }
                        catch (Exception ex) when (ex is ElementNotAvailableException or COMException or InvalidOperationException)
                        { skipped++; }
                    }
                    return new
                    {
                        foreground = GetForegroundWindow().ToInt64(), windows = rows, total = windows.Count,
                        truncated = windows.Count > 80, skipped
                    };
                case "snapshot": return Snapshot(a["changes"]?.GetValue<bool>() ?? false);
                case "capture":
                    observed = GetForegroundWindow();
                    var png = Input.Png();
                    if (observed != GetForegroundWindow())
                    {
                        observed = IntPtr.Zero;
                        throw new InvalidOperationException("Focus changed during capture. Capture again.");
                    }
                    return new { png, width = Input.Width, height = Input.Height, window = observed.ToInt64() };
            }
            if (observed == IntPtr.Zero || observed != GetForegroundWindow())
                throw new InvalidOperationException("The foreground window changed. Read snapshot or capture first.");
            if (a["element"] != null)
            {
                if (!elements.TryGetValue(Text("element"), out var c) || c.Current.IsPassword || !c.Current.IsEnabled ||
                    c.Current.IsOffscreen || !Inside(c, observed))
                    throw new InvalidOperationException("Control unavailable. Refresh snapshot.");
                if (tool == "fill")
                {
                    string text = Text("text");
                    if (!c.TryGetCurrentPattern(ValuePattern.Pattern, out var pattern) ||
                        pattern is not ValuePattern value || value.Current.IsReadOnly)
                        throw new InvalidOperationException("This control does not support editable values.");
                    CheckTarget();
                    return WriteEdit(() => value.SetValue(text), () =>
                    {
                        try { CheckTarget(); }
                        catch (Exception) { throw new TargetLost(); }
                        return MatchesEdit(text, value.Current.Value, c.Current.ClassName);
                    });
                }
                if (tool != "click") throw new ArgumentException("Unsupported element action.");
                if (!c.TryGetCurrentPattern(InvokePattern.Pattern, out var action) || action is not InvokePattern invoke)
                    throw new InvalidOperationException("This control does not support invocation.");
                CheckTarget();
                mark();
                invoke.Invoke();

                void CheckTarget()
                {
                    turn.Check(client, revision);
                    CheckSession(pair);
                    if (c.Current.IsPassword || !c.Current.IsEnabled || c.Current.IsOffscreen ||
                        !Inside(c, observed) || observed != GetForegroundWindow())
                        throw new InvalidOperationException("Control unavailable. Refresh snapshot.");
                }
            }
            else
            {
                ValidateAction(a, tool);
                if (admin != null && admin.Owns(observed))
                    return admin.Send(tool, a, observed, mark);
                mark();
                switch (tool)
                {
                    case "press": Input.Chord(Text("key"), ms); break;
                    case "type": Input.Text(Text("text")); break;
                    case "click": Input.Click(Number("x"), Number("y"), Button(a)); break;
                    case "scroll": Input.Scroll(Number("x"), Number("y"), Number("delta")); break;
                    case "drag": Input.Drag(Number("x"), Number("y"), Number("endX"), Number("endY")); break;
                    default: throw new ArgumentException("Unknown action or missing element.");
                }
            }
            return new { sent = tool, verified = false, windowChanged = observed != GetForegroundWindow() };
        }
    }

    internal static bool WaitForText(int ms, Func<int, (ControlScan? scan, bool matched)> probe, out bool partial)
    {
        var timer = Stopwatch.StartNew();
        partial = false;
        do
        {
            var (scan, matched) = probe((int)Math.Clamp(ms - timer.ElapsedMilliseconds, 1, ControlScan.Budget));
            if (matched) return true;
            partial |= scan == null || scan.Partial;
            // A native call can outlive its timeout. Leave the other slot for a different window.
            if (scan != null && (scan.Busy || scan.TimedOut)) break;
            Thread.Sleep(125);
        } while (timer.ElapsedMilliseconds < ms);
        return false;
    }

    internal static bool MatchesEdit(string expected, string actual, string className)
    {
        if (expected == actual) return true;
        // Rich Edit exposes its final paragraph mark even in an empty document.
        // Strip just that mark, preserving user-entered newlines and whitespace.
        static string Lines(string text) => text.Replace("\r\n", "\n").Replace('\r', '\n');
        var target = Lines(expected);
        return Lines(actual) == target ||
            (actual.EndsWith('\r') && className.StartsWith("RichEdit", StringComparison.OrdinalIgnoreCase) &&
             Lines(actual[..^1]) == target);
    }

    internal static bool Inside(AutomationElement c, IntPtr hwnd)
    {
        var root = AutomationElement.FromHandle(hwnd);
        for (int i = 0; i < 48 && c != null; i++, c = TreeWalker.ControlViewWalker.GetParent(c))
            if (Automation.Compare(c, root)) return true;
        return false;
    }

    sealed class FocusChanged() : InvalidOperationException("Focus changed during the read.");

    ControlScan ReadControls(IntPtr window, Func<AutomationElement, Action?> inspect, int ms = ControlScan.Budget, Func<bool>? done = null)
    {
        GetWindowThreadProcessId(window, out var pid);
        if (window == IntPtr.Zero || pid == 0) throw new FocusChanged();
        using var owner = Process.GetProcessById((int)pid);
        if (owner.SessionId != Session) throw new InvalidOperationException("Window outside this session.");
        int revision = turn.Revision;
        void Check()
        {
            lock (gate)
            {
                if (turn.Revision != revision) throw new InvalidOperationException("Desktop control changed during the read.");
                if (GetForegroundWindow() != window) throw new FocusChanged();
            }
        }
        var scan = new ControlScan();
        if (observed != window) observed = IntPtr.Zero;
        // The command lock still serializes agent calls. Let the viewer take over.
        Monitor.Exit(gate);
        try { scan.Read(window, Check, inspect, ms, done); }
        finally { Monitor.Enter(gate); }
        Check();
        CheckSession(pair);
        if (scan.Visited > 0) observed = window;
        return scan;
    }

    internal static string Stamp(string? text) =>
        text == null ? "-" : text.Length + "/" + StringComparer.Ordinal.GetHashCode(text);

    object Snapshot(bool changes)
    {
        var window = GetForegroundWindow();
        var current = new Dictionary<string, AutomationElement>();
        var result = new List<JsonObject>();
        var next = new Dictionary<string, (string id, string fingerprint)>();
        var scan = ReadControls(window, c =>
        {
            var props = c.Current;
            if (props.IsOffscreen || props.IsPassword) return null;
            string label = props.Name;
            var role = props.LocalizedControlType;
            var bounds = props.BoundingRectangle;
            string key = $"{window}/{props.ProcessId}/{string.Join(".", c.GetRuntimeId())}";
            string? state = null;
            bool enabled = props.IsEnabled;
            bool invoke = enabled && c.GetCurrentPropertyValue(AutomationElement.IsInvokePatternAvailableProperty) is true;
            bool fill = false;
            if (c.TryGetCurrentPattern(ValuePattern.Pattern, out var value))
            {
                var edit = ((ValuePattern)value).Current;
                fill = enabled && !edit.IsReadOnly;
                if (props.ControlType == ControlType.Edit) state = edit.Value;
            }
            if (props.ControlType == ControlType.CheckBox && c.TryGetCurrentPattern(TogglePattern.Pattern, out var toggle))
                state = ((TogglePattern)toggle).Current.ToggleState.ToString();
            var focused = props.HasKeyboardFocus;
            string fingerprint = $"{role} {Stamp(label)} {enabled} {bounds} {Stamp(state)} {focused} {invoke} {fill}";
            var row = new JsonObject { ["role"] = role, ["enabled"] = enabled, ["focused"] = focused };
            row["label"] = ControlScan.Clip(row, "label", label);
            row["state"] = ControlScan.Clip(row, "state", state);
            var actions = new JsonArray();
            if (invoke) actions.Add("click");
            if (fill) actions.Add("fill");
            row["actions"] = actions;
            return () =>
            {
                if (next.ContainsKey(key)) return;
                string id = previous.TryGetValue(key, out var last) ? last.id : $"e{++nextElement}";
                current.Add(id, c);
                next.Add(key, (id, fingerprint));
                if (changes && last.fingerprint == fingerprint) return;
                row["id"] = id;
                result.Add(row);
            };
        });
        if (GetForegroundWindow() != window)
        {
            observed = IntPtr.Zero;
            throw new InvalidOperationException("Focus changed during snapshot.");
        }
        var removed = changes && !scan.Partial
            ? previous.Keys.Except(next.Keys).Select(key => previous[key].id).ToArray() : Array.Empty<string>();
        int expired = 0;
        if (scan.Partial && snapshotWindow == window)
            expired = KeepUnseen(previous, elements, next, current);
        snapshotWindow = window;
        elements = current;
        previous = next;
        return new { window = window.ToInt64(), controls = result, removed, expired, coverage = scan.Coverage };
    }

    // Retain same-window IDs on incomplete reads. Live actions still recheck
    // ownership, focus, password status, visibility and supported patterns.
    internal static int KeepUnseen<T>(Dictionary<string, (string id, string fingerprint)> old,
        Dictionary<string, T> elements, Dictionary<string, (string id, string fingerprint)> next,
        Dictionary<string, T> current)
    {
        int expired = 0;
        foreach (var (key, entry) in old)
        {
            if (next.ContainsKey(key) || !elements.TryGetValue(entry.id, out var element)) continue;
            if (next.Count >= ControlScan.Limit) { expired++; continue; }
            next.Add(key, entry);
            current.Add(entry.id, element);
        }
        return expired;
    }
}
