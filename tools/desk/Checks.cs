using System;
using System.Drawing;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Threading.Tasks;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace TachyonDesk;

// Offline checks exercise the real protocol and ownership logic without opening a session.
static class Checks
{
    static void Require(bool ok)
    {
        if (!ok) throw new InvalidDataException("Desktop check failed.");
    }

    static void Refuses(Action run)
    {
        try { run(); }
        catch (InvalidOperationException) { return; }
        catch (ArgumentException) { return; }
        throw new InvalidDataException("Unsafe action allowed.");
    }

    static void CheckPlacement(PcGrant pending)
    {
        var bounds = new Rectangle(-200, 30, 180, 90);
        var allow = new Point(-50, 75);
        pending.RecordApproval(bounds, allow, bounds);
        var answer = new TaskCompletionSource<PcPanel>();
        string? line = null;
        var notices = new Mcp.Notices(value => line = value);
        // The only way this simulated denial arrives is via the pre-decision report.
        Refuses(() => PcPanel.WaitForDecision(pending, answer.Task, message =>
        {
            Require(!answer.Task.IsCompleted && !pending.Active && pending.Target == null);
            notices.Approval(new JsonObject { ["progressToken"] = 0 }, message);
            answer.SetException(new InvalidOperationException("Declined"));
        }));
        var progress = JsonNode.Parse(line!)!;
        Require(progress["method"]!.ToString() == "notifications/progress" &&
            progress["params"]!["progressToken"]!.GetValue<int>() == 0 &&
            progress["params"]!["message"]!.ToString().Contains("-200"));
        notices.Approval(null, pending.Placement.Task.Result);
        Require(JsonNode.Parse(line!)!["method"]!.ToString() == "notifications/message");
        notices.SetLevel("warning");
        line = null;
        notices.Approval(null, "unpublished");
        Require(line == null);
        notices.Approval(new JsonObject { ["progressToken"] = "request" }, "placement");
        Require(JsonNode.Parse(line!)!["params"]!["progressToken"]!.ToString() == "request");

        string Relation(Rectangle? area)
        {
            var sample = PcGrant.Request("guide", "Layout");
            sample.RecordApproval(bounds, allow, area);
            return sample.Placement.Task.Result;
        }
        var cases = new[] { Relation(null), Relation(bounds), Relation(new(-100, 0, 100, 120)),
            Relation(new(-200, 0, 60, 120)), Relation(new(0, 0, 500, 300)) };
        Require(cases.Distinct().Count() == cases.Length);
        var unseen = PcGrant.Request("guide", "Unavailable");
        Refuses(() => PcPanel.WaitForDecision(unseen, answer.Task, _ => throw new InvalidDataException()));
        Require(!unseen.NoticeShown && unseen.ApprovalLocation() == null);
    }

    // Test the Windows ACL, identity check, framing and Unicode over a real local pipe.
    // Same-user pairing without a matching RDP client must be rejected by the worker.
    static void CheckPipe()
    {
        string sid = WindowsIdentity.GetCurrent().User!.Value;
        var pair = new Pair(sid, sid, Guid.NewGuid().ToString("N"));
        try
        {
            Desktop.CheckSession(pair);
            throw new InvalidDataException("Worker accepted the console account.");
        }
        catch (UnauthorizedAccessException) { }
        using var server = NamedPipeServerStreamAcl.Create(pair.Name, PipeDirection.InOut, 1,
            PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 4096, 65536, pair.Permissions());
        var echo = Task.Run(() =>
        {
            server.WaitForConnection();
            using var reader = new StreamReader(server);
            var line = reader.ReadLine()!;
            var bytes = System.Text.Encoding.UTF8.GetBytes(line);
            server.Write(BitConverter.GetBytes(bytes.Length));
            server.Write(bytes);
        });
        var result = Program.Call(pair, new { test = "Desk \u03a9" });
        Require(result["test"]!.ToString() == "Desk \u03a9");
        Require(echo.Wait(4000));
    }

    static void CheckAudio()
    {
        string sid = WindowsIdentity.GetCurrent().User!.Value;
        var pair = new Pair(sid, sid, Guid.NewGuid().ToString("N"), client: "Desk1");
        Refuses(() => LocalLink.Listen(pair, LocalLink.MinClipMs - 1));
        Refuses(() => LocalLink.Listen(pair, LocalLink.MaxClipMs + 1));

        // A maximum-length stereo PCM clip, including the last sample, across the real pipe.
        const int sampleBytes = 48_000 * LocalLink.MaxClipMs / 1000 * 2 * sizeof(short);
        using var wav = new MemoryStream();
        using var writer = new BinaryWriter(wav);
        writer.Write("RIFF"u8);
        writer.Write(36 + sampleBytes);
        writer.Write("WAVEfmt "u8);
        writer.Write(16);
        writer.Write((short)1);
        writer.Write((short)2);
        writer.Write(48_000);
        writer.Write(192_000);
        writer.Write((short)4);
        writer.Write((short)16);
        writer.Write("data"u8);
        writer.Write(sampleBytes);
        wav.SetLength(wav.Length + sampleBytes);
        wav.GetBuffer()[(int)wav.Length - 1] = 1;
        string data = Convert.ToBase64String(wav.GetBuffer(), 0, (int)wav.Length);
        using var replies = new StringReader("!\n" + data);
        using var requests = new StringWriter(System.Globalization.CultureInfo.InvariantCulture);
        using var server = NamedPipeServerStreamAcl.Create(pair.Name + "-audio", PipeDirection.InOut, 1,
            PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 4096, 65536, pair.Permissions());
        async Task Serve()
        {
            await server.WaitForConnectionAsync();
            await LocalLink.ServeClip(server, requests, replies, default);
            server.WaitForPipeDrain();
            server.Disconnect();
        }
        var invalid = Serve();
        try { LocalLink.Listen(pair, LocalLink.MinClipMs); throw new Exception("Invalid audio accepted."); }
        catch (InvalidDataException) { }
        invalid.GetAwaiter().GetResult();
        var valid = Serve();
        var result = JsonSerializer.SerializeToNode(LocalLink.Listen(pair, LocalLink.MaxClipMs))!;
        valid.GetAwaiter().GetResult();
        using var sent = new StringReader(requests.ToString());
        Require(int.Parse(sent.ReadLine()!) == LocalLink.MinClipMs && int.Parse(sent.ReadLine()!) == LocalLink.MaxClipMs);
        Require(result["wav"]!.ToString() == data && result["sampleBytes"]!.GetValue<int>() == sampleBytes);

        // A late reply drains cleanly within the bound; a stuck helper faults the clip loop.
        var lateReader = new LateReader();
        using var lateStream = new ClosingStream(BitConverter.GetBytes(LocalLink.MinClipMs));
        var lateServe = LocalLink.ServeClip(lateStream, requests, lateReader, default, clipTimeoutMs: 30, lateReplyTimeoutMs: 5000);
        lateStream.Disposed.Task.WaitAsync(TimeSpan.FromSeconds(5)).GetAwaiter().GetResult();
        Require(!lateServe.IsCompleted);
        lateReader.Complete("silent");
        lateServe.WaitAsync(TimeSpan.FromSeconds(5)).GetAwaiter().GetResult();

        var stuckReader = new LateReader();
        using var stuckStream = new ClosingStream(BitConverter.GetBytes(LocalLink.MinClipMs));
        var stuckServe = LocalLink.ServeClip(stuckStream, requests, stuckReader, default, clipTimeoutMs: 30, lateReplyTimeoutMs: 60);
        try
        {
            stuckStream.Disposed.Task.WaitAsync(TimeSpan.FromSeconds(5)).GetAwaiter().GetResult();
            try
            {
                stuckServe.WaitAsync(TimeSpan.FromSeconds(5)).GetAwaiter().GetResult();
                throw new InvalidDataException("Stuck audio reply did not time out.");
            }
            catch (TimeoutException) { }
        }
        finally { stuckReader.Complete(null); }
    }

