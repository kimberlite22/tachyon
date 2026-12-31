using System;
using System.Collections.Generic;
using System.Text.Json.Nodes;
using static TachyonDesk.WindowApi;

namespace TachyonDesk;

// Only this grant's latest enumeration can supply a focus target. Never accept
// a raw window handle from a caller, or keep titles after returning the list.
sealed class PcWindowList
{
    readonly Dictionary<string, PcWindow> windows = new();

    internal JsonObject Read(Action check)
    {
        Clear();
        var rows = new JsonArray();
        int unavailable = 0;
        foreach (var handle in ShownWindows())
        {
            check();
            var window = PcWindow.Candidate(handle);
            if (window == null) { unavailable++; continue; }
            string title = WindowTitle(handle);
            if (!window.Matches(handle)) { unavailable++; continue; }
            var id = Add(window);
            rows.Add(new JsonObject { ["window"] = id, ["title"] = title, ["minimized"] = IsIconic(handle) });
        }
        var foreground = GetForegroundWindow();
        string? active = null;
        foreach (var (id, window) in windows)
            if (window.Matches(foreground)) { active = id; break; }
        check();
        return new JsonObject { ["windows"] = rows, ["foreground"] = active, ["unavailable"] = unavailable };
    }

    internal void Clear() => windows.Clear();

    internal string Add(PcWindow window)
    {
        var id = Guid.NewGuid().ToString("N")[..12];
        windows.Add(id, window);
        return id;
    }

    internal PcWindow Resolve(string id, Func<IntPtr, PcWindow?> inspect)
    {
        if (!windows.TryGetValue(id, out var listed) || inspect(listed.Handle) != listed)
            throw new InvalidOperationException("Window unavailable or ID expired. Read pc_windows again.");
        return listed;
    }
}
