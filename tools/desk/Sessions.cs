using System;
using System.Diagnostics;
using System.IO.Pipes;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Threading;
using System.Windows.Automation;
using Microsoft.Win32.SafeHandles;
using static TachyonDesk.WindowApi;

namespace TachyonDesk;

sealed partial class Desktop
{
    [DllImport("kernel32.dll")] static extern bool GetNamedPipeClientSessionId(SafePipeHandle pipe, out uint session);
    [DllImport("kernel32.dll")] static extern bool GetNamedPipeServerSessionId(SafePipeHandle pipe, out uint session);
    [DllImport("kernel32.dll")] static extern bool GetNamedPipeServerProcessId(SafePipeHandle pipe, out int pid);
    [DllImport("kernel32.dll")] static extern bool GetNamedPipeClientProcessId(SafePipeHandle pipe, out int pid);
    [DllImport("kernel32.dll")] static extern IntPtr GetConsoleWindow();
    [DllImport("kernel32.dll")] static extern bool FreeConsole();
    [DllImport("user32.dll", SetLastError = true)] static extern bool ExitWindowsEx(uint flags, uint reason);

    internal static string CurrentClient() => SessionList.ClientName(Session);

    internal static bool ValidSession(Pair pair, int session, uint console, bool rdp, string name) =>
        session > 0 && console != session && rdp &&
        (pair.operatorSid != pair.workerSid || (pair.SameLogin && string.Equals(name, pair.client, StringComparison.OrdinalIgnoreCase)));

    internal static void RequireOperator(Pair p)
    {
        using var owner = WindowsIdentity.GetCurrent();
        if (owner.User?.Value != p.operatorSid || Session == 0 || Session != SessionList.ConsoleId())
            throw new UnauthorizedAccessException("Run the desktop client from your Windows console login.");
    }

    internal static void ValidateServer(NamedPipeClientStream connection, Pair p)
    {
        RequireOperator(p);
        if (!GetNamedPipeServerSessionId(connection.SafePipeHandle, out uint id) ||
            !ValidSession(p, (int)id, SessionList.ConsoleId(), SessionList.ActiveRdp((int)id), SessionList.ClientName((int)id)))
            throw new UnauthorizedAccessException("This pipe is not connected to the expected remote session.");
    }

    internal static int ServerProcess(NamedPipeClientStream connection) =>
        GetNamedPipeServerProcessId(connection.SafePipeHandle, out int pid) ? pid : 0;

    internal static bool IsWorker(NamedPipeServerStream connection, Pair p, int worker) =>
        worker > 0 && FromDesk(connection, p) &&
        GetNamedPipeClientProcessId(connection.SafePipeHandle, out int pid) && pid == worker;

    internal static bool IsConsoleServer(NamedPipeClientStream connection) =>
        GetNamedPipeServerSessionId(connection.SafePipeHandle, out uint id) &&
        id != 0 && id != Session && id == SessionList.ConsoleId();

    internal static bool FromDesk(NamedPipeServerStream connection, Pair p) =>
        GetNamedPipeClientSessionId(connection.SafePipeHandle, out uint id) &&
        ValidSession(p, (int)id, SessionList.ConsoleId(), SessionList.ActiveRdp((int)id), SessionList.ClientName((int)id));

    internal static int OperatorProcess(NamedPipeServerStream connection)
    {
        if (!GetNamedPipeClientSessionId(connection.SafePipeHandle, out uint id) ||
            id != SessionList.ConsoleId() || id == Session ||
            !GetNamedPipeClientProcessId(connection.SafePipeHandle, out int pid) || pid <= 0)
            throw new UnauthorizedAccessException("Expected a local operator.");
        return pid;
    }

    int ownerPid;
    long lastActivity = Environment.TickCount64;
    Timer? idle;
    const int Grace = 5 * 60 * 1000;

    internal void StartIdleWatch()
    {
        if (!pair.SameLogin) return;
        // The worker is the RDP shell. Leave its console so terminal applications get their own window.
        if (GetConsoleWindow() != IntPtr.Zero && !FreeConsole())
            throw new InvalidOperationException("Could not detach the desktop worker console.");
        idle = new Timer(_ => CheckIdle(), null, Grace, Timeout.Infinite);
    }

    internal static bool OwnsIdleShell(int started, uint current, Turn control, bool hasWindows) =>
        started > 0 && current == started && control.Owner == null &&
        control.Mode is "agent" or "stopped" && !hasWindows;

    // Never log off by user name or force an application to close.
    void CheckIdle()
    {
        lock (gate)
        {
            long remaining = Grace - (Environment.TickCount64 - lastActivity);
            if (remaining > 0) { idle!.Change(remaining, Timeout.Infinite); return; }
            try
            {
                CheckSession(pair);
                if (turn.Owner != null)
                {
                    try
                    {
                        using var owner = Process.GetProcessById(ownerPid);
                        if (!owner.HasExited) return;
                    }
                    catch (ArgumentException) { }
                    EndAdmin();
                    turn.Release(turn.Owner);
                }
                if (turn.Mode is "human" or "paused") return;
                var console = GetConsoleWindow();
                var apps = AutomationElement.RootElement.FindAll(TreeScope.Children, Condition.TrueCondition)
                    .Cast<AutomationElement>().Any(w => w.Current.NativeWindowHandle != console.ToInt64() &&
                        w.Current.ProcessId != Environment.ProcessId && w.Current.ControlType == ControlType.Window);
                if (apps) return;
                // Without another shell the worker is the session's shell, and
                // exiting signs the session out.
                var shell = GetShellWindow();
                if (shell == IntPtr.Zero) Environment.Exit(0);
                // Explorer keeps the logon alive after the alternate shell exits,
                // so exiting now would leave a session nobody can reach. Only end
                // our own idle session, and only if we still own the shell; else
                // stay. EWX_LOGOFF (0) lets any app veto the request.
                GetWindowThreadProcessId(shell, out uint pid);
                if (!OwnsIdleShell(calculatorShellPid, pid, turn, apps)) return;
                CheckSession(pair);
                if (!ExitWindowsEx(0, 0))
                    throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            }
            catch (Exception e) { Console.Error.WriteLine(e.Message); }
            finally { idle!.Change(Grace, Timeout.Infinite); }
        }
    }
}