    sealed class LateReader : TextReader
    {
        readonly TaskCompletionSource<string?> reply = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public override Task<string?> ReadLineAsync() => reply.Task;
        public void Complete(string? line) => reply.TrySetResult(line);
    }

    sealed class ClosingStream(byte[] data) : MemoryStream(data)
    {
        internal readonly TaskCompletionSource Disposed = new(TaskCreationOptions.RunContinuationsAsynchronously);
        protected override void Dispose(bool disposing)
        {
            Disposed.TrySetResult();
            base.Dispose(disposing);
        }
    }

    static void CheckFrames()
    {
        using var sample = new System.Drawing.Bitmap(Input.Width, Input.Height, System.Drawing.Imaging.PixelFormat.Format32bppRgb);
        var first = Input.ChangedFrame(sample, null, out var stamp);
        Require(first?.Length == Input.Width * Input.Height * 4);
        Require(Input.ChangedFrame(sample, stamp, out var same) == null && same == stamp);
        sample.SetPixel(Input.Width - 1, Input.Height - 1, System.Drawing.Color.FromArgb(12, 34, 56));
        var changed = Input.ChangedFrame(sample, stamp, out var next);
        Require(next != stamp && changed != null && changed.AsSpan()[^4..].SequenceEqual(new byte[] { 12, 34, 56, 255 }));
    }

    static void CheckClaims(Pair pair)
    {
        Refuses(() => Pool.ChooseOffline([pair], true));
        Require(Pool.ChooseOffline([pair], false) == pair);
        var claim = JsonNode.Parse("""{"method":"tools/call","params":{"name":"desk_claim","arguments":{"label":"Example","running_only":true}}}""")!.AsObject();
        var worker = new Desktop(pair);
        JsonObject Claim(Func<object, JsonObject> send)
        {
            var response = Mcp.Invoke(claim, "caller", send);
            var text = JsonSerializer.SerializeToNode(response)!["content"]![0]!["text"]!.ToString();
            return JsonNode.Parse(text)!.AsObject();
        }
        JsonObject Send(object op)
        {
            var request = JsonSerializer.SerializeToNode(op)!.AsObject();
            Require(request["tool"]!.ToString() == "claim" && request["args"]!["running_only"]!.GetValue<bool>());
            return (JsonObject)worker.Agent(request, 42);
        }
        var state = Claim(Send);
        Require(state["acquired"]!.GetValue<bool>() && state["mine"]!.GetValue<bool>() && state["occupied"]!.GetValue<bool>());
        Require(state["task"]!.ToString() == "Example" && state["mode"]!.ToString() == "agent" && state["mainAccount"]!.GetValue<bool>());
        Require(state["session"] != null && state["tab"] == null && state["viewerError"] == null);
        var batch = JsonNode.Parse("""{"tool":"perform","client":"caller","args":{"actions":[{"tool":"type","text":"first"},{"tool":"click","x":9}]}}""")!.AsObject();
        var invalid = JsonSerializer.SerializeToNode(worker.Agent(batch, 42))!;
        Require(invalid["failedStep"]!.GetValue<int>() == 2 && invalid["preflight"]!.GetValue<bool>() &&
            invalid["completed"]!.AsArray().Count == 0);
        Refuses(() => Desktop.ValidateAction(new() { ["tool"] = "press", ["key"] = "Ctrl+?" }));
        Refuses(() => Desktop.ValidateAction(new() { ["tool"] = "wait", ["text"] = "x", ["ms"] = 10001 }));
        Refuses(() => Desktop.ValidateAction(new() { ["tool"] = "snapshot" }));
        Refuses(() => Desktop.ValidateAction(new() { ["tool"] = "open", ["app"] = "tool.exe", ["ms"] = 15001 }));
        Refuses(() => Desktop.ValidateAction(new() { ["tool"] = "click", ["x"] = 0, ["y"] = 0, ["button"] = "bad" }));
        Refuses(() => Desktop.ValidateAction(new() { ["tool"] = "scroll", ["x"] = 0, ["y"] = 0, ["delta"] = 101 }));
        Refuses(() => Desktop.ValidateAction(new() { ["tool"] = "type", ["text"] = new string('a', 4097) }));
        Refuses(() => Desktop.ValidateAction(new() { ["tool"] = "type", ["text"] = "A", ["ms"] = null }));
        Desktop.ValidateAction(new() { ["tool"] = "fill", ["element"] = "e1", ["text"] = "" });
        foreach (var tool in new[] { "click", "type", "press", "scroll", "drag", "open" })
        {
            Refuses(() => Desktop.Deliver(tool, _ => throw new InvalidOperationException()));
            var uncertain = (JsonObject)Desktop.Deliver(tool, mark =>
            {
                mark();
                throw new InvalidOperationException("private");
            });
            Require(uncertain["delivery"]!.ToString() == "unknown" &&
                !uncertain["retryInput"]!.GetValue<bool>() && !uncertain.ToJsonString().Contains("private"));
        }
        int writes = 0;
        var mismatch = Desktop.WriteEdit(() => writes++, () => false);
        var unknown = Desktop.WriteEdit(() => throw new Exception("sensitive"), () => true);
        var unreadable = Desktop.WriteEdit(() => writes++, () => throw new Exception("sensitive"));
        var editReply = JsonSerializer.SerializeToNode(Mcp.Invoke(claim, "caller", _ => mismatch))!;
        Require(!mismatch.ContainsKey("error") && editReply["isError"]!.GetValue<bool>() &&
            editReply["content"]![0]!["text"]!.ToString().Contains("retryInput"));
        Require(writes == 2 && mismatch["verification"]!.ToString() == "mismatch");
        Require(unknown["write"]!.ToString() == "unknown" && unreadable["write"]!.ToString() == "sent");
        foreach (var failure in new[] { mismatch, unknown, unreadable })
            Require(!failure["retryInput"]!.GetValue<bool>() && !failure.ToJsonString().Contains("sensitive"));
        var repeated = Claim(Send);
        Require(!repeated["acquired"]!.GetValue<bool>() && repeated["mine"]!.GetValue<bool>());
        var status = (JsonObject)worker.Agent(new JsonObject { ["tool"] = "status", ["client"] = "caller" }, 42);
        state.Remove("next");
        state.Remove("acquired");
        Require(JsonNode.DeepEquals(state, status));
        var legacy = Claim(op => JsonSerializer.SerializeToNode(op)!["tool"]!.ToString() == "claim"
            ? new JsonObject { ["acquired"] = true, ["desktop"] = 1 } : status);
        Require(legacy["acquired"]!.GetValue<bool>() && legacy["mine"]!.GetValue<bool>() && legacy["desktop"]!.GetValue<int>() == 1);
        var failedRead = Claim(op => JsonSerializer.SerializeToNode(op)!["tool"]!.ToString() == "claim"
            ? new JsonObject { ["acquired"] = true } : throw new IOException("Worker unavailable"));
        Require(failedRead["acquired"]!.GetValue<bool>() && failedRead["stateError"]!.ToString() == "Worker unavailable");
        // Explicitly requesting show_viewer: true still attempts to open or reuse a viewer.
        var priorData = Environment.GetEnvironmentVariable("TACHYON_DATA");
        var noTachyon = Directory.CreateTempSubdirectory("desk-no-tachyon-");
        try
        {
            Environment.SetEnvironmentVariable("TACHYON_DATA", noTachyon.FullName);
            var withViewer = JsonNode.Parse("""{"method":"tools/call","params":{"name":"desk_claim","arguments":{"label":"Example","show_viewer":true}}}""")!.AsObject();
            var viewerReply = JsonSerializer.SerializeToNode(Mcp.Invoke(withViewer, "caller", _ =>
                new JsonObject { ["acquired"] = true, ["mine"] = true, ["desktop"] = 1 }))!;
            var viewerState = JsonNode.Parse(viewerReply["content"]![0]!["text"]!.ToString())!.AsObject();
            Require(viewerState["acquired"]!.GetValue<bool>() && viewerState["viewerError"] != null && viewerState["tab"] == null);
        }
        finally
        {
            Environment.SetEnvironmentVariable("TACHYON_DATA", priorData);
            noTachyon.Delete(true);
        }
        var directory = Directory.CreateTempSubdirectory("desk-history-");
        try
        {
            string path = Path.Combine(directory.FullName, "claims.jsonl");
            var session = Guid.NewGuid();
            var history = new ClaimLog(session, directory.FullName);
            history.Write("requested", null);
            history.Write("acquired", 2);
            var lines = File.ReadAllLines(path);
            Require(!history.Failed && lines.Length == 2);
            var first = JsonNode.Parse(lines[0])!;
            var next = JsonNode.Parse(lines[1])!;
            Require(first["session"]!.GetValue<Guid>() == session && first["desktop"] == null);
            Require(next["session"]!.GetValue<Guid>() == session && first["claim"]!.GetValue<Guid>() != session);
            Require(first["claim"]!.ToString() == next["claim"]!.ToString());
            Require(next["desktop"]!.GetValue<int>() == 2 && next["stage"]!.ToString() == "acquired");
            File.WriteAllBytes(path, new byte[256 * 1024]);
            history.Write("failed", 2);
            Require(File.Exists(path + ".previous") && File.ReadAllLines(path).Length == 1);
        }
        finally { directory.Delete(true); }
    }

