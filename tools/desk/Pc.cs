using System;
using System.Collections.Generic;
using System.Drawing;
using System.Linq;
using System.Text.Json.Nodes;
using System.Threading;
using Microsoft.Win32;

namespace TachyonDesk;

// The local settings page writes one value per mode. Never take the
// automatic permission or notification policy from a tool argument.
static class PcPermissions
{
    const string Key = @"Software\Tachyon\PcPermissions";

    internal static bool Always(string mode)
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(Key);
            return Allowed(mode, name => key?.GetValue(name, null, RegistryValueOptions.DoNotExpandEnvironmentNames));
        }
        catch (Exception e) when (e is System.IO.IOException or UnauthorizedAccessException or System.Security.SecurityException)
        {
            return false;
        }
    }

    internal static bool Allowed(string mode, Func<string, object?> read) =>
        mode is "observe" or "guide" or "steer" && read(mode) is "Always";
}

// A grant is private to one stdio connection and one visible notification.
sealed class PcGrant(string mode, string label)
{
    internal string Mode => mode;
    internal string WindowId { get; } = Guid.NewGuid().ToString("N")[..12];
    internal string Label => label;
    int approved;
    sealed record Ending(string Reason, string Outcome);
    Ending? ended;
    internal volatile bool NoticeShown;
    internal string? Outcome => Volatile.Read(ref ended)?.Outcome;
    internal string TimeoutReason() => NoticeShown
        ? "PC approval was shown on the input desktop. No answer before timeout."
        : "PC approval timed out without a verified visible notice.";
    internal string? Ended => Volatile.Read(ref ended)?.Reason;
    internal bool Active => Volatile.Read(ref approved) != 0 && Ended == null;

    internal static PcGrant Request(string mode, string label)
    {
        if (mode is not ("observe" or "guide" or "steer"))
            throw new ArgumentException("Choose observe, guide or steer.");
        if (string.IsNullOrWhiteSpace(label) || label.Length > 72 ||
            label.Any(c => !char.IsLetterOrDigit(c) && !" .,-_()'/?".Contains(c)))
            throw new ArgumentException("Describe the task in up to 72 letters, numbers, spaces or simple punctuation.");
        return new PcGrant(mode, label);
    }

    internal void Allow(bool noticeVisible)
    {
        if (!noticeVisible) throw new InvalidOperationException("The PC notification must be visible.");
        if (Interlocked.CompareExchange(ref approved, 1, 0) != 0 || !Active)
            throw new InvalidOperationException(Ended ?? "This request was already approved.");
    }

    internal void End(string reason, string? outcome = null) =>
        Interlocked.CompareExchange(ref ended, new Ending(reason, outcome ?? (Active ? "ended" : "unavailable")), null);

    internal static string? MinimumMode(string tool) => tool switch
    {
        "snapshot" or "capture" => "observe",
        "highlight" => "guide",
        "click" or "scroll" or "type" or "press" => "steer",
        _ => null
    };

    bool Allows(string tool) => MinimumMode(tool) switch
    {
        "observe" => true,
        "guide" => mode is "guide" or "steer",
        "steer" => mode == "steer",
        _ => false
    };

    internal JsonArray WindowTools()
    {
        var tools = new JsonArray();
        if (Active)
            foreach (var tool in Pc.Tools.Keys.Where(Allows)) tools.Add("pc_" + tool);
        return tools;
    }

    internal void Check(string tool)
    {
        if (!Active) throw new InvalidOperationException(Ended ?? "No active PC permission. Stop.");
        if (!Allows(tool)) throw new InvalidOperationException($"The approved {mode} mode does not allow pc_{tool}. Check pc_status for available tools.");
    }
}

