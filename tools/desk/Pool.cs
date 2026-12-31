using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading;

namespace TachyonDesk;

sealed class DeskBusy() : InvalidOperationException("The desktop is busy or paused.");

sealed class Pool
{
    Pair? held;
    Guid? claimSession;
    internal static readonly string Build = typeof(Pool).Assembly.ManifestModule.ModuleVersionId.ToString("N");
    internal static string Sharing(bool same) => same
        ? "Separate display and input. The Windows account, files and app profiles are shared."
        : "Separate display, input and Windows account.";

    internal static void DescribeBuild(JsonObject state)
    {
        if (state["workerBuild"] is { } build)
            state["differentWorkerBuild"] = build.ToString() != Build;
        else if (state.ContainsKey("occupied"))
            state["workerBuildUnknown"] = true;
    }

    internal static void DescribeAvailability(JsonObject state, bool running)
    {
        state["robloxRunning"] = running;
        if (!running) return;
        state["newConnectionBlocked"] = true;
        if (state["preferredRunningDesktop"] == null && state["claimed"]?.GetValue<bool>() != true)
            state["foregroundAlternative"] = new JsonObject
            {
                ["tool"] = "pc_request", ["isolated"] = false, ["requiresUserPermission"] = true
            };
    }

    static void DescribeDesktop(JsonObject state, Pair pair)
    {
        state["desktop"] = pair.slot;
        state["url"] = Url(pair.slot);
        state["mainAccount"] = pair.SameLogin;
        state["accountSharing"] = Sharing(pair.SameLogin);
        DescribeBuild(state);
    }

    internal bool Owns => held != null;
    internal static string Url(int slot) => slot == 1 ? "tachyon://desk" : $"tachyon://desk/{slot}";

    internal static IEnumerable<Pair> Candidates(Pair[] entries, int? number)
    {
        if (number is < 1 or > 4) throw new ArgumentException("Desktop must be between 1 and 4.");
        foreach (var p in entries)
            if (number == null || p.slot == number) yield return p;
    }

    static JsonObject? Running(Pair p, string? client = null)
    {
        try { return Program.Call(p, new { tool = "status", client }, 80); }
        catch (TimeoutException) { return null; }
    }

    // A worker pipe that exists but did not answer belongs to a busy worker, not a missing one.
    // Listing pipe names connects to none of them.
    static bool Listening(Pair p)
    {
        try
        {
            return Directory.EnumerateFiles(@"\\.\pipe\").Any(path =>
                string.Equals(Path.GetFileName(path), p.Name, StringComparison.OrdinalIgnoreCase));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException) { return false; }
    }

    // Status stays read only: one request to the worker, else the pipe names and the Windows
    // session list. It never starts, connects, disconnects or signs out a session.
    internal static JsonObject Describe(Pair p, string? client, Func<IReadOnlyList<SessionList.Entry>> sessions)
    {
        string? problem;
        try
        {
            if (Running(p, client) is { } state) return state;
            problem = Listening(p) ? "The desktop worker is running but did not answer in time." : null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or InvalidOperationException or
            InvalidDataException or JsonException)
        {
            problem = e.Message;
        }
        JsonObject result;
        try { result = Absent(p, sessions(), SessionList.ConsoleId(), problem); }
        catch (System.ComponentModel.Win32Exception e)
        {
            result = new JsonObject { ["mode"] = problem == null ? "unknown" : "unavailable", ["mine"] = false, ["sessionCheckError"] = e.Message };
            if (problem != null) result["workerError"] = problem;
        }
        if (ShutdownLog.Read(p.slot) is { } last) result["lastShutdown"] = last;
        return result;
    }

    // No worker answered. Offline means Windows lists no session for the desktop either.
    internal static JsonObject Absent(Pair p, IReadOnlyList<SessionList.Entry> sessions, uint console, string? workerError)
    {
        var alive = SessionList.Paired(p, sessions, console);
        var result = new JsonObject
        {
            ["mode"] = workerError != null ? "unavailable" : alive.Length > 0 ? "worker_gone" : "offline",
            ["mine"] = false,
            ["sessionAlive"] = alive.Length > 0
        };
        if (workerError != null) result["workerError"] = workerError;
        if (alive.Length > 0)
        {
            result["session"] = alive[0].Id;
            result["sessionState"] = alive[0].State;
            if (workerError == null)
                result["detail"] = $"No desktop worker answers, but Windows session {alive[0].Id} is still signed in ({alive[0].State}).";
        }
        if (alive.Length > 1)
            result["moreSessions"] = new JsonArray(alive.Skip(1).Select(s => (JsonNode?)SessionList.Describe(s)).ToArray());
        return result;
    }

    // A new connection would not reach a session its worker left behind and would add a second
    // session, so only start desktops that Windows lists no session for.
    internal static List<Pair> WithoutLeftovers(List<Pair> cold, IReadOnlyList<SessionList.Entry> sessions, uint console)
    {
        var free = cold.Where(p => SessionList.Paired(p, sessions, console).Length == 0).ToList();
        if (free.Count > 0 || cold.Count == 0) return free;
        var left = SessionList.Paired(cold[0], sessions, console)[0];
        throw new InvalidOperationException($"Desktop {cold[0].slot} has no worker, but its Windows session {left.Id} is still signed in ({left.State}). " +
            "No connection was started. Ask the user before ending that session.");
    }

