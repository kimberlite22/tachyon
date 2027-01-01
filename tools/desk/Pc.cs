using System;
using System.Collections.Generic;
using System.Drawing;
using System.Linq;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Win32;
using static TachyonDesk.WindowApi;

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

// Each visit to a window has its own single-use views. Going A -> B -> A never
// makes a view from the first visit usable again, even at identical bounds.
sealed class PcTarget(PcWindow window)
{
    internal PcWindow Window => window;
    internal string Id { get; } = Guid.NewGuid().ToString("N")[..12];
    internal PcView? View;

    internal PcView? TakeView() => Interlocked.Exchange(ref View, null);
}

// A grant is private to one stdio connection and one visible notification.
sealed class PcGrant(string mode, string label, string scope)
{
    internal const string DefaultScope = "window";
    const string AllScope = "all_windows", AdminScope = "admin_window";
    internal static readonly string[] Scopes = [DefaultScope, AllScope, AdminScope];
    internal string Mode => mode;
    internal string Scope => scope;
    internal bool AllWindows => Scope == AllScope;
    internal bool AdminWindow => Scope == AdminScope;
    internal bool Automatic(Func<string, bool> remembered) => Scope == DefaultScope && remembered(Mode);
    internal string Label => label;
    int approved;
    sealed record Ending(string Reason, string Outcome);
    Ending? ended;
    internal volatile bool NoticeShown;
    Rectangle approvalBounds;
    internal readonly TaskCompletionSource<string> Placement = new(TaskCreationOptions.RunContinuationsAsynchronously);
    internal void RecordApproval(Rectangle bounds, Point allow, Rectangle? foreground)
    {
        approvalBounds = bounds;
        NoticeShown = true;
        var relation = foreground switch
        {
            null => "Foreground window position unavailable.",
            Rectangle area when area.Contains(bounds) => "Inside the foreground window bounds.",
            Rectangle area when area.Contains(allow) => "Partly inside the foreground window bounds, including the Allow center.",
            Rectangle area when area.IntersectsWith(bounds) => "Partly inside the foreground window bounds. Allow center is outside.",
            _ => "Outside the foreground window bounds."
        };
        Placement.TrySetResult($"PC approval at screen ({bounds.X}, {bounds.Y}), {bounds.Width} x {bounds.Height} pixels. {relation}");
    }

    internal JsonObject? ApprovalLocation() => NoticeShown && !approvalBounds.IsEmpty
        ? new JsonObject { ["x"] = approvalBounds.X, ["y"] = approvalBounds.Y,
            ["width"] = approvalBounds.Width, ["height"] = approvalBounds.Height }
        : null;
    internal string? Outcome => Volatile.Read(ref ended)?.Outcome;
    internal string TimeoutReason() => NoticeShown
        ? "PC approval was shown on the input desktop. No answer before timeout."
        : "PC approval timed out without a verified visible notice.";
    internal string? Ended => Volatile.Read(ref ended)?.Reason;
    internal bool Active => Volatile.Read(ref approved) != 0 && Ended == null;
    PcTarget? target;
    internal PcTarget? Target => Volatile.Read(ref target);

    internal static PcGrant Request(string mode, string label, string scope = DefaultScope)
    {
        if (!Scopes.Contains(scope))
            throw new ArgumentException("Unknown scope. Available scopes: " + string.Join(", ", Scopes) + ".");
        if (mode is not ("observe" or "guide" or "steer"))
            throw new ArgumentException("Choose observe, guide or steer.");
        if (string.IsNullOrWhiteSpace(label) || label.Length > 72 ||
            label.Any(c => !char.IsLetterOrDigit(c) && !" .,-_()'/?".Contains(c)))
            throw new ArgumentException("Describe the task in up to 72 letters, numbers, spaces or simple punctuation.");
        return new PcGrant(mode, label, scope);
    }

    internal void Allow(bool noticeVisible, PcWindow? window, PcWindow? shownAdmin = null)
    {
        if (!noticeVisible) throw new InvalidOperationException("The PC notification must be visible.");
        if (!AllWindows && window == null) throw new InvalidOperationException("Bring an app window to the front.");
        if (AdminWindow != (window?.AdminApp != null) || (AdminWindow && window != shownAdmin))
            throw new InvalidOperationException("The administrator window does not match the approval.");
        if (Interlocked.CompareExchange(ref approved, 1, 0) != 0 || !Active)
            throw new InvalidOperationException(Ended ?? "This request was already approved.");
        if (window != null) Volatile.Write(ref target, new PcTarget(window));
    }