sealed class Pc : IDisposable
{
    internal static readonly Dictionary<string, (string help, string fields)> Tools = new()
    {
        ["request"] = ("Request access to the user's foreground window only when explicitly asked. Describe the task in up to 72 characters. " +
            "The user has 45 seconds to approve unless automatic permission is enabled. Never approve it yourself. " +
            "Access ends on loss of focus, takeover or release. Call pc_release when finished.", "mode label after?"),
        ["status"] = ("Check the access mode, available tools and why access ended. Does not read the screen.", ""),
        ["snapshot"] = ("Inspect up to 240 accessibility elements in the approved window. Return IDs, labels up to 240 characters, positions and states.", ""),
        ["capture"] = ("Capture the approved window as a PNG, including any overlaps. Coordinates are relative to the image. Maximum 16 million pixels.", ""),
        ["highlight"] = ("Highlight a control by ID or outline a rectangle for 8 seconds without clicking.", "view element? x? y? width? height?"),
        ["click"] = ("Click a control by ID or at window coordinates. Use the left button by default, or choose right or middle.", "view element? x? y? button? after?"),
        ["scroll"] = ("Scroll at a control or window coordinates by 1 to 20 wheel steps. Positive values scroll up, negative values scroll down.", "view element? x? y? delta after?"),
        ["type"] = ("Type up to 256 plain characters into the focused control.", "view text after?"),
        ["press"] = ("Press a key with optional Ctrl and Shift modifiers.", "view key after?"),
        ["release"] = ("End PC access immediately and dismiss the control indicator.", "")
    };

    PcPanel? panel;
    string? reason;
    PcGrant? lastRequest;

    // Validate before asking or sending input. The follow-up always goes through
    // the normal permission, focus and freshness checks and can never be an action.
    internal static string? ReadAfter(string tool, JsonObject args)
    {
        if (!args.ContainsKey("after")) return null;
        var after = args["after"]?.GetValue<string>();
        if (tool is not ("request" or "click" or "scroll" or "type" or "press") ||
            after is not ("snapshot" or "capture"))
            throw new ArgumentException("Only a snapshot or capture may follow a request or input.");
        return after;
    }

    internal static JsonObject WithView(JsonObject outcome, string? after, Func<string, JsonObject> read)
    {
        if (after == null) return outcome;
        try
        {
            var view = read(after);
            if (view["error"] is { } failure) throw new InvalidOperationException(failure.ToString());
            foreach (var field in outcome) view[field.Key] = field.Value?.DeepClone();
            return view;
        }
        catch (Exception e)
        {
            // A successful click must not become a retryable failure if the app closed.
            outcome["observationError"] = e.Message;
            outcome["retryInput"] = false;
            return outcome;
        }
    }

    internal JsonObject Call(string tool, JsonObject args)
    {
        var prior = lastRequest;
        JsonObject result;
        try { result = Execute(tool, args); }
        catch (Exception ex) { result = new JsonObject { ["error"] = ex.Message }; }
        // A rejected request that never reached Ask has no grant or notice
        // of its own. Leave any existing session intact for status/release.
        bool rejected = tool == "request" && ReferenceEquals(prior, lastRequest);
        var active = !rejected && panel?.Grant.Active == true;
        result["active"] = active;
        result["permission"] = rejected ? "notRequested" : active ? "granted" : lastRequest?.Outcome ?? "none";
        result["mode"] = active ? panel!.Grant.Mode : null;
        // An opaque identifier links observations without reading window titles.
        result["approvedWindow"] = active ? panel!.Grant.WindowId : null;
        if (tool == "request")
        {
            result["approved"] ??= false;
            result["noticeShown"] = !rejected && lastRequest?.NoticeShown == true;
        }
        if (tool == "status")
        {
            var levels = new JsonObject();
            foreach (var name in Tools.Keys)
                if (PcGrant.MinimumMode(name) is string mode) levels["pc_" + name] = mode;
            result["minimumMode"] = levels;
        }
        return result;
    }

