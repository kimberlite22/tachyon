using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Win32.SafeHandles;
using static TachyonDesk.WindowApi;

namespace TachyonDesk;

// A standard worker may wait for an elevated operator to exit. Asking for
// Process.EnableRaisingEvents on a PID would open it with full access.
sealed class OwnerExit : WaitHandle
{
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern SafeWaitHandle OpenProcess(uint access, bool inherit, int pid);
    readonly RegisteredWaitHandle registration;

    internal OwnerExit(int pid, Action exited)
    {
        const uint Synchronize = 0x00100000;
        SafeWaitHandle = OpenProcess(Synchronize, false, pid);
        if (SafeWaitHandle.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
        registration = ThreadPool.RegisterWaitForSingleObject(this, (_, _) => exited(), null, Timeout.Infinite, true);
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) registration?.Unregister(null);
        base.Dispose(disposing);
    }
}

// The normal worker owns the lifetime of this request. A separate pipe is
// used for each launch, and only the process returned by Windows can join it.
sealed class AdminApp
{
    sealed record Progress(string State, int Pid = 0, string? Detail = null);
    readonly CancellationTokenSource stop = new();
    readonly string path;
    volatile Progress progress = new("requesting");
    StreamReader? responses;
    StreamWriter? requests;

    AdminApp(string path) { this.path = path; }