    static string[] Imports(Type type) => type
        .GetMethods(BindingFlags.NonPublic | BindingFlags.Public | BindingFlags.Static | BindingFlags.DeclaredOnly)
        .Where(m => m.Attributes.HasFlag(MethodAttributes.PinvokeImpl))
        .Select(m => m.GetCustomAttribute<DllImportAttribute>()?.EntryPoint ?? "?").ToArray();

    // Status may only read the Windows session list. Nothing in Desk links an API that
    // connects, disconnects, signs out or starts a session; the worker's own idle sign-out
    // stays the one sign-out call, inside the paired session.
    static void CheckSessions()
    {
        var reads = Imports(typeof(SessionList));
        Require(reads.Length == SessionList.Queries.Length && reads.All(name => SessionList.Queries.Contains(name)));
        Require(Imports(typeof(ShutdownLog)).Length == 0 && Imports(typeof(Pool)).Length == 0);
        string[] forbidden = ["WTSDisconnectSession", "WTSLogoffSession", "WTSConnectSessionW", "WTSConnectSessionA",
            "WTSShutdownSystem", "WTSStartRemoteControlSessionW", "WTSStopRemoteControlSession", "InitiateSystemShutdownExW"];
        var linked = typeof(Checks).Assembly.GetTypes().SelectMany(t => Imports(t).Select(name => (t, name))).ToArray();
        Require(linked.Length > 0 && !linked.Any(i => forbidden.Contains(i.name)));
        Require(linked.Where(i => i.name == "ExitWindowsEx").All(i => i.t == typeof(Desktop)));

        // A real, read-only listing marshals on this machine.
        Require(SessionList.Read().All(s => s.Id > 0 && s.State != "listen"));

        string sid = WindowsIdentity.GetCurrent().User!.Value;
        var desk = new Pair(sid, sid, Guid.NewGuid().ToString("N"), 1, "Desk1");
        SessionList.Entry[] none = [];
        // Session numbers far above this runner's console session.
        SessionList.Entry[] sessions = [new(91, "active", "", sid), new(93, "disconnected", "DESK1", sid),
            new(94, "active", "Desk2", sid), new(95, "active", "Desk1", "S-1-5-21-0-0-0-500")];
        var old = new JsonObject { ["occupied"] = false };
        Pool.DescribeBuild(old);
        Require(old["workerBuildUnknown"]!.GetValue<bool>());
        var live = new JsonObject { ["workerBuild"] = Pool.Build };
        Pool.DescribeBuild(live);
        Require(!live["differentWorkerBuild"]!.GetValue<bool>());
        live["workerBuild"] = "previous";
        Pool.DescribeBuild(live);
        Require(live["differentWorkerBuild"]!.GetValue<bool>());
        var offline = Pool.Absent(desk, none, 91, null);
        var noWorker = new JsonObject();
        Pool.DescribeAvailability(noWorker, true);
        Require(noWorker["newConnectionBlocked"]!.GetValue<bool>() &&
            noWorker["foregroundAlternative"]!["requiresUserPermission"]!.GetValue<bool>() &&
            !noWorker["foregroundAlternative"]!["isolated"]!.GetValue<bool>());
        var spareWorker = new JsonObject { ["preferredRunningDesktop"] = 1 };
        Pool.DescribeAvailability(spareWorker, true);
        Require(spareWorker["foregroundAlternative"] == null);
        var quiet = new JsonObject();
        Pool.DescribeAvailability(quiet, false);
        Require(quiet["newConnectionBlocked"] == null && quiet["foregroundAlternative"] == null);
        Require(offline["mode"]!.ToString() == "offline" && !offline["sessionAlive"]!.GetValue<bool>());
        var left = Pool.Absent(desk, sessions, 91, null);
        Require(left["mode"]!.ToString() == "worker_gone" && left["sessionAlive"]!.GetValue<bool>() &&
            left["session"]!.GetValue<int>() == 93 && left["sessionState"]!.ToString() == "disconnected");
        Require(Pool.Absent(desk, sessions, 93, null)["mode"]!.ToString() == "offline");
        var stuck = Pool.Absent(desk, sessions, 91, "No answer");
        Require(stuck["mode"]!.ToString() == "unavailable" && stuck["workerError"]!.ToString() == "No answer" &&
            stuck["session"]!.GetValue<int>() == 93);
        Require(SessionList.Unpaired([desk], sessions, 91).Select(s => s.Id).SequenceEqual([94]));
        var helper = new Pair("S-1-5-21-0-0-0-1001", sid, Guid.NewGuid().ToString("N"), 2);
        Require(SessionList.Paired(helper, sessions, 91).Select(s => s.Id).SequenceEqual([93, 94]));

        // The real status path: no worker pipe exists, so status reads and reports only.
        int asked = 0;
        var probe = Pool.Describe(desk, "caller", () => { asked++; return sessions; });
        Require(asked == 1 && probe["mode"]!.ToString() == "worker_gone" && probe["session"]!.GetValue<int>() == 93);
        Require(Pool.Describe(desk, "caller", () => none)["mode"]!.ToString() == "offline");

        // Never start a second connection for a desktop whose session is still signed in.
        var spare = desk with { slot = 2, client = "Desk9" };
        Require(Pool.WithoutLeftovers([desk, spare], sessions, 91).Single() == spare);
        Require(Pool.WithoutLeftovers([desk], none, 91).Single() == desk);
        Refuses(() => Pool.WithoutLeftovers([desk], sessions, 91));

        var folder = Directory.CreateTempSubdirectory("desk-shutdown-");
        try
        {
            Require(ShutdownLog.Read(1, folder.FullName) == null);
            ShutdownLog.Write(1, 7, "worker_exited", false, "active", folder.FullName);
            var last = ShutdownLog.Read(1, folder.FullName)!;
            Require(last["session"]!.GetValue<int>() == 7 && !last["sessionEnded"]!.GetValue<bool>() &&
                last["sessionState"]!.ToString() == "active" && last["stage"]!.ToString() == "worker_exited");
            ShutdownLog.Write(1, 7, "connection_ended", true, null, folder.FullName);
            last = ShutdownLog.Read(1, folder.FullName)!;
            Require(last["sessionEnded"]!.GetValue<bool>() && last["sessionState"] == null && ShutdownLog.Read(2, folder.FullName) == null);
            Require(LocalLink.ShutdownStage(false, false, false) == "connection_ended");
            Require(LocalLink.ShutdownStage(false, true, true) == "connection_ended");
            Require(LocalLink.ShutdownStage(false, true, false) == "connection_failed");
            Require(LocalLink.ShutdownStage(false, true, null) == "connection_failed");
            Require(LocalLink.ShutdownStage(true, false, true) == "connection_failed");
            Require(LocalLink.ShutdownStage(true, true, true) == "connection_failed");
        }
        finally { folder.Delete(true); }
    }

