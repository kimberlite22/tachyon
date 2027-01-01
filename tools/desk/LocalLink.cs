using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Security.Principal;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Win32;

namespace TachyonDesk;

// A separate local RDP client for each desk. Only the console host owns the sign-in.
static class LocalLink
{
    internal static bool IsRoblox(string name) =>
        name.Equals("RobloxPlayerBeta", StringComparison.OrdinalIgnoreCase) ||
        name.Equals("RobloxPlayerLauncher", StringComparison.OrdinalIgnoreCase) ||
        name.Equals("RobloxPlayer", StringComparison.OrdinalIgnoreCase) ||
        name.Equals("Windows10Universal", StringComparison.OrdinalIgnoreCase);

    // One machine-wide snapshot per explicit listing or cold start. A failed
    // scan also stops launch. No timer or process monitoring while idle.
    internal static bool RobloxRunning()
    {
        var processes = Process.GetProcesses();
        try { return processes.Any(process => IsRoblox(process.ProcessName)); }
        finally { foreach (var process in processes) process.Dispose(); }
    }

    internal static void RequireNoRoblox(bool running)
    {
        if (running)
            throw new InvalidOperationException("Roblox is running. A new Remote Desktop connection can close every game. " +
                "No connection was started. Reuse a running desktop or ask the user when it is safe to continue.");
    }

    static string ServerKey()
    {
        using var store = new X509Store("Remote Desktop", StoreLocation.LocalMachine);
        store.Open(OpenFlags.ReadOnly | OpenFlags.OpenExistingOnly);
        var cert = store.Certificates.Cast<X509Certificate2>()
            .Where(c => c.NotBefore <= DateTime.Now && c.NotAfter > DateTime.Now)
            .OrderByDescending(c => c.NotBefore).FirstOrDefault();
        if (cert == null) throw new InvalidOperationException("No valid local Remote Desktop certificate.");
        return Convert.ToBase64String(cert.GetPublicKey());
    }

    static void Preflight()
    {
        const string terminal = @"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\Terminal Server";
        const string policy = @"HKEY_LOCAL_MACHINE\SOFTWARE\Policies\Microsoft\Windows NT\Terminal Services";
        var single = Registry.GetValue(policy, "fSingleSessionPerUser", null) ?? Registry.GetValue(terminal, "fSingleSessionPerUser", 1);
        var dll = Registry.GetValue(@"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Services\TermService\Parameters", "ServiceDll", null) as string;
        if (!string.Equals(Path.GetFileName(dll), "rdpwrap.dll", StringComparison.OrdinalIgnoreCase) ||
            single is not 0 || Registry.GetValue(terminal, "fDenyTSConnections", 1) is not 0)
            throw new InvalidOperationException("Concurrent background sessions must already be enabled. No settings were changed.");
    }

    static async Task<string> Line(Process child, int seconds)
    {
        var line = await child.StandardOutput.ReadLineAsync().WaitAsync(TimeSpan.FromSeconds(seconds));
        if (line != null) return line;
        var error = await child.StandardError.ReadToEndAsync();
        throw new IOException(error.Length is > 0 and < 240 ? error.Trim() : "The desktop connection closed.");
    }

