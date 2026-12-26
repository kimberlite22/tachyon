using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace TachyonDesk;

// The Windows session list, read only. Status and shutdown reports see sessions through these
// queries alone: nothing here connects, disconnects, signs out or starts a session.
static class SessionList
{
    internal sealed record Entry(int Id, string State, string Client, string? Sid);

    [StructLayout(LayoutKind.Sequential)]
    struct SessionInfo
    {
        public int SessionId;
        public IntPtr WinStationName;
        public int State;
    }

    [DllImport("wtsapi32.dll", EntryPoint = "WTSEnumerateSessionsW", SetLastError = true)]
    static extern bool WTSEnumerateSessions(IntPtr server, int reserved, int version, out IntPtr sessions, out int count);
    [DllImport("wtsapi32.dll", EntryPoint = "WTSQuerySessionInformationW")]
    static extern bool WTSQuerySessionInformation(IntPtr server, int session, int info, out IntPtr data, out int size);
    [DllImport("wtsapi32.dll")] static extern void WTSFreeMemory(IntPtr data);
    [DllImport("kernel32.dll")] static extern uint WTSGetActiveConsoleSessionId();

    internal static readonly string[] Queries =
        ["WTSEnumerateSessionsW", "WTSQuerySessionInformationW", "WTSFreeMemory", "WTSGetActiveConsoleSessionId"];

    static readonly string[] States =
        ["active", "connected", "connect_query", "shadow", "disconnected", "idle", "listen", "reset", "down", "init"];

    internal static uint ConsoleId() => WTSGetActiveConsoleSessionId();

    static string Text(int session, int info)
    {
        if (!WTSQuerySessionInformation(IntPtr.Zero, session, info, out var data, out int size)) return "";
        try { return size < 2 ? "" : Marshal.PtrToStringUni(data) ?? ""; }
        finally { WTSFreeMemory(data); }
    }

    internal static string ClientName(int session) => Text(session, 10);

    internal static bool ActiveRdp(int session)
    {
        // WTSConnectState must be WTSActive and WTSClientProtocolType must be RDP.
        foreach (var info in new[] { 8, 16 })
        {
            if (!WTSQuerySessionInformation(IntPtr.Zero, session, info, out var data, out int size)) return false;
            try
            {
                if (info == 8 ? size < 4 || Marshal.ReadInt32(data) != 0 : size < 2 || Marshal.ReadInt16(data) != 2)
                    return false;
            }
            finally { WTSFreeMemory(data); }
        }
        return true;
    }

    static string? Account(int session)
    {
        string user = Text(session, 5);
        if (user.Length == 0) return null;
        try { return new NTAccount(Text(session, 7), user).Translate(typeof(SecurityIdentifier)).Value; }
        catch (SystemException) { return null; }
    }

    // Signed-in sessions only: no services session and no listener.
    internal static List<Entry> Read()
    {
        if (!WTSEnumerateSessions(IntPtr.Zero, 0, 1, out var buffer, out int count))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Could not read the Windows session list.");
        try
        {
            int stride = Marshal.SizeOf<SessionInfo>();
            var list = new List<Entry>(count);
            for (int i = 0; i < count; i++)
            {
                var info = Marshal.PtrToStructure<SessionInfo>(buffer + i * stride);
                if (info.SessionId == 0 || info.State == 6) continue;
                string state = info.State >= 0 && info.State < States.Length ? States[info.State] : "unknown";
                list.Add(new Entry(info.SessionId, state, ClientName(info.SessionId), Account(info.SessionId)));
            }
            return list;
        }
        finally { WTSFreeMemory(buffer); }
    }

    // A same-login desktop is the remote session that carries its own client name. A separate
    // worker account owns each of its sessions. The console is never a desktop.
    internal static Entry[] Paired(Pair p, IEnumerable<Entry> sessions, uint console) =>
        sessions.Where(s => s.Id > 0 && (uint)s.Id != console && s.Sid == p.workerSid &&
            (!p.SameLogin || string.Equals(s.Client, p.client, StringComparison.OrdinalIgnoreCase))).ToArray();

    // Other sessions of a desktop account, such as a leftover whose client name Windows cleared.
    internal static Entry[] Unpaired(IEnumerable<Pair> pairs, IReadOnlyCollection<Entry> sessions, uint console)
    {
        var all = pairs.ToArray();
        var paired = all.SelectMany(p => Paired(p, sessions, console)).Select(s => s.Id).ToHashSet();
        return sessions.Where(s => s.Id > 0 && (uint)s.Id != console && !paired.Contains(s.Id) &&
            all.Any(p => p.workerSid == s.Sid)).ToArray();
    }

    internal static JsonObject Describe(Entry s) =>
        new() { ["session"] = s.Id, ["sessionState"] = s.State, ["client"] = s.Client };
}

// The last shutdown of each desktop as its local connection saw it. Only times, session
// numbers and states: no labels, input, names or error text.
static class ShutdownLog
{
    static string PathFor(int slot, string? root) => Path.Combine(
        root ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "TachyonDesk"),
        $"shutdown{slot}.json");

    internal static void Write(int slot, int session, string stage, bool? ended, string? state, string? root = null)
    {
        try
        {
            string path = PathFor(slot, root);
            Directory.CreateDirectory(Path.GetDirectoryName(path)!);
            File.WriteAllText(path + ".tmp", JsonSerializer.Serialize(new
            {
                utc = DateTimeOffset.UtcNow,
                session,
                stage,
                sessionEnded = ended,
                sessionState = state
            }));
            File.Move(path + ".tmp", path, true);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            Console.Error.WriteLine("Desk shutdown report unavailable.");
        }
    }

    internal static JsonObject? Read(int slot, string? root = null)
    {
        try { return JsonNode.Parse(File.ReadAllText(PathFor(slot, root)))?.AsObject(); }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or InvalidOperationException)
        {
            return null;
        }
    }
}