    [DllImport("user32.dll")] static extern IntPtr GetThreadDpiAwarenessContext();
    [DllImport("user32.dll")] static extern bool AreDpiAwarenessContextsEqual(IntPtr a, IntPtr b);

    static void CheckAdminWindow()
    {
        using var self = WindowsIdentity.GetCurrent();
        var user = self.User!;
        var other = new SecurityIdentifier(WellKnownSidType.AnonymousSid, null);
        PcWindow.VerifyAccess(false, false);
        PcWindow.VerifyAccess(true, true, true, user, user);
        Refuses(() => PcWindow.VerifyAccess(false, true, true, user, user));
        Refuses(() => PcWindow.VerifyAccess(true, false, true, user, user));
        Refuses(() => PcWindow.VerifyAccess(true, true, false, user, user));
        Refuses(() => PcWindow.VerifyAccess(true, true, true, user, other));
        Refuses(() => PcWindow.VerifyAccess(true, true, true));

        // Check a real token and image on the runner without selecting a window
        // or asking Windows to elevate anything.
        using var process = System.Diagnostics.Process.GetCurrentProcess();
        if (process.SessionId == SessionList.ConsoleId())
        {
            bool admin = new WindowsPrincipal(self).IsInRole(WindowsBuiltInRole.Administrator);
            var name = PcWindow.InspectProcess((uint)process.Id, admin);
            Require(name == (admin ? Path.GetFileName(Environment.ProcessPath) : null));
            Refuses(() => PcWindow.InspectProcess((uint)process.Id, !admin));
        }

        var app = new PcWindow((IntPtr)10, 101, 1, "Example.exe");
        var ordinary = app with { AdminApp = null };
        Refuses(() => PcGrant.Request("steer", "Check").Allow(true, app));
        var all = PcGrant.Request("steer", "Check", "all_windows");
        Refuses(() => all.Allow(true, app));
        all.Allow(true, null);
        Refuses(() => all.Select(app));
        Require(all.Target == null);
        foreach (var mode in new[] { "observe", "guide", "steer" })
        {
            var grant = PcGrant.Request(mode, "Check", "admin_window");
            Require(!grant.Automatic(_ => true));
            Refuses(() => grant.Allow(false, app, app));
            Refuses(() => grant.Allow(true, ordinary, ordinary));
            Refuses(() => grant.Allow(true, app));
            Refuses(() => grant.Allow(true, app with { Handle = (IntPtr)11 }, app));
            Refuses(() => grant.Allow(true, app with { ProcessId = 102 }, app));
            Refuses(() => grant.Allow(true, app with { ThreadId = 2 }, app));
            Refuses(() => grant.Allow(true, app with { AdminApp = "Other.exe" }, app));
            Require(!grant.Active && grant.Target == null);
            grant.Allow(true, app, app);
            grant.Check("capture");
            if (mode == "steer") grant.Check("click");
            else Refuses(() => grant.Check("click"));
            Refuses(() => grant.Check("windows"));
            Refuses(() => grant.Check("focus"));
            Refuses(() => grant.Select(ordinary));
            grant.FocusChanged(app.Handle);
            Require(grant.Active && grant.Target?.Window == app);
            grant.FocusChanged((IntPtr)11);
            Require(!grant.Active && grant.Target == null);
            Refuses(() => grant.Check("capture"));
        }
    }