    internal static string ValidatePath(string path)
    {
        if (path.Length < 4 || !char.IsAsciiLetter(path[0]) || path[1] != ':' ||
            path[2] is not ('\\' or '/') || path.AsSpan(2).Contains(':') ||
            !path.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) ||
            path.Any(c => char.IsControl(c) || char.GetUnicodeCategory(c) == UnicodeCategory.Format))
            throw new ArgumentException("Administrator launch requires a local absolute executable path.");
        var full = Path.GetFullPath(path);
        if (new DriveInfo(full).DriveType == DriveType.Network)
            throw new ArgumentException("The selected administrator app is on a network drive.");
        return full;
    }

    internal static AdminApp Start(Pair pair, string path, int owner)
    {
        if (!pair.SameLogin) throw new InvalidOperationException("Administrator apps require a same-account Desk.");
        if (!File.Exists(path)) throw new FileNotFoundException("Administrator app not found.");
        var app = new AdminApp(path);
        _ = Task.Run(() => app.Run(pair, owner));
        return app;
    }

    internal static string Pipe(Pair pair, Guid id) => $"{pair.Name}-app-{id:N}";

    internal bool Pending => !stop.IsCancellationRequested &&
        progress.State is "requesting" or "windowsApproval" or "appApproval" or "starting";
    internal bool Busy => Pending || (!stop.IsCancellationRequested && progress.State == "running");
    internal void Stop() => stop.Cancel();

    internal JsonObject Status()
    {
        var current = progress;
        return new JsonObject
        {
            ["app"] = Path.GetFileName(path), ["state"] = current.State, ["detail"] = current.Detail,
            ["process"] = current.Pid == 0 ? null : current.Pid
        };
    }

    internal bool Owns(IntPtr window)
    {
        int pid = progress.Pid;
        return pid != 0 && GetWindowThreadProcessId(window, out uint actual) != 0 && actual == pid;
    }

    static async Task<byte> Signal(Stream pipe, CancellationToken token)
    {
        var data = new byte[1];
        return await pipe.ReadAsync(data, token) == 1 ? data[0] : ApprovalViewer.Cancelled;
    }

    async Task Run(Pair pair, int ownerPid)
    {
        var token = stop.Token;
        string stage = "watch the requesting process";
        try
        {
            using var owner = new OwnerExit(ownerPid, Stop);
            if (owner.WaitOne(0)) { progress = new("released"); return; }
            stage = "open the private approval viewer";
            Desktop.CheckSession(pair);
            using var viewer = new NamedPipeClientStream(".", pair.Name + "-approval", PipeDirection.InOut,
                PipeOptions.Asynchronous, TokenImpersonationLevel.Identification);
            await viewer.ConnectAsync(2000, token);
            using var endViewer = token.Register(viewer.Dispose);
            if (!Desktop.IsConsoleServer(viewer) || await Signal(viewer, token) != ApprovalViewer.Ready)
                throw new InvalidOperationException("Approval viewer unavailable. Finish any PC sharing and use a matching Desk connection.");
            var closed = Signal(viewer, token);
            stage = "prepare a private app connection";
            Guid ticket = Guid.NewGuid();
            using var pipe = NamedPipeServerStreamAcl.Create(Pipe(pair, ticket), PipeDirection.InOut, 1,
                PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 4096, 4096, pair.Permissions());
            using var close = token.Register(pipe.Dispose);
            var connection = pipe.WaitForConnectionAsync(token);
            var start = new ProcessStartInfo(Environment.ProcessPath!)
            {
                UseShellExecute = true, Verb = "runas", WindowStyle = ProcessWindowStyle.Hidden,
                WorkingDirectory = AppContext.BaseDirectory,
                ArgumentList = { "approve-app", pair.slot.ToString(CultureInfo.InvariantCulture),
                    Environment.ProcessId.ToString(CultureInfo.InvariantCulture), ticket.ToString("N") }
            };
            Desktop.CheckSession(pair);
            token.ThrowIfCancellationRequested();
            progress = new("windowsApproval");
            stage = "request Windows approval";
            using var helper = Process.Start(start) ?? throw new InvalidOperationException("Windows did not start the approval helper.");
            stage = "verify the approval helper";
            var exit = helper.WaitForExitAsync(token);
            if (await Task.WhenAny(connection, closed, exit) != connection)
                throw new InvalidOperationException("The approval window closed before the helper connected.");
            await connection;
            if (helper.HasExited || !Desktop.IsWorker(pipe, pair, helper.Id))
                throw new InvalidOperationException("The approval process did not match this Desk.");
            using var reader = new StreamReader(pipe, Encoding.UTF8, false, 4096, true);
            using var writer = new StreamWriter(pipe, new UTF8Encoding(false), 4096, true) { AutoFlush = true };
            stage = "confirm the selected app";
            progress = new("appApproval");
            await writer.WriteLineAsync(path);
            var answer = reader.ReadLineAsync(token).AsTask();
            if (await Task.WhenAny(answer, closed) != answer || closed.IsCompleted || await answer != "allowed")
            {
                progress = new("declined", Detail: "App approval was not granted.");
                return;
            }

            // Close the human viewer before permitting the app to start.
            await viewer.WriteAsync(new byte[] { ApprovalViewer.Finish }, token);
            if (await closed != ApprovalViewer.ViewerClosed)
                throw new InvalidOperationException("App approval cancelled.");
            Desktop.CheckSession(pair);
            token.ThrowIfCancellationRequested();
            progress = new("starting");
            stage = "start the approved app";
            await writer.WriteLineAsync("start");
            var launched = await reader.ReadLineAsync(token);
            if (!int.TryParse(launched, out int pid) || pid <= 0)
                throw new InvalidOperationException("The approved app did not start.");
            responses = reader;
            requests = writer;
            progress = new("running", pid);
            stage = "monitor the approved app";
            await exit;
            progress = new("exited");
        }
        catch (Win32Exception error) when (error.NativeErrorCode == 1223)
        {
            progress = new("declined", Detail: "Windows approval was cancelled.");
        }
        catch (Exception e)
        {
            progress = stop.IsCancellationRequested ? new("released") : new("failed", Detail: e switch
            {
                TimeoutException => "The Desk connection has no approval viewer. Reconnect with the matching transport.",
                Win32Exception w => $"Could not {stage} (Windows error {w.NativeErrorCode}).",
                InvalidOperationException => e.Message,
                _ => $"Could not {stage} ({e.GetType().Name})."
            });
        }
    }

    internal JsonObject Send(string tool, JsonObject args, IntPtr window, Action mark)
    {
        var current = progress;
        if (current.Pid == 0 || !Owns(window) || stop.IsCancellationRequested)
            throw new InvalidOperationException("The approved app closed.");
        var message = new JsonObject { ["tool"] = tool, ["args"] = args.DeepClone(), ["window"] = window.ToInt64() };
        mark();
        try
        {
            requests!.WriteLine(message.ToJsonString());
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(stop.Token);
            timeout.CancelAfter(Program.CallTimeoutMs);
            string line = responses!.ReadLineAsync(timeout.Token).AsTask().GetAwaiter().GetResult()
                ?? throw new EndOfStreamException();
            return JsonNode.Parse(line)!.AsObject();
        }
        catch { Stop(); throw; }
    }
}
