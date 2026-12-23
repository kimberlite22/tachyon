using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text.Json.Nodes;
using System.Threading;
using System.Windows.Automation;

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
    [DllImport("kernel32.dll")] static extern uint WTSGetActiveConsoleSessionId();
    [DllImport("wtsapi32.dll", EntryPoint = "WTSQuerySessionInformationW")]
    static extern bool WTSQuerySessionInformation(IntPtr server, int session, int info, out IntPtr data, out int size);
    [DllImport("wtsapi32.dll")] static extern void WTSFreeMemory(IntPtr data);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr window);
    [DllImport("user32.dll")] static extern bool ShowWindowAsync(IntPtr window, int command);
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr handle, out uint pid);

    static readonly int Session = Process.GetCurrentProcess().SessionId;
    static Desktop() { SetProcessDPIAware(); }

    static bool ActiveRdp(int session)
    {
        // WTSConnectState must be WTSActive and WTSClientProtocolType must be RDP.
        foreach (var info in new[] { 8, 16 })
        {
            if (!WTSQuerySessionInformation(IntPtr.Zero, session, info, out var data, out int size)) return false;
            try
            {
                if (info == 8 ? size < 4 || Marshal.ReadInt32(data) != 0 : size < 2 || Marshal.ReadInt16(data) != 2)
                    return false;
            }
            finally { WTSFreeMemory(data); }
        }
        return true;
    }

    internal static void CheckSession(Pair pair)
    {
        using var user = WindowsIdentity.GetCurrent();
        if (!ValidSession(pair, Session, WTSGetActiveConsoleSessionId(), ActiveRdp(Session), CurrentClient()) ||
            user.User?.Value != pair.workerSid ||
            new WindowsPrincipal(user).IsInRole(WindowsBuiltInRole.Administrator))
            throw new UnauthorizedAccessException("Desk input is only allowed in the paired, non-elevated background session.");
        if (GetSystemMetrics(0) != 1280 || GetSystemMetrics(1) != 720)
            throw new InvalidOperationException("A 1280 by 720 remote desktop is required.");
    }

    readonly Turn turn = new();
    readonly object gate = new();
    readonly object commands = new();
    Dictionary<string, AutomationElement> elements = new();
    Dictionary<string, (string id, string fingerprint)> previous = new();
    IntPtr observed;
    long nextElement;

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
                    turn.Switch(verb switch { "stop" => "stopped", "take" => "human", "pause" => "paused", _ => "agent" });
                    Input.Release();
                    observed = IntPtr.Zero;
                    elements.Clear();
                    break;
                case "down":
                case "wheel":
                    if (turn.Mode != "human")
                    {
                        turn.Switch("human");
                        Input.Release();
                        observed = IntPtr.Zero;
                        elements.Clear();
                    }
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
    JsonObject State(string client) => new()
    {
        ["mode"] = turn.Mode,
        ["task"] = turn.Task,
        ["occupied"] = turn.Owner != null,
        ["mine"] = client == turn.Owner,
        ["width"] = 1280,
        ["height"] = 720,
        ["session"] = Session,
        ["mainAccount"] = pair.SameLogin
    };

    internal object Agent(JsonObject op, int caller)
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
                    turn.Release(client);
                    return new { released = true };
                }
                revision = turn.Revision;
                turn.Check(client, revision);
                if (ownerPid != caller) throw new UnauthorizedAccessException("This request belongs to a different process.");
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
                if (outcome is JsonObject failure && failure.ContainsKey("editError")) return failure;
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
                    if (done is JsonObject failed && failed.ContainsKey("editError"))
                        return new { completed, failedStep = completed.Count + 1, reason = failed["editError"]?.ToString(),
                            outcome = failed, retryInput = false };
                    completed.Add(done);
                    // Later steps would act on whatever window happens to be in front.
                    if (done is JsonObject opened && opened["ready"]?.GetValue<bool>() == false)
                        return new { completed, failedStep = completed.Count, reason = opened["detail"]?.ToString() };
                }
                catch (Exception e) { return new { completed, failedStep = completed.Count + 1, reason = e.Message }; }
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

    object Step(string client, int revision, string tool, JsonObject a)
    {
        string Text(string key) => a[key]?.GetValue<string>() ?? throw new ArgumentException("Missing " + key);
        int Number(string key) => a[key]?.GetValue<int>() ?? throw new ArgumentException("Missing " + key);
        int ms = a["ms"]?.GetValue<int>() ?? tool switch { "wait" => 3000, "open" => 8000, _ => 0 };
        if (tool == "focus") return Focus(client, revision, new IntPtr(Number("window")));
        if (tool == "open")
        {
            string app = Text("app");
            if (ms is < 1 or > 15000) throw new ArgumentException("Wait 1 to 15000 ms for the app's window.");
            if (IsSystemCalculator(app)) return OpenCalculator(client, revision, ms);
            ValidateApp(app);
            return OpenApp(client, revision, app, ms);
        }
        if (tool == "wait")
        {
            string target = Text("text");
            if (target.Length == 0 || ms is < 1 or > 10000) throw new ArgumentException("Supply text and a timeout of 1 to 10000 ms.");
            var timer = Stopwatch.StartNew();
            do
            {
                lock (gate)
                {
                    turn.Check(client, revision);
                    if (GetForegroundWindow() != IntPtr.Zero && Controls(Foreground()).Any(c => !c.Current.IsPassword &&
                        c.Current.Name.Contains(target, StringComparison.OrdinalIgnoreCase)))
                        return new { verified = true, matched = target };
                }
                Thread.Sleep(125);
            } while (timer.ElapsedMilliseconds < ms);
            lock (gate) observed = IntPtr.Zero;
            throw new TimeoutException("Text did not appear in the foreground window.");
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
                    return new
                    {
                        foreground = GetForegroundWindow().ToInt64(),
                        windows = AutomationElement.RootElement.FindAll(TreeScope.Children, Condition.TrueCondition)
                        .Cast<AutomationElement>().Take(80).Select(w => new { id = w.Current.NativeWindowHandle, title = w.Current.Name }).ToArray()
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
                    return new { png, width = 1280, height = 720, window = observed.ToInt64() };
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
                        CheckTarget();
                        return MatchesEdit(text, value.Current.Value, c.Current.ClassName);
                    });
                }
                if (tool != "click") throw new ArgumentException("Unsupported element action.");
                if (!c.TryGetCurrentPattern(InvokePattern.Pattern, out var action) || action is not InvokePattern invoke)
                    throw new InvalidOperationException("This control does not support invocation.");
                CheckTarget();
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
                switch (tool)
                {
                    case "press": Input.Chord(Text("key"), ms); break;
                    case "type": Input.Text(Text("text")); break;
                    case "click": Input.Click(Number("x"), Number("y"), a["button"]?.ToString() ?? "left"); break;
                    case "scroll": Input.Scroll(Number("x"), Number("y"), Number("delta")); break;
                    case "drag": Input.Drag(Number("x"), Number("y"), Number("endX"), Number("endY")); break;
                    default: throw new ArgumentException("Unknown action or missing element.");
                }
            }
            return new { sent = tool, verified = false, windowChanged = observed != GetForegroundWindow() };
        }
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

    AutomationElement Foreground()
    {
        observed = GetForegroundWindow();
        GetWindowThreadProcessId(observed, out var pid);
        if (observed == IntPtr.Zero || pid == 0 || Process.GetProcessById((int)pid).SessionId != Session)
            throw new InvalidOperationException("No foreground window in this session.");
        return AutomationElement.FromHandle(observed);
    }

    internal static IEnumerable<AutomationElement> Controls(AutomationElement root)
    {
        var walker = TreeWalker.ControlViewWalker;
        var pending = new Queue<AutomationElement>();
        pending.Enqueue(root);
        int seen = 0;
        while (pending.Count > 0 && seen++ < 240)
        {
            var c = pending.Dequeue();
            yield return c;
            if (c.Current.IsPassword) continue;
            for (var child = walker.GetFirstChild(c); child != null && pending.Count + seen < 240; child = walker.GetNextSibling(child))
                pending.Enqueue(child);
        }
    }

    object Snapshot(bool changes)
    {
        var root = Foreground();
        var current = new Dictionary<string, AutomationElement>();
        var result = new List<object>();
        var next = new Dictionary<string, (string id, string fingerprint)>();
        foreach (var c in Controls(root))
        {
            var props = c.Current;
            if (props.IsOffscreen || props.IsPassword) continue;
            string label = props.Name;
            if (label.Length > 240) label = label[..240];
            var role = props.LocalizedControlType;
            var bounds = props.BoundingRectangle;
            string key = $"{observed}/{props.ProcessId}/{string.Join(".", c.GetRuntimeId())}";
            if (next.ContainsKey(key)) continue;
            string? state = null;
            if (props.ControlType == ControlType.Edit && c.TryGetCurrentPattern(ValuePattern.Pattern, out var value))
            {
                var text = ((ValuePattern)value).Current.Value;
                state = text.Length > 240 ? text[..240] : text;
            }
            else if (props.ControlType == ControlType.CheckBox && c.TryGetCurrentPattern(TogglePattern.Pattern, out var toggle))
                state = ((TogglePattern)toggle).Current.ToggleState.ToString();
            var focused = props.HasKeyboardFocus;
            string fingerprint = $"{role} {label} {props.IsEnabled} {bounds} {state} {focused}";
            string id = previous.TryGetValue(key, out var last) ? last.id : $"e{++nextElement}";
            current.Add(id, c);
            next.Add(key, (id, fingerprint));
            if (changes && last.fingerprint == fingerprint) continue;
            result.Add(new { id, role, label, enabled = props.IsEnabled, focused, state });
        }
        var removed = changes ? previous.Keys.Except(next.Keys).Select(key => previous[key].id).ToArray() : Array.Empty<string>();
        elements = current;
        previous = next;
        return new { window = observed.ToInt64(), controls = result, removed };
    }
}