    internal void End(string reason, string? outcome = null)
    {
        Interlocked.CompareExchange(ref ended, new Ending(reason, outcome ?? (Active ? "ended" : "unavailable")), null);
        Interlocked.Exchange(ref target, null);
    }

    internal void FocusChanged(IntPtr next)
    {
        var old = Target;
        if (!Active || old == null || old.Window.Handle == next) return;
        if (AllWindows) Interlocked.CompareExchange(ref target, null, old);
        else End("The shared window lost focus.");
    }

    internal PcTarget Select(PcWindow window)
    {
        Check("snapshot");
        var selected = Target;
        if (selected?.Window == window) return selected;
        if (!AllWindows || window.AdminApp != null) throw new InvalidOperationException("The approved window changed.");
        var current = new PcTarget(window);
        Volatile.Write(ref target, current);
        Check("snapshot");
        return current;
    }

    internal void CheckTarget(PcTarget expected, bool inFront)
    {
        if (!Active) throw new InvalidOperationException(Ended ?? "PC sharing stopped.");
        if (inFront && Target == expected) return;
        if (!AllWindows) End("The shared window lost focus.");
        Interlocked.CompareExchange(ref target, null, expected);
        throw new InvalidOperationException(Ended ?? "Focus changed. Read the foreground window again.");
    }

    internal static string? MinimumMode(string tool) => tool switch
    {
        "snapshot" or "capture" or "windows" => "observe",
        "highlight" => "guide",
        "click" or "scroll" or "type" or "press" or "focus" => "steer",
        _ => null
    };

    internal static bool NeedsAllWindows(string tool) => tool is "windows" or "focus";

    bool Allows(string tool) => (AllWindows || !NeedsAllWindows(tool)) && (MinimumMode(tool) switch
    {
        "observe" => true,
        "guide" => mode is "guide" or "steer",
        "steer" => mode == "steer",
        _ => false
    });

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
        if (NeedsAllWindows(tool) && !AllWindows)
            throw new InvalidOperationException("This task covers one window. Switching or listing windows requires all_windows approval.");
        if (!Allows(tool)) throw new InvalidOperationException($"The approved {mode} mode does not allow pc_{tool}. Check pc_status for available tools.");
    }
}

