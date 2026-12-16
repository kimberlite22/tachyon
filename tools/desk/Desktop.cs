using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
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
            throw new InvalidOperationException("The desktop is busy or paused.");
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

sealed class Desktop(Pair pair)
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

    static bool ActiveRdp()
    {
        // WTSConnectState must be WTSActive and WTSClientProtocolType must be RDP.
        foreach (var info in new[] { 8, 16 })
        {
            if (!WTSQuerySessionInformation(IntPtr.Zero, Session, info, out var data, out int size)) return false;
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
        if (Session == 0 || WTSGetActiveConsoleSessionId() == Session || !ActiveRdp() ||
            pair.workerSid == pair.operatorSid || user.User?.Value != pair.workerSid ||
            new WindowsPrincipal(user).IsInRole(WindowsBuiltInRole.Administrator))
            throw new UnauthorizedAccessException("Only a separate standard user inside the paired RDP session can run the worker.");
        if (GetSystemMetrics(0) != 1280 || GetSystemMetrics(1) != 720)
            throw new InvalidOperationException("A 1280 by 720 remote desktop is required.");
    }

    readonly Turn turn = new();
    readonly object gate = new();
    readonly object commands = new();
    readonly Dictionary<string, AutomationElement> elements = new();
    HashSet<string> previous = new();
    IntPtr observed;
    int version;

    internal object View(JsonObject op, out byte[]? frame)
    {
        frame = null;
        string verb = op["viewer"]!.ToString();
        string? stamp = null;
        lock (gate)
        {
            switch (verb)
            {
                case "view":
                    frame = Input.Frame();
                    stamp = Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(frame));
                    if (stamp == op["stamp"]?.ToString()) frame = null;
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

    internal object Agent(JsonObject op)
    {
        string tool = op["tool"]!.ToString();
        string client = op["client"]?.ToString() ?? "";
        var args = op["args"]?.AsObject() ?? new JsonObject();
        lock (commands)
        {
            int revision;
            lock (gate)
            {
                if (tool == "status") return new { mode = turn.Mode, task = turn.Task, mine = client == turn.Owner, width = 1280, height = 720 };
                if (tool == "claim")
                {
                    bool acquired = turn.Claim(client, args["label"]?.ToString() ?? "");
                    if (acquired)
                    {
                        observed = IntPtr.Zero;
                        elements.Clear();
                        previous.Clear();
                    }
                    return new { acquired, task = turn.Task };
                }
                if (tool == "release")
                {
                    turn.Release(client);
                    return new { released = true };
                }
                revision = turn.Revision;
                turn.Check(client, revision);
            }
            if (tool != "perform") return Step(client, revision, tool, args);
            var actions = args["actions"]?.AsArray() ?? throw new ArgumentException("Missing actions.");
            if (actions.Count is < 1 or > 20) throw new ArgumentException("Supply 1 to 20 actions.");
            var completed = new List<object>();
            var clock = Stopwatch.StartNew();
            foreach (var item in actions)
            {
                try
                {
                    var step = item!.AsObject();
                    var key = step["tool"]!.ToString();
                    if (key is "capture" or "snapshot" or "windows" or "files" or "focus" || clock.ElapsedMilliseconds > 15000)
                        throw new InvalidOperationException("Read state outside batches and keep batches under 15 seconds.");
                    completed.Add(Step(client, revision, key, step));
                }
                catch (Exception e) { return new { completed, failedStep = completed.Count + 1, reason = e.Message }; }
            }
            return new { completed };
        }
    }

    object Step(string client, int revision, string tool, JsonObject a)
    {
        string Text(string key) => a[key]?.GetValue<string>() ?? throw new ArgumentException("Missing " + key);
        int Number(string key) => a[key]?.GetValue<int>() ?? throw new ArgumentException("Missing " + key);
        int ms = a["ms"]?.GetValue<int>() ?? (tool == "wait" ? 3000 : 0);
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
                    if (Controls(Foreground()).Any(c => !c.Current.IsPassword &&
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
                case "focus":
                    var handle = new IntPtr(Number("window"));
                    GetWindowThreadProcessId(handle, out uint id);
                    if (id == 0 || Process.GetProcessById((int)id).SessionId != Session)
                        throw new InvalidOperationException("Window is outside this desktop.");
                    if (IsIconic(handle)) ShowWindowAsync(handle, 9);
                    SetForegroundWindow(handle);
                    if (GetForegroundWindow() != handle)
                        throw new InvalidOperationException("Windows did not switch focus. Inspect the desktop.");
                    return Snapshot(false);
                case "open":
                    string app = Text("app");
                    if (!app.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) || app.StartsWith(@"\\") ||
                        (!Path.IsPathFullyQualified(app) && Path.GetFileName(app) != app))
                        throw new ArgumentException("Use an executable name or local absolute path.");
                    using (var process = Process.Start(new ProcessStartInfo(app) { UseShellExecute = false }))
                    {
                        return new { started = process?.Id, verified = false };
                    }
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
                    var value = (ValuePattern)c.GetCurrentPattern(ValuePattern.Pattern);
                    value.SetValue(Text("text"));
                    if (value.Current.Value != Text("text")) throw new InvalidOperationException("Value did not match.");
                    return new { verified = true };
                }
                if (tool != "click") throw new ArgumentException("Unsupported element action.");
                ((InvokePattern)c.GetCurrentPattern(InvokePattern.Pattern)).Invoke();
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

    static bool Inside(AutomationElement c, IntPtr hwnd)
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

    static IEnumerable<AutomationElement> Controls(AutomationElement root)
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
        elements.Clear();
        version++;
        var result = new List<object>();
        var next = new HashSet<string>();
        foreach (var c in Controls(root))
        {
            var props = c.Current;
            if (props.IsOffscreen || props.IsPassword) continue;
            string label = props.Name;
            if (label.Length > 240) label = label[..240];
            var role = props.LocalizedControlType;
            var bounds = props.BoundingRectangle;
            string fingerprint = $"{role} {label} {props.IsEnabled} {bounds}";
            next.Add(fingerprint);
            if (changes && previous.Contains(fingerprint)) continue;
            string id = $"{version}.{elements.Count + 1}";
            elements.Add(id, c);
            result.Add(new { id, role, label, enabled = props.IsEnabled });
        }
        var removed = changes ? previous.Except(next).ToArray() : Array.Empty<string>();
        previous = next;
        return new { window = observed.ToInt64(), controls = result, removed };
    }
}
