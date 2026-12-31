using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text.Json.Nodes;
using System.Threading;
using System.Windows.Automation;
using static TachyonDesk.WindowApi;

namespace TachyonDesk;

static partial class WindowApi
{
    delegate bool WindowVisitor(IntPtr window, IntPtr data);
    [DllImport("user32.dll")] static extern bool EnumWindows(WindowVisitor visit, IntPtr data);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr window, int attribute, out int value, int size);
    [DllImport("user32.dll", EntryPoint = "GetWindowTextW", CharSet = CharSet.Unicode)]
    static extern int GetWindowText(IntPtr window, char[] text, int max);

    [DllImport("user32.dll", EntryPoint = "GetWindowTextLengthW", CharSet = CharSet.Unicode)]
    static extern int GetWindowTextLength(IntPtr window);

    internal static string WindowTitle(IntPtr window)
    {
        var text = new char[GetWindowTextLength(window) + 1];
        int length = GetWindowText(window, text, text.Length);
        return new string(text, 0, length);
    }

    internal static bool Shown(IntPtr window) =>
        IsWindowVisible(window) && GetWindowRect(window, out var box) && box.Right > box.Left && box.Bottom > box.Top &&
        (DwmGetWindowAttribute(window, 14, out int cloaked, sizeof(int)) != 0 || cloaked == 0);

    // Visible, uncloaked, non-empty top-level windows on this session's desktop.
    internal static List<IntPtr> ShownWindows()
    {
        var shown = new List<IntPtr>();
        EnumWindows((window, _) =>
        {
            if (Shown(window)) shown.Add(window);
            return true;
        }, IntPtr.Zero);
        return shown;
    }
}

// An app counts as open only once a visible top-level window of it exists in this session.
// A launcher's process ID proves nothing: many launchers hand off to another process and exit.
sealed partial class Desktop
{
    sealed record Seen(IntPtr Window, int Pid, string Process, string Title);

    // An ApplicationFrameHost frame can own the app's CoreWindow.
    static uint AppProcess(IntPtr window)
    {
        var child = FindWindowEx(window, IntPtr.Zero, "Windows.UI.Core.CoreWindow", null);
        GetWindowThreadProcessId(child != IntPtr.Zero ? child : window, out uint pid);
        return pid;
    }

    static Seen? Inspect(IntPtr window)
    {
        uint pid = AppProcess(window);
        if (pid == 0) return null;
        try
        {
            using var owner = Process.GetProcessById((int)pid);
            if (owner.SessionId != Session) return null;
            return new Seen(window, (int)pid, owner.ProcessName, WindowTitle(window));
        }
        catch (Exception e) when (e is ArgumentException or InvalidOperationException) { return null; }
    }

    // The launched process itself, or a new window of an app with the same name. Packaged stubs
    // such as notepad.exe hand off to an app process of that name.
    internal static bool OpensApp(string app, int started, int pid, string process, bool fresh) =>
        pid == started || (fresh && Path.GetFileNameWithoutExtension(app).Equals(process, StringComparison.OrdinalIgnoreCase));

    static void Wake(AutoResetEvent changed)
    {
        try { changed.Set(); }
        catch (ObjectDisposedException) { } // An event was already in flight.
    }

    static JsonObject Ready(int started, Seen window, IntPtr foreground) => new()
    {
        ["started"] = started,
        ["ready"] = true,
        ["verified"] = true,
        ["window"] = window.Window.ToInt64(),
        ["title"] = window.Title,
        ["process"] = window.Process,
        ["foreground"] = window.Window == foreground
    };

    static JsonObject NoWindow(string app, Process launcher, int patience, IReadOnlySet<IntPtr> before)
    {
        launcher.Refresh();
        bool running = !launcher.HasExited;
        var result = new JsonObject
        {
            ["started"] = launcher.Id,
            ["ready"] = false, ["attempted"] = true, ["delivery"] = "sent", ["retryInput"] = false,
            ["verified"] = false,
            ["state"] = "launched_no_window",
            ["detail"] = $"{Path.GetFileName(app)} launched as process {launcher.Id}, but no visible window of it appeared within {patience} ms.",
            ["launcherRunning"] = running
        };
        if (!running) result["launcherExitCode"] = launcher.ExitCode;
        var others = new JsonArray();
        foreach (var w in ShownWindows().Where(w => !before.Contains(w)).Select(Inspect).OfType<Seen>())
            others.Add(new JsonObject { ["window"] = w.Window.ToInt64(), ["title"] = w.Title, ["process"] = w.Process });
        if (others.Count > 0) result["otherNewWindows"] = others;
        return result;
    }

    // Calculator hands off to a packaged app. Only a new foreground Calculator
    // window proves readiness. Other apps can open without taking focus.
    object OpenApp(string client, int revision, string app, int patience, Action mark)
    {
        bool calculator = IsSystemCalculator(app);
        if (calculator) app = CalculatorPath;
        using var changed = new AutoResetEvent(false);
        AutomationFocusChangedEventHandler focus = (_, _) => Wake(changed);
        AutomationEventHandler opened = (_, _) => Wake(changed);
        Automation.AddAutomationFocusChangedEventHandler(focus);
        Process? launcher = null;
        try
        {
            if (calculator) PrepareCalculator(client, revision, changed);
            else Automation.AddAutomationEventHandler(WindowPattern.WindowOpenedEvent, AutomationElement.RootElement, TreeScope.Children, opened);
            HashSet<IntPtr> before;
            IntPtr previous;
            lock (gate)
            {
                turn.Check(client, revision);
                CheckSession(pair);
                before = ShownWindows().ToHashSet();
                previous = GetForegroundWindow();
                mark();
                launcher = StartLocal(app);
            }
            int started = launcher.Id;
            var deadline = Environment.TickCount64 + patience;
            while (true)
            {
                long remaining;
                lock (gate)
                {
                    turn.Check(client, revision);
                    var foreground = GetForegroundWindow();
                    Seen? found;
                    if (calculator)
                        found = foreground != IntPtr.Zero && foreground != previous && CalculatorWindow(foreground)
                            ? Inspect(foreground) : null;
                    else
                        found = ShownWindows().Select(Inspect).OfType<Seen>()
                            .Where(w => OpensApp(app, started, w.Pid, w.Process,
                                !before.Contains(w.Window) || (w.Window == foreground && foreground != previous)))
                            .OrderByDescending(w => w.Window == foreground).FirstOrDefault();
                    if (found != null) return Ready(started, found, foreground);
                    remaining = deadline - Environment.TickCount64;
                    if (remaining <= 0) return NoWindow(app, launcher, patience, before);
                }
                // Background windows can appear without either automation event.
                changed.WaitOne((int)(calculator ? remaining : Math.Min(remaining, 500)));
            }
        }
        finally
        {
            launcher?.Dispose();
            Automation.RemoveAutomationFocusChangedEventHandler(focus);
            if (!calculator) Automation.RemoveAutomationEventHandler(WindowPattern.WindowOpenedEvent, AutomationElement.RootElement, opened);
        }
    }
}