    internal static async Task<int> Run(Pair p)
    {
        bool ready = false, faulted = false, helperFailed = false;
        int session = 0;
        string? stage = null;
        try
        {
            Desktop.RequireOperator(p);
            if (!p.SameLogin) throw new InvalidOperationException("Main-account pairing required.");
            Preflight();
            var link = Path.Combine(AppContext.BaseDirectory, "tachyon-desk-link.exe");
            using var binary = File.OpenRead(link);
            if (!string.Equals(Convert.ToHexString(SHA256.HashData(binary)), p.linkHash, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("Reinstall the matched desktop connection component.");
            var key = ServerKey();
            var info = new ProcessStartInfo(link)
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardInput = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                StandardInputEncoding = new UTF8Encoding(false)
            };
            RequireNoRoblox(RobloxRunning());
            using var child = Process.Start(info) ?? throw new IOException("Could not start the desktop connection.");
            using var writer = child.StandardInput;
            using var identity = WindowsIdentity.GetCurrent();
            var account = identity.Name.Split('\\', 2);
            if (account.Length != 2) throw new InvalidOperationException("Expected a Windows domain and user.");
            await writer.WriteLineAsync(JsonSerializer.Serialize(new { p.slot, p.client, domain = account[0], user = account[1], key }));
            if (await Line(child, 10) != "verified") throw new InvalidOperationException("Could not verify local RDP.");
            await writer.WriteLineAsync(JsonSerializer.Serialize(SignIn.ForLocalSession(p)));
            if (await Line(child, 31) != "connected") throw new IOException("Could not connect the desktop.");
            var timer = Stopwatch.StartNew();
            JsonObject status;
            int worker;
            while (true)
            {
                try { status = Program.Call(p, new { tool = "status" }, 300, out worker); break; }
                catch (TimeoutException)
                {
                    if (child.HasExited || timer.Elapsed.TotalSeconds > 15)
                        throw new IOException("The paired Windows session did not start its worker.");
                }
            }
            session = status["session"]?.GetValue<int>() ?? 0;
            ready = true;
            Console.WriteLine("ready");
            using var stop = new CancellationTokenSource();
            var end = child.WaitForExitAsync();
            using var channel = new SemaphoreSlim(1, 1);
            var audio = ServeAudio(p, child, channel, stop.Token);
            var approval = ApprovalViewer.Serve(p, worker, child, channel, stop.Token);
            var services = Task.WhenAny(audio, approval).Unwrap();
            var exited = WorkerExited(worker, session, stop.Token);
            var done = await Task.WhenAny(end, services, exited);
            if (done == exited)
            {
                // A normal sign-out ends the connection soon after the worker. Explorer can
                // keep the logon alive instead: report that while the connection stays.
                if (await exited)
                {
                    var next = await Task.WhenAny(end, services, Task.Delay(10000));
                    if (next != end && next != services) await Report(p, session, "worker_exited", 0);
                }
                done = await Task.WhenAny(end, services);
            }
            stop.Cancel();
            if (done == services && services.IsFaulted && !child.HasExited)
            {
                try { child.Kill(); }
                catch (Exception e) when (e is InvalidOperationException or Win32Exception) { }
            }
            await done;
            helperFailed = child.HasExited && child.ExitCode != 0;
        }
        catch (Exception e)
        {
            faulted = true;
            if (!ready) Console.WriteLine(e.Message);
        }
        finally
        {
            if (ready && session > 0)
                stage = await Report(p, session, ended => ShutdownStage(faulted, helperFailed, ended), 5000);
            else if (ready && (faulted || helperFailed))
            {
                stage = "connection_failed";
                ShutdownLog.Write(p.slot, session, stage, null, null);
            }
        }
        return faulted || stage == "connection_failed" || (helperFailed && stage != "connection_ended") ? 1 : 0;
    }

    // Wait on the worker's process handle: no polling while the desktop runs.
    static async Task<bool> WorkerExited(int pid, int session, CancellationToken cancel)
    {
        if (pid <= 0 || session <= 0) return false;
        try
        {
            using var worker = Process.GetProcessById(pid);
            if (worker.SessionId != session) return false;
            await worker.WaitForExitAsync(cancel);
            return true;
        }
        catch (ArgumentException) { return true; } // Already gone.
        catch (Exception e) when (e is InvalidOperationException or Win32Exception or OperationCanceledException) { return false; }
    }

    // A normal sign-out can close the RDP socket without Terminate. When the paired
    // session is already gone from Windows and nothing faulted here, record a normal end.
    internal static string ShutdownStage(bool faulted, bool helperFailed, bool? sessionEnded) =>
        faulted || (helperFailed && sessionEnded != true) ? "connection_failed" : "connection_ended";

    // Whether the paired session really ended, from the read-only session list. A sign-out
    // takes a moment to leave the list, so a final report waits up to a few seconds.
    static Task<string> Report(Pair p, int session, string stage, int waitMs) =>
        Report(p, session, _ => stage, waitMs);

    static async Task<string> Report(Pair p, int session, Func<bool?, string> stage, int waitMs)
    {
        try
        {
            var deadline = Environment.TickCount64 + waitMs;
            SessionList.Entry? left;
            while ((left = SessionList.Read().FirstOrDefault(s => s.Id == session && s.Sid == p.workerSid)) != null &&
                   Environment.TickCount64 < deadline)
                await Task.Delay(250);
            bool ended = left == null;
            string final = stage(ended);
            ShutdownLog.Write(p.slot, session, final, ended, left?.State);
            return final;
        }
        catch (Win32Exception)
        {
            string final = stage(null);
            ShutdownLog.Write(p.slot, session, final, null, null);
            return final;
        }
    }

    // The local link produces 16-bit PCM, at most stereo at 48 kHz.
    internal const int MinClipMs = 100, MaxClipMs = 10_000, LateReplyTimeoutMs = 5_000;
    const int WavHeader = 44, MaxFramesPerSecond = 48_000, MaxChannels = 2;
    const int MaxClipBytes = WavHeader + MaxFramesPerSecond * MaxClipMs / 1000 * MaxChannels * sizeof(short);

    static bool ValidDuration(int ms) => ms is >= MinClipMs and <= MaxClipMs;

    static async Task ServeAudio(Pair pair, Process child, SemaphoreSlim channel, CancellationToken cancel)
    {
        while (!cancel.IsCancellationRequested)
        {
            using var pipe = NamedPipeServerStreamAcl.Create(pair.Name + "-audio", PipeDirection.InOut, 1,
                PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 4096, 65536, pair.Permissions());
            await pipe.WaitForConnectionAsync(cancel);
            if (!Desktop.FromDesk(pipe, pair)) continue;
            await channel.WaitAsync(cancel);
            try { await ServeClip(pipe, child.StandardInput, child.StandardOutput, cancel); }
            catch (IOException) when (!child.HasExited) { }
            finally { channel.Release(); }
        }
    }

    internal static async Task ServeClip(Stream pipe, TextWriter input, TextReader output, CancellationToken cancel,
        int? clipTimeoutMs = null, int? lateReplyTimeoutMs = null)
    {
        int replyWait = clipTimeoutMs ?? MaxClipMs + 2000;
        int drainWait = lateReplyTimeoutMs ?? LateReplyTimeoutMs;
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        timeout.CancelAfter(MaxClipMs + 4000);
        Task<string?>? reply = null;
        try
        {
            var buffer = new byte[sizeof(int)];
            await pipe.ReadExactlyAsync(buffer, timeout.Token);
            int ms = BitConverter.ToInt32(buffer);
            if (!ValidDuration(ms)) return;
            await input.WriteLineAsync(ms.ToString(System.Globalization.CultureInfo.InvariantCulture));
            reply = output.ReadLineAsync();
            var data = await reply.WaitAsync(TimeSpan.FromMilliseconds(replyWait), timeout.Token);
            var payload = data switch
            {
                null => throw new EndOfStreamException(),
                "silent" => new byte[] { 0 },
                "unavailable" => new byte[] { 1 },
                "unsupported" => new byte[] { 2 },
                _ => Convert.FromBase64String(data)
            };
            await pipe.WriteAsync(payload, timeout.Token);
        }
        catch (FormatException) { } // An empty reply reports a failed clip to Listen.
        catch (Exception e) when (!cancel.IsCancellationRequested && e is TimeoutException or OperationCanceledException)
        {
            // WaitAsync leaves the read running. Close this request and wait briefly
            // for its late line before starting another recording on the same connection.
            // If the helper never replies, let the timeout end the link as connection_failed.
            pipe.Dispose();
            if (reply is { IsCompleted: false })
                await reply.WaitAsync(TimeSpan.FromMilliseconds(drainWait), cancel);
        }
    }

    internal static object Listen(Pair pair, int ms)
    {
        if (!pair.SameLogin) throw new InvalidOperationException("Session audio needs the main-account desktop transport.");
        if (!ValidDuration(ms)) throw new ArgumentException($"Choose {MinClipMs} to {MaxClipMs} milliseconds.");
        using var stream = new NamedPipeClientStream(".", pair.Name + "-audio", PipeDirection.InOut,
            PipeOptions.Asynchronous, TokenImpersonationLevel.Identification);
        stream.Connect(1500);
        using var cancel = new CancellationTokenSource(ms + 3500);
        stream.Write(BitConverter.GetBytes(ms));
        using var output = new MemoryStream();
        var chunk = new byte[16384];
        while (true)
        {
            int read = stream.ReadAsync(chunk.AsMemory(), cancel.Token).AsTask().GetAwaiter().GetResult();
            if (read == 0) break;
            if (output.Length + read > MaxClipBytes) throw new InvalidDataException("Invalid audio clip size.");
            output.Write(chunk, 0, read);
        }
        if (output.Length == 1) return new
        {
            audioAvailable = false,
            reason = output.GetBuffer()[0] switch
            {
                1 => "Windows has not opened the desktop audio channel.",
                2 => "Windows did not offer a supported PCM format.",
                _ => "No audio arrived in this interval."
            }
        };
        if (output.Length <= WavHeader || !output.GetBuffer().AsSpan(0, 4).SequenceEqual("RIFF"u8))
            throw new InvalidDataException("The desktop audio connection ended without a valid response.");
        return new { audioAvailable = true, wav = Convert.ToBase64String(output.GetBuffer(), 0, (int)output.Length), sampleBytes = output.Length - WavHeader };
    }
}