sealed class Pc : IDisposable
{
    internal static readonly Dictionary<string, (string help, string fields)> Tools = new()
    {
        ["request"] = ("Request PC access only when explicitly asked. The user has 45 seconds to approve unless window access is remembered. " +
            "Call pc_release when finished.", "mode label scope? after?"),
        ["windows"] = ("List eligible windows by title and ID during approved all-window access. Identify the foreground window.", ""),
        ["focus"] = ("Switch to a window from pc_windows during approved all-window steering. Previous views expire.", "window after?"),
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
        if (tool is not ("request" or "focus" or "click" or "scroll" or "type" or "press") ||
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

    internal JsonObject Call(string tool, JsonObject args, Action<string>? report = null)
    {
        var prior = lastRequest;
        JsonObject result;
        try { result = Execute(tool, args, report: report); }
        catch (Exception ex) { result = new JsonObject { ["error"] = ex.Message }; }
        if (panel != null && !panel.Grant.Active) Dispose();
        // A rejected request that never reached Ask has no grant or notice
        // of its own. Leave any existing session intact for status/release.
        bool rejected = tool == "request" && ReferenceEquals(prior, lastRequest);
        var active = !rejected && panel?.Grant.Active == true;
        result["active"] = active;
        result["permission"] = rejected ? "notRequested" : active ? "granted" : lastRequest?.Outcome ?? "none";
        result["mode"] = active ? panel!.Grant.Mode : null;
        result["scope"] = active ? panel!.Grant.Scope : null;
        // An opaque identifier links observations without reading window titles.
        result["approvedWindow"] = active ? panel!.Grant.Target?.Id : null;
        if (!rejected && !active && lastRequest?.Ended is string ended)
            result["reason"] = ended;
        if (tool == "request")
        {
            result["approved"] ??= false;
            result["noticeShown"] = !rejected && lastRequest?.NoticeShown == true;
        }
        if (!rejected && tool is ("request" or "status") && lastRequest?.ApprovalLocation() is { } location)
            result["approvalScreenBounds"] = location;
        if (tool == "status")
        {
            var levels = new JsonObject();
            foreach (var name in Tools.Keys)
                if (PcGrant.MinimumMode(name) is string mode) levels["pc_" + name] = mode;
            result["minimumMode"] = levels;
            result["requiresAllWindows"] = new JsonArray(Tools.Keys.Where(PcGrant.NeedsAllWindows)
                .Select(name => (JsonNode?)("pc_" + name)).ToArray());
        }
        return result;
    }

    JsonObject Execute(string tool, JsonObject args, PcWindow? expected = null, Action<string>? report = null)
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
        if (tool == "status") return new JsonObject {
            ["windowTools"] = panel?.Grant.WindowTools() ?? new JsonArray(), ["reason"] = reason };
        if (tool == "request")
        {
            if (panel != null) throw new InvalidOperationException("Finish the current task first.");
            var grant = PcGrant.Request(Read("mode"), Read("label"),
                args.ContainsKey("scope") ? Read("scope") : PcGrant.DefaultScope);
            reason = null;
            lastRequest = grant;
            try { PcWindow.Prepare(); panel = PcPanel.Ask(grant, report); }
            catch (Exception ex) { grant.End(ex.Message); reason = grant.Ended; throw; }
            return WithView(new JsonObject { ["approved"] = true, ["mode"] = grant.Mode,
                ["windowTools"] = grant.WindowTools() }, after, Observe);
        }

        var ui = panel ?? throw new InvalidOperationException(reason ?? "No PC permission. Stop.");
        var grantForTask = ui.Grant;
        // A timed-out provider can call this late. End only its own grant.
        // The MCP thread owns panel disposal.
        void CheckAccess()
        {
            grantForTask.Check(tool);
            try { PcWindow.CheckDesktop(); ui.CheckNotice(); }
            catch (Exception e)
            {
                grantForTask.End(e.Message);
                throw;
            }
        }
        PcWindow.SetDpi(new IntPtr(-4));
        CheckAccess();
        if (tool == "windows") return ui.Windows.Read(CheckAccess);
        if (tool == "focus")
        {
            string requested = Read("window");
            var destination = ui.Windows.Resolve(requested, PcWindow.Candidate);
            if (!Shown(destination.Handle)) throw new InvalidOperationException("Window no longer visible. Read pc_windows again.");
            PcWindow.CheckModifiers();
            CheckAccess();
            grantForTask.FocusChanged(IntPtr.Zero);
            Activate(destination.Handle);
            WaitForActivation(destination.Handle);
            CheckAccess();
            if (!destination.InFront || PcWindow.Candidate(destination.Handle) != destination)
                throw new InvalidOperationException("Windows did not switch to that app. Read pc_windows again.");
            var focused = grantForTask.Select(destination);
            grantForTask.CheckTarget(focused, destination.InFront);
            return WithView(new JsonObject { ["window"] = requested, ["verified"] = true },
                after, name => Execute(name, new JsonObject(), destination));
        }

        bool reading = tool is "snapshot" or "capture";
        var selected = grantForTask.Target;
        if (reading && grantForTask.AllWindows)
        {
            var foreground = PcWindow.Current();
            if (expected != null && foreground != expected)
                throw new InvalidOperationException("Focus changed after switching windows.");
            selected = grantForTask.Select(foreground);
        }
        if (selected == null)
            throw new InvalidOperationException("Read pc_snapshot or pc_capture for the current window first.");
        var window = selected.Window;
        void Check()
        {
            CheckAccess();
            grantForTask.CheckTarget(selected, window.InFront);
        }
        Check();
        var view = selected.TakeView();
        if (reading)
        {
            var next = new PcView(window.Bounds());
            var reply = tool == "snapshot" ? next.Snapshot(window, Check) : next.Capture();
            next.Verify(next.Id, window.Bounds());
            selected.View = next;
            Check();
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
            ui.Highlight(area, selected);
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
            grantForTask.CheckTarget(selected, window.InFront);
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
