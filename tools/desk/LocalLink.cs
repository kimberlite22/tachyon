using System;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Security.Principal;
using System.Text;
using System.Text.Json;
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
        bool ready = false;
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
            while (true)
            {
                try { Program.Call(p, new { tool = "status" }, 300); break; }
                catch (TimeoutException)
                {
                    if (child.HasExited || timer.Elapsed.TotalSeconds > 15)
                        throw new IOException("The paired Windows session did not start its worker.");
                }
            }
            ready = true;
            Console.WriteLine("ready");
            using var stop = new CancellationTokenSource();
            var end = child.WaitForExitAsync();
            var audio = ServeAudio(p, child, stop.Token);
            var done = await Task.WhenAny(end, audio);
            stop.Cancel();
            await done;
            return 0;
        }
        catch (Exception e)
        {
            if (!ready) Console.WriteLine(e.Message);
            return 1;
        }
    }

    static async Task ServeAudio(Pair pair, Process child, CancellationToken cancel)
    {
        while (!cancel.IsCancellationRequested)
        {
            using var pipe = NamedPipeServerStreamAcl.Create(pair.Name + "-audio", PipeDirection.InOut, 1,
                PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 4096, 65536, pair.Permissions());
            await pipe.WaitForConnectionAsync(cancel);
            if (!Desktop.FromDesk(pipe, pair)) continue;
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(cancel);
            timeout.CancelAfter(14000);
            var buffer = new byte[4];
            try
            {
                await pipe.ReadExactlyAsync(buffer, timeout.Token);
                int ms = BitConverter.ToInt32(buffer);
                if (ms is < 100 or > 10000) continue;
                await child.StandardInput.WriteLineAsync(ms.ToString(System.Globalization.CultureInfo.InvariantCulture));
                string data = await Line(child, 12);
                var payload = data switch
                {
                    "silent" => new byte[] { 0 },
                    "unavailable" => new byte[] { 1 },
                    "unsupported" => new byte[] { 2 },
                    _ => Convert.FromBase64String(data)
                };
                await pipe.WriteAsync(payload, timeout.Token);
            }
            catch (IOException) when (!child.HasExited) { }
        }
    }

    internal static object Listen(Pair pair, int ms)
    {
        if (!pair.SameLogin) throw new InvalidOperationException("Session audio needs the main-account desktop transport.");
        if (ms is < 100 or > 10000) throw new ArgumentException("Choose 100 to 10000 milliseconds.");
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
            if (output.Length + read > 1920044) throw new InvalidDataException("Invalid audio clip size.");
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
        if (output.Length <= 44 || !output.GetBuffer().AsSpan(0, 4).SequenceEqual("RIFF"u8))
            throw new InvalidDataException("The desktop audio connection ended without a valid response.");
        return new { audioAvailable = true, wav = Convert.ToBase64String(output.GetBuffer(), 0, (int)output.Length), sampleBytes = output.Length - 44 };
    }
}
