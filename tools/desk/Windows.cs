using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Automation;
using Microsoft.Win32;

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

    int calculatorShellPid;

    void StartCalculatorShell()
    {
        // This is a secondary desktop for an already signed-in user. Explorer
        // must not replay the user's Run entries or Startup folder. Scope its
        // normal startup markers to this RDP session only, never the console.
        CheckSession(pair);
        using var sessions = Registry.CurrentUser.OpenSubKey(
            @"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo", writable: true)
            ?? throw new InvalidOperationException("Windows shell session information is unavailable.");
        using var current = sessions.CreateSubKey(Session.ToString(System.Globalization.CultureInfo.InvariantCulture),
            true, RegistryOptions.Volatile);
        using var run = current.CreateSubKey("RunStuffHasBeenRun", true, RegistryOptions.Volatile);
        using var startup = current.CreateSubKey("StartupHasBeenRun", true, RegistryOptions.Volatile);
        using var shell = StartLocal(Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe"));
        calculatorShellPid = shell.Id;
    }

    // The Desk worker is the session's shell. The Windows Calculator launcher
    // starts a process but its packaged app cannot activate without Explorer.
    object OpenCalculator(string client, int revision)
    {
        // Explorer's first input idle can precede its desktop window. Subscribe
        // before launch and recheck the actual window after each focus event.
        using var changed = new AutoResetEvent(false);
        AutomationFocusChangedEventHandler signal = (_, _) =>
        {
            try { changed.Set(); }
            catch (ObjectDisposedException) { } // An event was already in flight.
        };
        IntPtr WaitForWindow(Func<IntPtr> find, int timeout, string error)
        {
            var deadline = Environment.TickCount64 + timeout;
            while (true)
            {
                lock (gate)
                {
                    turn.Check(client, revision);
                    var window = find();
                    if (window != IntPtr.Zero) return window;
                }
                long remaining = deadline - Environment.TickCount64;
                if (remaining <= 0) throw new TimeoutException(error);
                changed.WaitOne((int)remaining);
            }
        }

        Automation.AddAutomationFocusChangedEventHandler(signal);
        try
        {
            lock (gate)
            {
                turn.Check(client, revision);
                CheckSession(pair);
                if (GetShellWindow() == IntPtr.Zero) StartCalculatorShell();
            }
            WaitForWindow(GetShellWindow, 5000, "The Windows desktop is not ready for Calculator.");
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
            // calc.exe hands off to a different process. Confirm a real foreground
            // window in this session instead of treating the launcher's PID as success.
            var window = WaitForWindow(() =>
            {
                var active = GetForegroundWindow();
                return active != IntPtr.Zero && active != previous && CalculatorWindow(active) ? active : IntPtr.Zero;
            }, 8000, "No new Calculator window appeared. Inspect the desktop.");
            return new { started, verified = true, window = window.ToInt64() };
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
