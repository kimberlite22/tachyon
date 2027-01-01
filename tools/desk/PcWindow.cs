using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using System.Text.Json.Nodes;
using System.Windows.Automation;
using Microsoft.Win32.SafeHandles;
using static TachyonDesk.WindowApi;

namespace TachyonDesk;

sealed record PcWindow(IntPtr Handle, uint ProcessId, uint ThreadId, string? AdminApp = null)
{
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr window, uint flags);
    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern bool GetUserObjectInformation(IntPtr handle, int index, StringBuilder value, int length, out int used);
    [DllImport("kernel32.dll")] static extern SafeProcessHandle OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool QueryFullProcessImageName(SafeProcessHandle process, uint flags, StringBuilder name, ref int length);
    [DllImport("advapi32.dll")] static extern bool OpenProcessToken(SafeProcessHandle process, uint access, out SafeAccessTokenHandle token);
    [DllImport("advapi32.dll")] static extern bool GetTokenInformation(SafeAccessTokenHandle token, int info, out int elevated, int size, out int used);

    internal static IntPtr SetDpi(IntPtr context)
    {
        var old = SetThreadDpiAwarenessContext(context);
        if (old == IntPtr.Zero)
            throw new InvalidOperationException("Physical screen coordinates unavailable.");
        return old;
    }

    internal static void Prepare()
    {
        SetDpi(new IntPtr(-4));
        CheckDesktop();
    }

    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] static extern IntPtr GetThreadDesktop(uint thread);

    internal static void VerifyDesktop(string input, string thread)
    {
        if (!input.Equals("Default", StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("Windows is locked or showing a protected desktop.");
        if (!thread.Equals(input, StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("PC notification unavailable. Desk is running on a different Windows desktop.");
    }

    internal static void CheckDesktop()
    {
        using var current = Process.GetCurrentProcess();
        if (current.SessionId != SessionList.ConsoleId() || current.SessionId == 0)
            throw new InvalidOperationException("The active local Windows session is required.");
        CheckInputDesktop();
    }

    internal static void CheckInputDesktop()
    {
        var desktop = OpenInputDesktop(0, false, 1); // DESKTOP_READOBJECTS
        try
        {
            static string Name(IntPtr handle)
            {
                var name = new StringBuilder(128);
                return handle != IntPtr.Zero && GetUserObjectInformation(handle, 2, name, 256, out _)
                    ? name.ToString() : "";
            }
            // The thread handle is borrowed. Opening the input desktop alone says
            // nothing about where a host launched this process or its forms.
            VerifyDesktop(Name(desktop), Name(GetThreadDesktop(GetCurrentThreadId())));
        }
        finally { if (desktop != IntPtr.Zero) CloseDesktop(desktop); }
    }

    static bool Elevated(SafeAccessTokenHandle token)
    {
        if (!GetTokenInformation(token, 20, out int elevated, sizeof(int), out int used) || used != sizeof(int))
            throw new InvalidOperationException("Cannot verify administrator access.");
        return elevated != 0;
    }

    internal static void VerifyAccess(bool adminWindow, bool elevated, bool deskElevated = false,
        SecurityIdentifier? user = null, SecurityIdentifier? owner = null)
    {
        if (!adminWindow && elevated)
            throw new InvalidOperationException("This scope excludes administrator apps. One administrator window requires admin_window.");
        if (!adminWindow) return;
        if (!elevated) throw new InvalidOperationException("Bring an administrator app to the front.");
        if (!deskElevated) throw new InvalidOperationException("Administrator windows require Desk to be running as administrator.");
        if (user == null || user != owner)
            throw new InvalidOperationException("The administrator app must belong to this Windows account.");
    }

    // Read the executable from the same process handle as the token. Neither
    // the agent's task label nor a window title establishes the app's identity.
    static string ImageName(SafeProcessHandle process)
    {
        var buffer = new StringBuilder(260);
        while (true)
        {
            int length = buffer.Capacity;
            if (QueryFullProcessImageName(process, 0, buffer, ref length))
            {
                string name = System.IO.Path.GetFileName(buffer.ToString());
                if (!string.IsNullOrWhiteSpace(name)) return name;
                throw new InvalidOperationException("Cannot identify the administrator app.");
            }
            int error = Marshal.GetLastWin32Error();
            if (error != 122) throw new Win32Exception(error, "Cannot identify the administrator app.");
            buffer.EnsureCapacity(checked(buffer.Capacity * 2));
        }
    }

    internal static string? InspectProcess(uint pid, bool adminWindow)
    {
        using var target = Process.GetProcessById((int)pid);
        using var process = OpenProcess(0x1000, false, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if (process.IsInvalid || target.SessionId != SessionList.ConsoleId() || !OpenProcessToken(process, 8, out var token))
            throw new InvalidOperationException("Cannot verify this app.");
        using (token)
        {
            bool elevated = Elevated(token);
            if (!adminWindow)
            {
                VerifyAccess(false, elevated);
                return null;
            }
            using var self = WindowsIdentity.GetCurrent(TokenAccessLevels.Query);
            using var owner = new WindowsIdentity(token.DangerousGetHandle());
            VerifyAccess(true, elevated, Elevated(self.AccessToken), self.User, owner.User);
            return ImageName(process);
        }
    }

    static PcWindow Inspect(IntPtr handle, bool adminWindow = false)
    {
        uint thread = GetWindowThreadProcessId(handle, out uint pid);
        if (handle == IntPtr.Zero || thread == 0 || pid == 0 || pid == Environment.ProcessId)
            throw new InvalidOperationException("Bring an app window to the front.");
        var window = new PcWindow(handle, pid, thread, InspectProcess(pid, adminWindow));
        if (!window.Matches(handle)) throw new InvalidOperationException("The app window changed.");
        return window;
    }

    internal static PcWindow Current(bool adminWindow = false)
    {
        var window = Inspect(GetForegroundWindow(), adminWindow);
        if (!window.InFront) throw new InvalidOperationException("The foreground window changed.");
        return window;
    }

    internal bool InFront => Matches(GetForegroundWindow()) && !IsIconic(Handle);

    internal bool Matches(IntPtr handle) => Handle == handle &&
        ThreadId == GetWindowThreadProcessId(Handle, out uint pid) && ProcessId == pid;

    internal static PcWindow? Candidate(IntPtr handle)
    {
        try { return Inspect(handle); }
        catch (Exception e) when (e is ArgumentException or InvalidOperationException or
            Win32Exception or UnauthorizedAccessException) { return null; }
    }

    internal static Rectangle ScreenBounds() => new(GetSystemMetrics(76), GetSystemMetrics(77),
        GetSystemMetrics(78), GetSystemMetrics(79));

    internal Rectangle Bounds()
    {
        if (!GetWindowRect(Handle, out var rect)) throw new InvalidOperationException("Window unavailable.");
        var bounds = Rectangle.Intersect(ScreenBounds(), Rectangle.FromLTRB(rect.Left, rect.Top, rect.Right, rect.Bottom));
        if (bounds.Width <= 0 || bounds.Height <= 0) throw new InvalidOperationException("Window not visible.");
        return bounds;
    }

    internal static void CheckModifiers()
    {
        if (GetAsyncKeyState(16) < 0 || GetAsyncKeyState(17) < 0 || GetAsyncKeyState(18) < 0 ||
            GetAsyncKeyState(91) < 0 || GetAsyncKeyState(92) < 0)
            throw new InvalidOperationException("A modifier key is down. Stop and hand back control.");
    }

    internal void CheckPoint(Point point)
    {
        if (GetAncestor(WindowFromPoint(point), 2) != Handle)
            throw new InvalidOperationException("Another window covers this point. Read the window again.");
    }

    internal void CheckFocus()
    {
        var focused = AutomationElement.FocusedElement;
        if (focused == null || focused.Current.IsPassword ||
            !Desktop.Inside(focused, Handle))
            throw new InvalidOperationException("Cannot confirm a non-password control in this window.");
    }
}

sealed class PcView(Rectangle bounds)
{
    internal string Id { get; } = Guid.NewGuid().ToString("N")[..12];
    readonly Dictionary<string, (AutomationElement control, Rectangle area)> areas = new();
    readonly long taken = Environment.TickCount64;

    const int LifetimeMs = 30000;

    internal void Verify(string id, Rectangle current)
    {
        if (id != Id || current != bounds || Environment.TickCount64 - taken > LifetimeMs)
            throw new InvalidOperationException("Stale view. Each view is valid for one action, up to 30 seconds, with unchanged window bounds.");
    }

    internal Rectangle Area(JsonObject args, bool highlight)
    {
        if (args["element"] is { } element)
        {
            if (areas.TryGetValue(element.GetValue<string>(), out var entry))
            {
                var info = entry.control.Current;
                if (!info.IsPassword && !info.IsOffscreen && (highlight || info.IsEnabled) &&
                    Visible(info.BoundingRectangle) == entry.area) return entry.area;
            }
            throw new ArgumentException("Control unavailable. Read the window again.");
        }
        int Number(string key) => args[key]?.GetValue<int>() ?? throw new ArgumentException("Missing " + key);
        int x = Number("x"), y = Number("y");
        int width = highlight ? Number("width") : 1, height = highlight ? Number("height") : 1;
        if (x < 0 || y < 0 || width < 1 || height < 1 || x > bounds.Width - width || y > bounds.Height - height)
            throw new ArgumentException("Outside the shared window.");
        return new Rectangle(bounds.Left + x, bounds.Top + y, width, height);
    }

    internal JsonObject Result() => new()
    {
        ["view"] = Id, ["width"] = bounds.Width, ["height"] = bounds.Height,
        ["singleUse"] = true, ["lifetimeMs"] = LifetimeMs,
        ["remainingMs"] = Math.Max(0, LifetimeMs - (Environment.TickCount64 - taken))
    };

    Rectangle Visible(System.Windows.Rect r) => r.IsEmpty ? Rectangle.Empty :
        Rectangle.Intersect(bounds, Rectangle.FromLTRB((int)r.Left, (int)r.Top, (int)r.Right, (int)r.Bottom));

    internal JsonObject Snapshot(PcWindow window, Action check)
    {
        var controls = new JsonArray();
        var scan = new ControlScan();
        scan.Read(window.Handle, check, control =>
        {
            var info = control.Current;
            if (info.IsPassword || info.IsOffscreen) return null;
            var area = Visible(info.BoundingRectangle);
            if (area.Width <= 0 || area.Height <= 0) return null;
            var row = new JsonObject
            {
                ["role"] = info.LocalizedControlType,
                ["focused"] = info.HasKeyboardFocus, ["enabled"] = info.IsEnabled,
                ["x"] = area.X - bounds.X, ["y"] = area.Y - bounds.Y, ["width"] = area.Width, ["height"] = area.Height
            };
            row["label"] = ControlScan.Clip(row, "label", info.Name);
            return () =>
            {
                var id = "e" + (controls.Count + 1);
                areas.Add(id, (control, area));
                row["element"] = id;
                controls.Add(row);
            };
        });
        var result = Result();
        result["coverage"] = System.Text.Json.JsonSerializer.SerializeToNode(scan.Coverage);
        result["controls"] = controls;
        return result;
    }

    internal JsonObject Capture()
    {
        if ((long)bounds.Width * bounds.Height > 16000000)
            throw new InvalidOperationException("Window too large. Use pc_snapshot or make the window smaller.");
        using var bitmap = new Bitmap(bounds.Width, bounds.Height, PixelFormat.Format32bppRgb);
        using (var graphics = Graphics.FromImage(bitmap))
            graphics.CopyFromScreen(bounds.Location, Point.Empty, bounds.Size);
        using var buffer = new MemoryStream();
        bitmap.Save(buffer, ImageFormat.Png);
        var result = Result();
        result["png"] = Convert.ToBase64String(buffer.GetBuffer(), 0, (int)buffer.Length);
        return result;
    }
}
