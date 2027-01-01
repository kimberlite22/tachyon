using System;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Tasks;

namespace TachyonDesk;

record Pair(string operatorSid, string workerSid, string pipe, int slot = 1, string? client = null, string? linkHash = null)
{
    internal string Name => "TachyonDesk-" + Guid.ParseExact(pipe, "N").ToString("N");
    internal bool SameLogin => operatorSid == workerSid && !string.IsNullOrWhiteSpace(client);

    internal PipeSecurity Permissions()
    {
        var acl = new PipeSecurity();
        acl.SetOwner(new SecurityIdentifier(workerSid));
        acl.SetAccessRuleProtection(true, false);
        acl.AddAccessRule(new(new SecurityIdentifier(WellKnownSidType.NetworkSid, null),
            PipeAccessRights.FullControl, AccessControlType.Deny));
        acl.AddAccessRule(new(new SecurityIdentifier(workerSid), PipeAccessRights.FullControl, AccessControlType.Allow));
        acl.AddAccessRule(new(new SecurityIdentifier(operatorSid),
            PipeAccessRights.ReadWrite | PipeAccessRights.ReadPermissions | PipeAccessRights.CreateNewInstance,
            AccessControlType.Allow));
        return acl;
    }
}

static class Program
{
    internal const int CallTimeoutMs = 35000;
    static int Main(string[] args)
    {
        Console.OutputEncoding = new UTF8Encoding(false);
        Console.InputEncoding = new UTF8Encoding(false);
        try
        {
            if (args is ["check"]) return Checks.Run();
            if (args is ["mcp"]) return Mcp.Run();
            if (args is ["sign-out"])
            {
                SignIn.Forget();
                return 0;
            }
            if (args is ["sign-in"] or ["sign-in", _])
            {
                SignIn.Save(args.Length == 2 ? args[1] : null);
                return 0;
            }
            if (args is ["link", var slot]) return LocalLink.Run(Load(int.Parse(slot))).GetAwaiter().GetResult();
            if (args is ["approve-app", var number, var worker, var ticket])
                return ApprovedApp.Run(Load(int.Parse(number)), int.Parse(worker), Guid.ParseExact(ticket, "N"));
            if (args is ["status"])
            {
                Console.WriteLine(new Pool().Send(new { tool = "status" }));
                return 0;
            }
            if (args.Length != 0) throw new ArgumentException("Expected mcp, sign-in, sign-out or status.");
            var pair = Pairs().Single(p => p.SameLogin ? string.Equals(Desktop.CurrentClient(), p.client, StringComparison.OrdinalIgnoreCase) : WindowsIdentity.GetCurrent().User?.Value == p.workerSid);
            Desktop.CheckSession(pair);
            Serve(pair).GetAwaiter().GetResult();
            return 0;
        }
        catch (Exception e)
        {
            Console.Error.WriteLine(e.Message);
            return 1;
        }
    }