    static void Start(Pair p)
    {
        if (!p.SameLogin) throw new InvalidOperationException("Start the existing helper desktop manually.");
        Desktop.RequireOperator(p);
        var start = new ProcessStartInfo(Environment.ProcessPath!, $"link {p.slot}")
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            RedirectStandardInput = true
        };
        using var link = Process.Start(start) ?? throw new IOException("Could not start the local connection.");
        link.StandardInput.Close();
        var greeting = link.StandardOutput.ReadLineAsync().WaitAsync(TimeSpan.FromSeconds(55)).GetAwaiter().GetResult();
        if (greeting != "ready") throw new IOException(greeting ?? "The local desktop failed to start.");
    }

    internal JsonObject Send(object request)
    {
        var message = JsonSerializer.SerializeToNode(request)!.AsObject();
        string op = message["tool"]!.ToString();
        int? number = message["args"]?["desktop"]?.GetValue<int>();
        if (op != "claim") return Dispatch(request, message, op, number, null);
        var session = claimSession ??= Guid.NewGuid();
        var claim = new ClaimLog(session);
        claim.Write("requested", number ?? held?.slot);
        try
        {
            var result = Dispatch(request, message, op, number, claim);
            claim.Write(result["acquired"]?.GetValue<bool>() == true ? "acquired" : "declined",
                result["desktop"]?.GetValue<int>() ?? number);
            result["claimSession"] = session;
            if (claim.Failed) result["claimLogWarning"] = "Could not record the complete claim history.";
            return result;
        }
        catch
        {
            claim.Write("failed", number ?? held?.slot);
            throw;
        }
    }

    JsonObject Dispatch(object request, JsonObject message, string op, int? number, ClaimLog? claim)
    {
        if (held != null && number != null && number != held.slot && op != "desktops")
            throw new InvalidOperationException("Release your current desktop before switching.");
        if (op == "desktops" || (op == "status" && held == null))
        {
            var all = Program.Pairs().ToArray();
            List<SessionList.Entry>? sessions = null;
            var list = new JsonArray();
            foreach (var p in Candidates(all, number))
            {
                var state = Describe(p, message["client"]?.ToString(), () => sessions ??= SessionList.Read());
                DescribeDesktop(state, p);
                list.Add(state);
            }
            if (list.Count == 0) throw new InvalidOperationException("No matching desktop has been set up.");
            var available = list.FirstOrDefault(s => s?["mode"]?.ToString() == "agent" &&
                s["occupied"]?.GetValue<bool>() == false);
            var result = new JsonObject
            {
                ["desktops"] = list, ["companionBuild"] = Build,
                ["preferredRunningDesktop"] = available?["desktop"]?.DeepClone(),
                ["claimed"] = held != null
            };
            // Read only when some desktop had no worker. Lists the account's sessions no desktop claims.
            if (sessions != null)
            {
                var other = SessionList.Unpaired(all, sessions, SessionList.ConsoleId());
                if (other.Length > 0) result["otherSessions"] = new JsonArray(other.Select(s => (JsonNode?)SessionList.Describe(s)).ToArray());
            }
            try { DescribeAvailability(result, LocalLink.RobloxRunning()); }
            catch (Exception e) { result["processCheckError"] = e.Message; }
            return result;
        }
        if (op == "claim" && held == null)
        {
            var entries = Candidates(Program.Pairs().ToArray(), number).ToArray();
            if (entries.Length == 0) throw new InvalidOperationException("No matching desktop has been set up.");
            Desktop.RequireOperator(entries[0]);
            _ = new Turn().Claim(message["client"]!.ToString(), message["args"]?["label"]?.ToString() ?? "");
            using var guard = new Mutex(false, @"Local\TachyonDesk-allocate-" + entries[0].operatorSid);
            try { if (!guard.WaitOne(TimeSpan.FromSeconds(65))) throw new TimeoutException("Another desktop is starting."); }
            catch (AbandonedMutexException) { }
            try { return Allocate(entries, request, message["args"]?["running_only"]?.GetValue<bool>() ?? false, claim!); }
            finally { guard.ReleaseMutex(); }
        }
        if (held == null) throw new InvalidOperationException("Claim a desktop first.");
        var current = held;
        if (op == "status")
        {
            var state = Describe(current, message["client"]?.ToString(), SessionList.Read);
            DescribeDesktop(state, current);
            // A worker that is gone took the claim with it. One that only failed to answer keeps it.
            if (state["mine"]?.GetValue<bool>() == false && state["mode"]?.ToString() != "unavailable") held = null;
            state["claimed"] = held != null;
            return state;
        }
        try
        {
            var result = Program.Call(current, request);
            result["desktop"] = current.slot;
            return result;
        }
        finally { if (op == "release") held = null; }
    }

    internal static Pair ChooseOffline(List<Pair> cold, bool runningOnly)
    {
        if (cold.Count == 0) throw new DeskBusy();
        if (runningOnly) throw new InvalidOperationException("No available running desktop. No connection was started.");
        return cold[0];
    }

    JsonObject Allocate(Pair[] entries, object request, bool runningOnly, ClaimLog claim)
    {
        var cold = new List<Pair>();
        JsonObject Claim(Pair p)
        {
            var reply = Program.Call(p, request);
            held = p;
            DescribeDesktop(reply, p);
            return reply;
        }
        foreach (var p in entries)
        {
            var state = Running(p);
            if (state == null) { if (!Listening(p)) cold.Add(p); continue; }
            if (state["mode"]?.ToString() != "agent" || state["occupied"]?.GetValue<bool>() == true) continue;
            try { return Claim(p); } catch (DeskBusy) { }
        }
        if (cold.Count > 0 && !runningOnly) cold = WithoutLeftovers(cold, SessionList.Read(), SessionList.ConsoleId());
        var chosen = ChooseOffline(cold, runningOnly);
        claim.Write("start_requested", chosen.slot);
        Start(chosen);
        claim.Write("ready", chosen.slot);
        return Claim(chosen);
    }
}