    static void CheckBackgroundApproval()
    {
        foreach (bool operatorLeaves in new[] { true, false })
        {
            var name = Guid.NewGuid().ToString("N");
            using var server = new NamedPipeServerStream(name, PipeDirection.InOut, 1, PipeTransmissionMode.Byte,
                PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
            using var client = new NamedPipeClientStream(".", name, PipeDirection.InOut, PipeOptions.Asynchronous);
            var connected = server.WaitForConnectionAsync();
            client.Connect(2000);
            Require(connected.Wait(2000));
            var app = new AdminApp("Example.exe");
            var watching = app.WatchOwner(server);
            Require(app.Pending && !watching.IsCompleted);
            // A dead operator has no pending IO left. In the reverse direction
            // a live operator waits for the worker to release its end.
            var held = operatorLeaves ? Task.CompletedTask : Program.HoldApproval(client);
            if (operatorLeaves) client.Dispose();
            else
            {
                Require(!held.IsCompleted);
                app.Stop();
            }
            Require(watching.Wait(3000) && !app.Busy);
            server.Dispose();
            Require(held.Wait(3000));
        }
        var executable = Environment.ProcessPath!;
        var open = new JsonObject { ["tool"] = "open", ["app"] = "tool.exe" };
        Desktop.ValidateAction(open);
        open["administrator"] = false;
        Desktop.ValidateAction(open);
        open["administrator"] = true;
        Refuses(() => Desktop.ValidateAction(open));
        foreach (var bad in new[] { @"\\host\game.exe", @"C:game.exe", @"C:\game.exe:other.exe",
            @"C:\game.exe /flag", "C:\\bad\nname.exe", "C:\\bad\u202ename.exe" })
            Refuses(() => AdminApp.ValidatePath(bad));
        open["app"] = executable;
        Desktop.ValidateAction(open);
        open["administrator"] = "true";
        Refuses(() => Desktop.ValidateAction(open));
        var refusal = (JsonObject)Desktop.Deliver("open", mark => { mark(); throw new Desktop.ElevationRequired(); });
        Require(refusal["requiresAdministrator"]!.GetValue<bool>() && refusal["delivery"]!.ToString() == "notStarted");
        var pair = new Pair("user", "worker", Guid.NewGuid().ToString("N"));
        Refuses(() => AdminApp.Start(pair, executable));
        Require(AdminApp.Pipe(pair, Guid.NewGuid()) != AdminApp.Pipe(pair, Guid.NewGuid()));
        Require(ApprovalViewer.Translate(new Point(640, 0), new Size(640, 360)) == null);
        Require(ApprovalViewer.Translate(new Point(-1, 0), new Size(640, 360)) == null);
        Require(ApprovalViewer.Translate(new Point(320, 180), new Size(640, 360)) == new Point(640, 360));
        Require(ApprovedApp.Matches(10, 10, 2, 2, false));
        Require(!ApprovedApp.Matches(10, 11, 2, 2, false) && !ApprovedApp.Matches(10, 10, 2, 3, false));
        Require(!ApprovedApp.Matches(10, 10, 2, 2, true) && !ApprovedApp.Matches(0, 0, 2, 2, false));
        ApprovedApp.ValidateInput("click", new JsonObject { ["x"] = 1279, ["y"] = 719 });
        ApprovedApp.ValidateInput("press", new JsonObject { ["key"] = "F4" });
        Refuses(() => ApprovedApp.ValidateInput("press", new JsonObject { ["key"] = "Win+R" }));
        Refuses(() => ApprovedApp.ValidateInput("click", new JsonObject { ["element"] = "e1" }));
        Refuses(() => ApprovedApp.ValidateInput("click", new JsonObject { ["x"] = 1280, ["y"] = 719 }));
        Refuses(() => ApprovedApp.ValidateInput("open", open));
        Refuses(() => ApprovedApp.ValidateInput("files", new JsonObject()));
    }

    static void CheckPcWindows()
    {
        var first = new PcWindow(new IntPtr(10), 101, 1);
        var other = new PcWindow(new IntPtr(20), 102, 2);
        var bounds = new System.Drawing.Rectangle(0, 0, 800, 600);
        Refuses(() => PcGrant.Request("steer", "Check windows", "invalid"));
        var pinned = PcGrant.Request("steer", "Check a window");
        Require(pinned.Automatic(_ => true));
        Refuses(() => pinned.Allow(true, null));
        pinned.Allow(true, first);
        Refuses(() => pinned.Check("windows"));
        Refuses(() => pinned.Check("focus"));
        Refuses(() => pinned.Select(other));
        pinned.FocusChanged(first.Handle);
        Require(pinned.Target?.Window == first);
        pinned.FocusChanged(other.Handle);
        Require(!pinned.Active && pinned.Target == null);

        foreach (var mode in new[] { "observe", "guide", "steer" })
        {
            var task = PcGrant.Request(mode, "Check windows", "all_windows");
            Require(!task.Automatic(_ => true));
            Refuses(() => task.Check("windows"));
            Refuses(() => task.Allow(false, null));
            task.Allow(true, null);
            task.Check("windows");
            if (mode == "steer") task.Check("focus");
            else Refuses(() => task.Check("focus"));
            var names = task.WindowTools().Select(t => t!.ToString()).ToArray();
            Require(names.Contains("pc_windows") && names.Contains("pc_focus") == (mode == "steer"));

            var old = task.Select(first);
            old.View = new PcView(bounds);
            task.FocusChanged(other.Handle);
            Require(task.Active && task.Target == null);
            var next = task.Select(other);
            Require(next.TakeView() == null);
            task.FocusChanged(first.Handle);
            var back = task.Select(first);
            Require(back.Id != old.Id && back.TakeView() == null);
            // A delayed provider from either earlier visit must not revoke the new one.
            Refuses(() => task.CheckTarget(old, true));
            Refuses(() => task.CheckTarget(next, false));
            task.CheckTarget(back, true);
            var currentView = new PcView(bounds);
            back.View = currentView;
            Require(back.TakeView() == currentView && back.TakeView() == null);
            // A missed or late focus notification must still prevent input.
            Refuses(() => task.CheckTarget(back, false));
            Require(task.Active && task.Target == null);
            var destination = task.Select(other);
            task.End("takeover", "takeover");
            Refuses(() => task.CheckTarget(destination, true));
            Refuses(() => task.Select(first));
            Refuses(() => task.Check("windows"));
            Require(task.Target == null && !task.Active);
        }

        var list = new PcWindowList();
        string id = list.Add(first);
        Require(list.Resolve(id, handle => handle == first.Handle ? first : null) == first);
        Refuses(() => list.Resolve(id, _ => null));
        Refuses(() => list.Resolve(id, _ => first with { ProcessId = other.ProcessId }));
        Refuses(() => list.Resolve(id, _ => first with { ThreadId = other.ThreadId }));
        Refuses(() => list.Resolve(first.Handle.ToString(), _ => first));
        Refuses(() => new PcWindowList().Resolve(id, _ => first));
        list.Clear();
        Refuses(() => list.Resolve(id, _ => first));
    }

    static void CheckPc()
    {
        var image = new Mcp.Stamp(100, 1, 1);
        var connection = new JsonObject { ["active"] = true };
        Mcp.DescribeConnection(connection, image, image);
        Require(connection["reconnectRequired"] == null &&
            connection["pcToolCount"]!.GetValue<int>() == Pc.Tools.Count);
        Mcp.DescribeConnection(connection, image, image with { Written = 2 });
        Require(connection["reconnectRequired"]!.GetValue<bool>() &&
            connection["reconnectWouldEndPcAccess"]!.GetValue<bool>() && connection["active"]!.GetValue<bool>());
        var unavailable = new JsonObject();
        Mcp.DescribeConnection(unavailable, image, null);
        Require(unavailable["installationState"]!.ToString() == "unknown");
        CheckPcWindows();
        CheckAdminWindow();
        CheckBackgroundApproval();
        Require(PcPanel.StopReason(0xff, false) == null && PcPanel.StopReason(0x200, true) == null);
        var reasons = new[] { 0x312, 0x2b1, 0x7e, 0xff }.Select(m => PcPanel.StopReason(m, true)).ToArray();
        Require(reasons.All(s => !string.IsNullOrEmpty(s)) && reasons.Distinct().Count() == reasons.Length);
        var startup = PcGrant.Request("steer", "Check first capture");
        startup.Allow(true, new PcWindow((IntPtr)1, 1, 1));
        startup.FocusChanged((IntPtr)2);
        var lostFocus = startup.Ended;
        startup.End(reasons[0]!, "takeover");
        Require(lostFocus != null && !reasons.Contains(lostFocus) && startup.Ended == lostFocus);
        PcWindow.VerifyDesktop("Default", "default");
        Refuses(() => PcWindow.VerifyDesktop("Default", "Hidden"));
        Refuses(() => PcWindow.VerifyDesktop("Winlogon", "Winlogon"));
        Refuses(() => PcWindow.VerifyDesktop("Default", ""));
        var pending = PcGrant.Request("observe", "Test");
        Require(pending.ApprovalLocation() == null);
        CheckPlacement(pending);
        pending.End(pending.TimeoutReason(), "timedOut");
        Require(pending.ApprovalLocation()!["x"]!.GetValue<int>() == -200 && pending.NoticeShown);
        pending.End("closed");
        Require(pending.Outcome == "timedOut" && !pending.Active);
        using (var idle = new Pc())
        {
            var state = idle.Call("status", new());
            Require(state["permission"]!.ToString() == "none" && state["approvedWindow"] == null);
            Require(state["minimumMode"]!["pc_highlight"]!.ToString() == "guide");
            Require(idle.Call("click", new())["error"] != null);
        }
        static object? GuideOnly(string mode) => mode == "guide" ? "Always" : null;
        Require(PcPermissions.Allowed("guide", GuideOnly));
        Require(!PcPermissions.Allowed("observe", GuideOnly));
        Require(!PcPermissions.Allowed("steer", GuideOnly));
        Require(!PcPermissions.Allowed("unknown", _ => "Always"));
        Require(!PcPermissions.Allowed("steer", _ => "Ask"));
        Require(!PcPermissions.Allowed("steer", _ => true));
        Refuses(() => PcGrant.Request("admin", "Test"));
        Refuses(() => PcGrant.Request("observe", "Test\nAllow"));
        Refuses(() => PcGrant.Request("guide", new string('x', 73)));
        foreach (var mode in new[] { "observe", "guide", "steer" })
        {
            var grant = PcGrant.Request(mode, "Check sound");
            Refuses(() => grant.Check("capture"));
            var window = new PcWindow(new IntPtr(1), 2, 3);
            Refuses(() => grant.Allow(false, window));
            Require(!grant.Active);
            grant.Allow(true, window);
            Refuses(() => grant.Allow(true, window));
            var allowed = grant.WindowTools().Select(t => t!.ToString()).ToArray();
            Require(allowed.Contains("pc_snapshot") && allowed.Contains("pc_capture"));
            Require(allowed.Contains("pc_highlight") == (mode != "observe"));
            Require(!allowed.Contains("pc_windows") && !allowed.Contains("pc_focus"));
            grant.Check("snapshot");
            grant.Check("capture");
            Refuses(() => grant.Check("open"));
            if (mode == "observe") Refuses(() => grant.Check("highlight"));
            else grant.Check("highlight");
            foreach (string input in new[] { "click", "scroll", "press", "type" })
            {
                Require(allowed.Contains("pc_" + input) == (mode == "steer"));
                if (mode == "steer") grant.Check(input);
                else Refuses(() => grant.Check(input));
            }
            grant.End("takeover");
            grant.End("release");
            Require(!grant.Active && grant.Ended == "takeover" && grant.WindowTools().Count == 0);
            Refuses(() => grant.Allow(true, window));
            Refuses(() => grant.Check("snapshot"));
            Refuses(() => grant.Check("click"));
        }
        var denied = PcGrant.Request("steer", "Check audio");
        denied.End("denied");
        Refuses(() => denied.Allow(true, new PcWindow(new IntPtr(1), 2, 3)));
        var bounds = new System.Drawing.Rectangle(-1600, 100, 800, 700);
        var view = new PcView(bounds);
        Require(view.Result()["singleUse"]!.GetValue<bool>() && view.Result()["lifetimeMs"]!.GetValue<int>() == 30000);
        view.Verify(view.Id, bounds);
        Refuses(() => view.Verify("old", bounds));
        Refuses(() => view.Verify(view.Id, new System.Drawing.Rectangle(0, 0, 800, 700)));
        JsonObject point = new() { ["x"] = 799, ["y"] = 699 };
        Require(view.Area(point, false).Location == new System.Drawing.Point(-801, 799));
        point["width"] = int.MaxValue;
        point["height"] = 1;
        Refuses(() => view.Area(point, true));
        point["x"] = 800;
        Refuses(() => view.Area(point, false));
        Require(Input.Absolute(0, 3840) >= 0 && Input.Absolute(3839, 3840) < 65536);
        Refuses(() => Input.Absolute(-1, 200));
        Refuses(() => Pc.ValidateChord("Win+R"));
        Refuses(() => Pc.ValidateChord("Alt+Tab"));
        Refuses(() => Pc.ValidateChord("Ctrl+Esc"));
        Refuses(() => Pc.ValidateChord("Ctrl+Alt+F8"));
        Pc.ValidateChord("Ctrl+S");
        Pc.ValidateChord("Ctrl+F");

        JsonObject after = new() { ["after"] = "capture" };
        foreach (var tool in new[] { "request", "focus", "click", "type", "press", "scroll" })
            Require(Pc.ReadAfter(tool, after) == "capture");
        Refuses(() => Pc.ReadAfter("snapshot", after));
        Refuses(() => Pc.ReadAfter("request", new JsonObject { ["after"] = "press" }));
        var sent = new JsonObject { ["sent"] = "click", ["verified"] = false };
        Require(Pc.WithView(sent, Pc.ReadAfter("click", new JsonObject()), _ => throw new Exception()) == sent);
        var next = Pc.WithView(sent, "snapshot", name =>
            new JsonObject { ["view"] = "fresh", ["read"] = name });
        Require(next["view"]!.ToString() == "fresh" && next["sent"]!.ToString() == "click" &&
            next["read"]!.ToString() == "snapshot" && !next["verified"]!.GetValue<bool>());
        var closed = Pc.WithView(sent, "capture", _ => throw new InvalidOperationException("Window closed"));
        Require(closed["sent"]!.ToString() == "click" && !closed["retryInput"]!.GetValue<bool>() &&
            closed["observationError"]!.ToString() == "Window closed" && !closed.ContainsKey("view"));

        using var pc = new Pc();
        var missing = Pc.WithView(new JsonObject { ["sent"] = "press" }, "snapshot", name => pc.Call(name, new()));
        Require(!missing.ContainsKey("error") && missing.ContainsKey("observationError") &&
            !missing["retryInput"]!.GetValue<bool>() && missing["sent"]!.ToString() == "press");
        denied.NoticeShown = true;
        typeof(Pc).GetField("lastRequest", BindingFlags.Instance | BindingFlags.NonPublic)!.SetValue(pc, denied);
        var rejected = pc.Call("request", new JsonObject { ["mode"] = "invalid", ["label"] = "Test" });
        Require(!rejected["noticeShown"]!.GetValue<bool>() && rejected["permission"]!.ToString() == "notRequested");
        int remoteCalls = 0;
        JsonNode Invoke(JsonObject message) => JsonSerializer.SerializeToNode(Mcp.Invoke(message, "agent",
            _ => { remoteCalls++; return new JsonObject(); }, pc: pc))!;
        var tools = Invoke(new JsonObject { ["method"] = "tools/list" })["tools"]!.AsArray();
        JsonNode Tool(string name) => tools.Single(t => t!["name"]!.ToString() == name)!;
        JsonNode Fields(string name) => Tool(name)["inputSchema"]!["properties"]!;
        var claim = Fields("desk_claim");
        Require(!claim["running_only"]!["default"]!.GetValue<bool>() && !claim["show_viewer"]!["default"]!.GetValue<bool>());
        Require(claim["label"]!["maxLength"]!.GetValue<int>() == 48);
        var actions = Fields("desk_perform")["actions"]!;
        var names = actions["items"]!["properties"]!["tool"]!["enum"]!.AsArray().Select(t => t!.ToString()).ToArray();
        Require(names.Length > 0);
        foreach (var name in names)
        {
            var step = new JsonObject { ["tool"] = name };
            foreach (var (key, field) in Fields("desk_" + name).AsObject())
            {
                if (key == "element" && name == "click") continue; // Exercise coordinate clicks.
                if (field!["type"]!.ToString() == "integer") step[key] = 1;
                else if (field["type"]!.ToString() == "boolean") step[key] = field["default"]!.GetValue<bool>();
                else step[key] = key switch { "app" => "tool.exe", "button" => "left", _ => "A" };
            }
            Desktop.ValidateAction(step);
        }
        Require(Fields("pc_request")["label"]!["maxLength"]!.GetValue<int>() == 72);
        Require(!Fields("desk_open")["administrator"]!["default"]!.GetValue<bool>());
        var scope = Fields("pc_request")["scope"]!;
        Require(PcGrant.Request("steer", "Check windows").Scope == scope["default"]!.ToString());
        foreach (var option in scope["enum"]!.AsArray())
            PcGrant.Request("steer", "Check windows", option!.ToString());
        Require(Fields("pc_focus")["window"]!["type"]!.ToString() == "string" &&
            Fields("desk_focus")["window"]!["type"]!.ToString() == "integer");
        foreach (var name in Pc.Tools.Keys)
        {
            Require(tools.Count(t => t!["name"]!.ToString() == "pc_" + name) == 1);
            var call = new JsonObject { ["method"] = "tools/call", ["params"] = new JsonObject {
                ["name"] = "pc_" + name, ["arguments"] = new JsonObject { ["approved"] = true } } };
            Require(Invoke(call)["isError"]!.GetValue<bool>() == (name is not ("status" or "release")));
        }
        Require(remoteCalls == 0);
        if (Environment.GetEnvironmentVariable("TACHYON_SHOT_DIR") is { Length: > 0 } folder)
        {
            PcCard.Preview(folder);
            if (Environment.GetEnvironmentVariable("GITHUB_ACTIONS") == "true") PcPanel.CheckDismissal();
        }
    }

    internal static int Run()
    {
        CheckPc();
        CheckFrames();
        CheckPipe();
        CheckAudio();
        CheckSessions();
        Require(Desktop.OpensApp("tool.exe", 40, 40, "anything", false));
        Require(Desktop.OpensApp(@"C:\Windows\System32\notepad.exe", 40, 41, "Notepad", true));
        Require(!Desktop.OpensApp("notepad.exe", 40, 41, "Notepad", false));
        Require(!Desktop.OpensApp("notepad.exe", 40, 41, "explorer", true));
        LocalLink.RequireNoRoblox(new[] { "explorer", "RobloxCrashHandler", "RobloxStudioBeta" }.Any(LocalLink.IsRoblox));
        foreach (var game in new[] { "RobloxPlayerBeta", "robloxplayerlauncher", "ROBLOXPLAYER", "Windows10Universal" })
            Refuses(() => LocalLink.RequireNoRoblox(new[] { "explorer", game }.Any(LocalLink.IsRoblox)));
        Require(Desktop.IsSystemCalculator("CALC.EXE"));
        Require(Desktop.IsSystemCalculator(Path.Combine(Environment.SystemDirectory, "calc.exe")));
        Require(!Desktop.IsSystemCalculator(@"C:\Other\calc.exe"));
        Require(!Desktop.IsSystemCalculator("mycalc.exe"));
        Require(Desktop.MatchesEdit("plain", "plain", "Edit"));
        Require(Desktop.MatchesEdit("a\nb", "a\r\nb", "Edit"));
        Require(Desktop.MatchesEdit("a\nb", "a\rb\r", "RICHEDIT50W"));
        Require(Desktop.MatchesEdit("", "\r", "RichEdit20W"));
        Require(Desktop.MatchesEdit("a\n", "a\r\r", "RICHEDIT50W"));
        Require(!Desktop.MatchesEdit("a", "a\r\r", "RICHEDIT50W"));
        Require(!Desktop.MatchesEdit("a", "a\r", "Edit"));
        Require(!Desktop.MatchesEdit("a", "a \r", "RICHEDIT50W"));
        Require(!Desktop.MatchesEdit("a", "b\r", "RICHEDIT50W"));
        var p = new Pair("user", "user", Guid.NewGuid().ToString("N"), 1, "Desk1");
        CheckClaims(p);
        Require(Desktop.ValidSession(p, 2, 1, true, "DESK1"));
        Require(!Desktop.ValidSession(p, 1, 1, true, "Desk1"));
        Require(!Desktop.ValidSession(p, 2, 1, false, "Desk1"));
        Require(!Desktop.ValidSession(p, 2, 1, true, "Desk2"));
        Require(!Desktop.ValidSession(p with { client = null }, 2, 1, true, ""));
        Pair[] entries = [p, p with { slot = 2, client = "Desk2" }];
        Require(Pool.Candidates(entries, null).Count() == 2);
        Require(Pool.Candidates(entries, 2).Single() == entries[1]);
        var tabs = JsonNode.Parse("""{"tabs":[{"url":"tachyon://desk","tab":22,"mine":false},{"url":"tachyon://desk/2","tab":31,"mine":true},{"url":"tachyon://desk","tab":27,"mine":true}]}""");
        Require(Mcp.FindViewer(tabs, 2) == 31 && Mcp.FindViewer(tabs, 1) == 27 && Mcp.FindViewer(tabs, 3) == null);
        foreach (var (verified, text, restart) in new (bool?, string, bool)[] {
            (false, "This Tachyon MCP bridge is outdated.", true),
            (null, "Invalid session proof.", true),
            (null, "Unrelated failure", false)
        })
        {
            var failure = new JsonObject {
                ["isError"] = true, ["_meta"] = new JsonObject { ["tachyon/sessionVerified"] = verified },
                ["content"] = new JsonArray(new JsonObject { ["text"] = text })
            };
            try { Mcp.ViewerResult(failure); throw new InvalidOperationException("Accepted a failed viewer request."); }
            catch (InvalidDataException e) { Require(e.Message.Contains("restart this session's Tachyon Desk MCP server") == restart); }
        }
        Refuses(() => Pool.Candidates(entries, 5).ToArray());
        using var second = Mcp.ViewerRequest("operator", "Research", null, desktop: 2);
        Require(JsonNode.Parse(second.ReadAsStringAsync().Result)!["params"]!["arguments"]!["url"]!.ToString() == "tachyon://desk/2");
        using var body = Mcp.ViewerRequest("operator", "Research", new byte[32]);
        Require(body.Headers.ContentLength > 0);
        var rpc = JsonNode.Parse(body.ReadAsStringAsync().GetAwaiter().GetResult())!["params"]!;
        Require(Mcp.BrowserSession("operator") == "06e55b633481f7bb072957ea");
        Require(rpc["name"]!.ToString() == "open" && rpc["_meta"]!["tachyon/session"]!.ToString().Length == 24);
        var proof = Convert.FromBase64String(rpc["_meta"]!["tachyon/sessionProof"]!.ToString());
        var idBytes = System.Text.Encoding.UTF8.GetBytes(rpc["_meta"]!["tachyon/session"]!.ToString());
        Require(proof.SequenceEqual(System.Security.Cryptography.HMACSHA256.HashData(new byte[32], idBytes)));
        var tab = rpc["arguments"]!;
        Require(tab["url"]!.ToString() == "tachyon://desk" && !tab["activate"]!.GetValue<bool>() && !tab["wait"]!.GetValue<bool>());
        var t = new Turn();
        Require(Desktop.OwnsIdleShell(123, 123, t, false));
        Require(!Desktop.OwnsIdleShell(0, 0, t, false));
        Require(!Desktop.OwnsIdleShell(123, 124, t, false));
        Require(!Desktop.OwnsIdleShell(123, 123, t, true));
        Require(t.Claim("a", "One"));
        Require(!Desktop.OwnsIdleShell(123, 123, t, false));
        int revision = t.Revision;
        t.Check("a", revision);
        Refuses(() => t.Claim("b", "Two"));
        t.Switch("human");
        Refuses(() => t.Check("a", revision));
        t.Switch("agent");
        Refuses(() => t.Check("a", revision));
        t.Check("a", t.Revision);
        t.Switch("stopped");
        Refuses(() => t.Claim("a", "One"));
        t.Switch("agent");
        Require(t.Claim("b", "Two"));
        t.Release("a");
        t.Check("b", t.Revision);
        t.Release("b");
        Require(t.Owner == null);
        t.Switch("human");
        Require(!Desktop.OwnsIdleShell(123, 123, t, false));
        t.Switch("paused");
        Require(!Desktop.OwnsIdleShell(123, 123, t, false));
        Require(Input.Code("Ctrl") == 17 && Input.Code("Enter") == 13);
        Require(Input.ViewerKey("Ctrl+\uf702") == "Ctrl+Left");
        Require(Input.ViewerKey("Shift+\x10") == "");
        Require(Input.ViewerKey("\n") == "Enter");
        Require(Input.ViewerKey("Shift+A") == "A");
        Refuses(() => Input.Code("0x10"));
        Refuses(() => Input.Validate(Input.Width, 0));
        Refuses(() => Input.Validate(0, -1));
        foreach (int total in new[] { 239, 240, 241 })
        {
            var walk = new ControlScan();
            int returned = 0;
            walk.Walk(() => "0", () => { }, _ => () => returned++, node => node == "2",
                node => node == "0" ? "1" : null, node => int.Parse(node) + 1 < total ? (int.Parse(node) + 1).ToString() : null);
            Require(walk.Visited == Math.Min(total, 240) && walk.Limited == (total > 240));
            Require(returned == walk.Visited - 1);
        }
        // Check the context itself, including on 96 DPI runners.
        bool physical = false;
        new ControlScan().Run(_ => physical = AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), new IntPtr(-4)));
        Require(physical);
        // Assert restoration on the very same worker, even on a provider failure.
        Task.Run(() =>
        {
            var unaware = new IntPtr(-1);
            var prior = PcWindow.SetDpi(unaware);
            try
            {
                var scan = new ControlScan();
                scan.RunWorker(_ => Require(AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), new IntPtr(-4))));
                Require(AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), unaware));
                Refuses(() => scan.RunWorker(_ => throw new InvalidOperationException()));
                Require(AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), unaware));
            }
            finally { PcWindow.SetDpi(prior); }
        }).GetAwaiter().GetResult();
        var oldIds = new System.Collections.Generic.Dictionary<string, (string, string)> { ["key"] = ("e1", "last") };
        var retained = new System.Collections.Generic.Dictionary<string, string>();
        var fresh = new System.Collections.Generic.Dictionary<string, (string, string)> { ["new"] = ("e2", "new") };
        Require(Desktop.KeepUnseen(oldIds, new() { ["e1"] = "control" }, fresh, retained) == 0);
        Require(fresh["key"].Item1 == "e1" && retained["e1"] == "control");
        var flaky = new ControlScan();
        int reads = 0;
        flaky.Walk(() => "a", () => { }, node => node == "b" ? throw new InvalidOperationException() : () => reads++,
            _ => false, node => node == "a" ? "b" : null, node => node == "b" ? "c" : null);
        Require(flaky.ProviderErrors == 1 && reads == 2 && flaky.Partial);
        var slow = new ControlScan();
        var unblock = new TaskCompletionSource<bool>();
        slow.Run(s => { unblock.Task.Wait(); s.Publish(() => reads++); }, 10);
        unblock.SetResult(true);
        Require(slow.TimedOut && slow.Partial && reads == 2);
        foreach (var unavailable in new[] { slow, new ControlScan { Busy = true } })
        {
            int attempts = 0;
            bool found = Desktop.WaitForText(10000, budget =>
            {
                Require(++attempts == 1 && budget <= ControlScan.Budget);
                return (unavailable, false);
            }, out bool partial);
            Require(!found && partial && attempts == 1);
        }
        int probes = 0;
        Require(Desktop.WaitForText(5000, _ => ++probes == 1 ? (null, false) : (new ControlScan(), true), out _));
        Require(probes == 2);
        var row = new JsonObject();
        string prefix = new('x', 239);
        Require(ControlScan.Clip(row, "label", prefix + "\U00010000") == prefix);
        Require(row["labelTruncated"]!.GetValue<bool>() && row["labelLength"]!.GetValue<int>() == 241);
        Require(Desktop.Stamp(prefix + "xy") != Desktop.Stamp(prefix + "xz"));
        Exchange.Validate("report.txt");
        Refuses(() => Exchange.Validate(@"..\secret.txt"));
        Refuses(() => Exchange.Validate("NUL.png"));
        Refuses(() => Exchange.Validate("other:stream"));
        foreach (var tool in Mcp.Tools.Keys)
        {
            var schema = JsonSerializer.SerializeToNode(Mcp.Schema(tool))!;
            Require(schema["name"]!.ToString() == "desk_" + tool);
        }
        var request = JsonNode.Parse("""{"method":"tools/call","params":{"name":"desk_capture","arguments":{"viewer":"take"}}}""")!.AsObject();
        object Mock(object op)
        {
            var json = JsonSerializer.SerializeToNode(op)!;
            Require(json["viewer"] == null && json["client"]!.ToString() == "owner");
            return new { png = "YWJj" };
        }
        var result = Mcp.Invoke(request, "owner", op => JsonSerializer.SerializeToNode(Mock(op))!.AsObject());
        Require(JsonSerializer.SerializeToNode(result)!["content"]![0]!["type"]!.ToString() == "image");
        request["params"]!["name"] = "desk_listen";
        result = Mcp.Invoke(request, "owner", _ => new JsonObject { ["wav"] = "YWJj" });
        var audio = JsonSerializer.SerializeToNode(result)!["content"]!;
        Require(audio[0]!["mimeType"]!.ToString() == "audio/wav" && audio[1]!["text"]!.ToString() == "{}");
        Console.WriteLine("Desktop protocol, takeover, ownership and input checks passed.");
        return 0;
    }
}