    static string PairFile(int slot)
    {
        if (slot is < 1 or > 4) throw new ArgumentException("Invalid desktop number.");
        var root = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "TachyonDesk");
        return Path.Combine(root, slot == 1 ? "pair.json" : $"pair{slot}.json");
    }

    internal static Pair Load(int slot)
    {
        var p = JsonSerializer.Deserialize<Pair>(File.ReadAllText(PairFile(slot)))
            ?? throw new InvalidDataException("Missing desktop pairing.");
        if (p.slot != slot || (p.operatorSid == p.workerSid && !p.SameLogin))
            throw new InvalidDataException("Wrong desktop pairing.");
        return p;
    }

    internal static System.Collections.Generic.IEnumerable<Pair> Pairs()
    {
        for (int i = 1; i <= 4; i++) if (File.Exists(PairFile(i))) yield return Load(i);
    }

    internal static JsonObject Call(Pair pair, object request, int connectMs = 2000) => Call(pair, request, connectMs, out _);

    internal static JsonObject Call(Pair pair, object request, int connectMs, out int workerPid)
    {
        if (WindowsIdentity.GetCurrent().User?.Value != pair.operatorSid)
            throw new UnauthorizedAccessException("This desktop belongs to another Windows user.");
        var pipe = new NamedPipeClientStream(".", pair.Name, PipeDirection.InOut,
            PipeOptions.Asynchronous, TokenImpersonationLevel.Identification);
        bool retained = false;
        try
        {
            var response = Exchange(pipe, pair, request, connectMs, out workerPid);
            if (response["pendingApproval"]?.GetValue<bool>() == true)
            {
                retained = true;
                _ = HoldApproval(pipe);
            }
            return response;
        }
        finally { if (!retained) pipe.Dispose(); }
    }

    // No timer or extra requests. The worker closes its end as soon as the
    // task ends. A disconnected operator closes this end even on process exit.
    internal static async Task HoldApproval(Stream pipe)
    {
        using (pipe)
        {
            try { await pipe.ReadExactlyAsync(new byte[1]); }
            catch (Exception e) when (e is IOException or ObjectDisposedException or OperationCanceledException) { }
        }
    }

    static JsonObject Exchange(NamedPipeClientStream pipe, Pair pair, object request, int connectMs, out int workerPid)
    {
        pipe.Connect(connectMs);
        if (pair.SameLogin) Desktop.ValidateServer(pipe, pair);
        if (pipe.GetAccessControl().GetOwner(typeof(SecurityIdentifier))?.Value != pair.workerSid)
            throw new UnauthorizedAccessException("Unexpected desktop worker.");
        workerPid = Desktop.ServerProcess(pipe);
        using var timeout = new CancellationTokenSource(CallTimeoutMs);
        var body = Encoding.UTF8.GetBytes(JsonSerializer.Serialize(request) + "\n");
        if (body.Length > 256 * 1024) throw new InvalidDataException("Desktop request too large.");
        pipe.WriteAsync(body.AsMemory(), timeout.Token).AsTask().GetAwaiter().GetResult();
        var size = new byte[4];
        pipe.ReadExactlyAsync(size, timeout.Token).AsTask().GetAwaiter().GetResult();
        int n = BitConverter.ToInt32(size);
        if (n is < 2 or > 12_000_000) throw new InvalidDataException("Invalid worker reply.");
        var response = new byte[n];
        pipe.ReadExactlyAsync(response, timeout.Token).AsTask().GetAwaiter().GetResult();
        var result = JsonNode.Parse(response)!.AsObject();
        if (result["error"] is JsonValue error)
        {
            if (result["busy"]?.GetValue<bool>() == true) throw new DeskBusy();
            throw new InvalidOperationException(error.ToString());
        }
        return result;
    }

    // One session owns the mouse. Each connection carries just one request. The viewer can
    // interrupt a batch while the agent is waiting for a control.
    static async Task Serve(Pair pair)
    {
        var worker = new Desktop(pair);
        worker.StartIdleWatch();
        var limits = new SemaphoreSlim(8);
        var acl = pair.Permissions();
        while (true)
        {
            await limits.WaitAsync();
            var pipe = NamedPipeServerStreamAcl.Create(pair.Name, PipeDirection.InOut, 10,
                PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 4096, 65536, acl);
            await pipe.WaitForConnectionAsync();
            _ = Task.Run(async () =>
            {
                using (pipe)
                using (var deadline = new CancellationTokenSource(CallTimeoutMs))
                {
                    AdminApp? approval = null;
                    try
                    {
                        var input = await ReadLine(pipe, deadline.Token);
                        byte[]? frame = null;
                        byte[] reply;
                        try
                        {
                            var op = JsonNode.Parse(input)!.AsObject();
                            Desktop.CheckSession(pair);
                            int caller = Desktop.OperatorProcess(pipe);
                            object result = op["viewer"] != null
                                ? worker.View(op, out frame) : worker.Agent(op, caller, app => approval = app);
                            reply = JsonSerializer.SerializeToUtf8Bytes(result);
                        }
                        catch (Exception e)
                        {
                            approval?.Stop();
                            frame = null;
                            reply = JsonSerializer.SerializeToUtf8Bytes(new { error = e.Message, busy = e is DeskBusy });
                        }
                        await pipe.WriteAsync(BitConverter.GetBytes(reply.Length), deadline.Token);
                        await pipe.WriteAsync(reply, deadline.Token);
                        if (frame != null) await pipe.WriteAsync(frame, deadline.Token);
                    }
                    catch (Exception e) { approval?.Stop(); Console.Error.WriteLine(e.Message); }
                    finally { limits.Release(); }
                    if (approval != null) await approval.WatchOwner(pipe);
                }
            });
        }
    }

    static async Task<byte[]> ReadLine(Stream stream, CancellationToken token)
    {
        using var bytes = new MemoryStream();
        var chunk = new byte[4096];
        while (bytes.Length < 256 * 1024)
        {
            var n = await stream.ReadAsync(chunk, token);
            if (n == 0) throw new EndOfStreamException();
            int end = Array.IndexOf(chunk, (byte)10, 0, n);
            bytes.Write(chunk, 0, end < 0 ? n : end);
            if (end >= 0) return bytes.ToArray();
        }
        throw new InvalidDataException("Request too large.");
    }
}