    JsonObject Execute(string tool, JsonObject args)
    {
        string Read(string key) => args[key]?.GetValue<string>() ?? throw new ArgumentException("Missing " + key);
        if (!Tools.ContainsKey(tool)) throw new ArgumentException("Unknown PC tool.");
        var after = ReadAfter(tool, args);
        JsonObject Observe(string name) => Execute(name, new JsonObject());
        if (panel != null && !panel.Grant.Active) Dispose();
        if (tool == "release")
        {
            Dispose();
            return new JsonObject { ["released"] = true };
        }
        if (tool == "status") return new JsonObject { ["active"] = panel != null, ["mode"] = panel?.Grant.Mode,
            ["windowTools"] = panel?.Grant.WindowTools() ?? new JsonArray(), ["reason"] = reason };
        if (tool == "request")
        {
            if (panel != null) throw new InvalidOperationException("Finish the current task first.");
            var grant = PcGrant.Request(Read("mode"), Read("label"));
            reason = null;
            lastRequest = grant;
            try { PcWindow.Prepare(); panel = PcPanel.Ask(grant); }
            catch (Exception ex) { grant.End(ex.Message); reason = grant.Ended; throw; }
            return WithView(new JsonObject { ["approved"] = true, ["mode"] = grant.Mode,
                ["windowTools"] = grant.WindowTools() }, after, Observe);
        }

        var ui = panel ?? throw new InvalidOperationException(reason ?? "No PC permission. Stop.");
        ui.Grant.Check(tool);
        PcWindow.Prepare();
        var window = ui.Target;
        void Check()
        {
            ui.Grant.Check(tool);
            try { window.Check(); ui.CheckNotice(); }
            catch (Exception e) { ui.Grant.End(e.Message); Dispose(); throw; }
        }
        Check();
        var view = ui.TakeView();
        if (tool is "snapshot" or "capture")
        {
            var next = new PcView(window.Bounds());
            // A timed-out provider can return late. Its read-only checks must
            // never dispose a later grant on this connection.
            void CheckRead()
            {
                ui.Grant.Check(tool);
                try { window.Check(); ui.CheckNotice(); }
                catch (Exception e) { ui.Grant.End(e.Message); throw; }
            }
            var reply = tool == "snapshot" ? next.Snapshot(window, CheckRead) : next.Capture();
            Check();
            next.Verify(next.Id, window.Bounds());
            ui.Remember(next);
            return reply;
        }
        if (view == null) throw new InvalidOperationException("Read pc_snapshot or pc_capture first.");
        string id = Read("view");
        void Fresh()
        {
            Check();
            view.Verify(id, window.Bounds());
            ui.Grant.Check(tool);
        }
        Fresh();
        if (tool == "highlight")
        {
            var area = view.Area(args, true);
            Fresh();
            ui.Highlight(area);
            return new JsonObject { ["highlighted"] = true };
        }
        PcWindow.CheckModifiers();
        if (tool is "click" or "scroll")
        {
            var area = view.Area(args, false);
            var point = new Point(area.X + area.Width / 2, area.Y + area.Height / 2);
            int? delta = tool == "scroll" ? args["delta"]?.GetValue<int>() ?? throw new ArgumentException("Missing delta.") : null;
            string button = args["button"]?.GetValue<string>() ?? "left";
            ui.MoveAside(new Rectangle(point, new Size(1, 1)));
            var screen = PcWindow.ScreenBounds();
            Fresh();
            window.CheckPoint(point);
            ui.Grant.Check(tool);
            Input.Pointer(screen, point, button, delta);
        }
        else
        {
            window.CheckFocus();
            if (tool == "type")
            {
                string text = Read("text");
                if (text.Length is 0 or > 256 || text.Any(char.IsControl))
                    throw new ArgumentException("Use 1 to 256 plain characters.");
                Fresh();
                Input.Text(text);
            }
            else
            {
                string chord = Read("key");
                ValidateChord(chord);
                Fresh();
                Input.Chord(chord, 0);
            }
        }
        // Let the app handle queued input before the optional single read. No polling.
        if (after != null) Thread.Sleep(120);
        return WithView(new JsonObject { ["sent"] = tool, ["verified"] = false }, after, Observe);
    }

    internal static void ValidateChord(string chord)
    {
        var keys = chord.Split('+').Select(Input.Code).ToArray();
        if (keys.Length is < 1 or > 3 || keys[..^1].Any(k => k is not (16 or 17)) ||
            keys[^1] is not (8 or 9 or 13 or 27 or >= 32 and <= 40 or 45 or 46 or >= 48 and <= 57
                or >= 65 and <= 90 or >= 112 and <= 122) ||
            (keys.Contains((ushort)17) && keys[^1] == 27))
            throw new ArgumentException("Use a navigation, letter, digit or function key with optional Ctrl or Shift.");
    }

    public void Dispose()
    {
        if (panel == null) return;
        panel.Stop();
        reason = panel.Grant.Ended;
        panel = null;
    }
}
