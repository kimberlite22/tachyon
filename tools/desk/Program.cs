using System;
using System.IO;
using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Tasks;

namespace TachyonDesk;

record Pair(string operatorSid, string workerSid, string pipe)
{
    internal string Name => "TachyonDesk-" + Guid.ParseExact(pipe, "N").ToString("N");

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
    static int Main(string[] args)
    {
        Console.OutputEncoding = new UTF8Encoding(false);
        Console.InputEncoding = new UTF8Encoding(false);
        try
        {
            if (args is ["check"]) return Checks.Run();
            if (args is ["mcp"]) return Mcp.Run();
            var pair = Load();
            if (args is ["status"])
            {
                Console.WriteLine(Call(new { tool = "status" }));
                return 0;
            }
            if (args.Length != 0) throw new ArgumentException("Expected mcp or status.");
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

    static Pair Load() => JsonSerializer.Deserialize<Pair>(
        File.ReadAllText(Path.Combine(AppContext.BaseDirectory, "pair.json")))
        ?? throw new InvalidDataException("Missing desktop pairing.");

    internal static JsonObject Call(object request) => Call(Load(), request);

    internal static JsonObject Call(Pair pair, object request)
    {
        if (WindowsIdentity.GetCurrent().User?.Value != pair.operatorSid)
            throw new UnauthorizedAccessException("This desktop belongs to another Windows user.");
        using var pipe = new NamedPipeClientStream(".", pair.Name, PipeDirection.InOut,
            PipeOptions.Asynchronous, TokenImpersonationLevel.Identification);
        pipe.Connect(2000);
        if (pipe.GetAccessControl().GetOwner(typeof(SecurityIdentifier))?.Value != pair.workerSid)
            throw new UnauthorizedAccessException("Unexpected desktop worker.");
        using var timeout = new CancellationTokenSource(35000);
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
        if (result["error"] is JsonValue error) throw new InvalidOperationException(error.ToString());
        return result;
    }

    // One session owns the mouse. Each connection carries just one request. The viewer can
    // interrupt a batch while the agent is waiting for a control.
    static async Task Serve(Pair pair)
    {
        var worker = new Desktop(pair);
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
                using (var deadline = new CancellationTokenSource(35000))
                {
                    try
                    {
                        var input = await ReadLine(pipe, deadline.Token);
                        byte[]? frame = null;
                        byte[] reply;
                        try
                        {
                            var op = JsonNode.Parse(input)!.AsObject();
                            Desktop.CheckSession(pair);
                            object result = op["viewer"] != null
                                ? worker.View(op, out frame) : worker.Agent(op);
                            reply = JsonSerializer.SerializeToUtf8Bytes(result);
                        }
                        catch (Exception e)
                        {
                            frame = null;
                            reply = JsonSerializer.SerializeToUtf8Bytes(new { error = e.Message });
                        }
                        await pipe.WriteAsync(BitConverter.GetBytes(reply.Length), deadline.Token);
                        await pipe.WriteAsync(reply, deadline.Token);
                        if (frame != null) await pipe.WriteAsync(frame, deadline.Token);
                    }
                    catch (Exception e) { Console.Error.WriteLine(e.Message); }
                    finally { limits.Release(); }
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
