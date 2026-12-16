using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Automation;

namespace TachyonDesk;

sealed partial class Desktop
{
    [DllImport("user32.dll")] static extern IntPtr GetShellWindow();
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string className, string? name);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr wParam, IntPtr lParam,
        uint flags, uint timeout, out IntPtr result);

    // Foreground activation across input queues is asynchronous. Let the target
    // process its pending activation without holding the viewer's takeover lock.
    object Focus(string client, int revision, IntPtr window)
    {
        uint pid;
        lock (gate)
        {
            turn.Check(client, revision);
            CheckSession(pair);
            GetWindowThreadProcessId(window, out pid);
            if (pid == 0) throw new InvalidOperationException("Window is outside this desktop.");
            using var target = Process.GetProcessById((int)pid);
            if (target.SessionId != Session) throw new InvalidOperationException("Window is outside this desktop.");
            observed = IntPtr.Zero;
            if (IsIconic(window)) ShowWindowAsync(window, 9);
            SetForegroundWindow(window);
        }
        // WM_NULL, SMTO_BLOCK | SMTO_ABORTIFHUNG. Don't wait on a stalled window indefinitely.
        if (GetForegroundWindow() != window || IsIconic(window))
            SendMessageTimeout(window, 0, IntPtr.Zero, IntPtr.Zero, 3, 750, out _);
        lock (gate)
        {
            turn.Check(client, revision);
            CheckSession(pair);
            GetWindowThreadProcessId(window, out uint current);
            if (current != pid || GetForegroundWindow() != window || IsIconic(window))
                throw new InvalidOperationException("Windows did not switch focus. Inspect the desktop.");
            var snapshot = Snapshot(false);
            if (observed != window || GetForegroundWindow() != window)
            {
                observed = IntPtr.Zero;
                throw new InvalidOperationException("Focus changed while reading the window.");
            }
            return snapshot;
        }
    }

    static string CalculatorPath => Path.Combine(Environment.SystemDirectory, "calc.exe");

    internal static bool IsSystemCalculator(string app) =>
        app.Equals("calc.exe", StringComparison.OrdinalIgnoreCase) ||
        app.Equals(CalculatorPath, StringComparison.OrdinalIgnoreCase);

    // The Desk worker is the session's shell. The Windows Calculator launcher
    // starts a process but its packaged app cannot activate without Explorer.
    object OpenCalculator(string client, int revision)
    {
        Process? shell = null;
        lock (gate)
        {
            turn.Check(client, revision);
            CheckSession(pair);
            if (GetShellWindow() == IntPtr.Zero)
                shell = StartLocal(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe"));
        }
        using (shell)
        {
            if (shell != null)
            {
                try { shell.WaitForInputIdle(4000); }
                catch (InvalidOperationException) when (shell.HasExited) { }
                if (GetShellWindow() == IntPtr.Zero)
                    throw new InvalidOperationException("The Windows desktop is not ready for Calculator.");
            }
        }
        // calc.exe hands off to a different process. Confirm a real foreground
        // window in this session. Subscribe only during the launch.
        using var changed = new AutoResetEvent(false);
        AutomationFocusChangedEventHandler signal = (_, _) =>
        {
            try { changed.Set(); }
            catch (ObjectDisposedException) { } // An event was already in flight.
        };
        Automation.AddAutomationFocusChangedEventHandler(signal);
        try
        {
            int started;
            IntPtr previous;
            lock (gate)
            {
                turn.Check(client, revision);
                CheckSession(pair);
                previous = GetForegroundWindow();
                using var launcher = StartLocal(CalculatorPath);
                started = launcher.Id;
            }
            var deadline = Environment.TickCount64 + 8000;
            while (true)
            {
                lock (gate)
                {
                    turn.Check(client, revision);
                    var window = GetForegroundWindow();
                    if (window != IntPtr.Zero && window != previous && CalculatorWindow(window))
                        return new { started, verified = true, window = window.ToInt64() };
                }
                long remaining = deadline - Environment.TickCount64;
                if (remaining <= 0) throw new TimeoutException("No new Calculator window appeared. Inspect the desktop.");
                changed.WaitOne((int)remaining);
            }
        }
        finally { Automation.RemoveAutomationFocusChangedEventHandler(signal); }
    }

    static Process StartLocal(string path)
    {
        var process = Process.Start(new ProcessStartInfo(path) { UseShellExecute = false })
            ?? throw new InvalidOperationException("Windows did not start the application.");
        if (process.HasExited || process.SessionId == Session) return process;
        process.Dispose();
        throw new InvalidOperationException("The app opened outside this desktop. No input was sent.");
    }

    static bool CalculatorWindow(IntPtr window)
    {
        // An ApplicationFrameHost frame can own the app's CoreWindow.
        var child = FindWindowEx(window, IntPtr.Zero, "Windows.UI.Core.CoreWindow", null);
        GetWindowThreadProcessId(child != IntPtr.Zero ? child : window, out uint pid);
        if (pid == 0) return false;
        try
        {
            using var app = Process.GetProcessById((int)pid);
            return app.SessionId == Session &&
                (app.ProcessName.Equals("CalculatorApp", StringComparison.OrdinalIgnoreCase) ||
                 app.ProcessName.Equals("calc", StringComparison.OrdinalIgnoreCase));
        }
        catch (ArgumentException) { return false; } // The foreground process exited.
    }
}
