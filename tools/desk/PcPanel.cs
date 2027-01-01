using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;
using Timer = System.Windows.Forms.Timer;
using static TachyonDesk.WindowApi;

namespace TachyonDesk;

// A separate message loop keeps Stop responsive even when an application's
// accessibility provider is busy. Nothing runs before a foreground request.
sealed class PcPanel : Form
{
    internal const string PermissionMutex = @"Local\TachyonDesk-PC";
    readonly TaskCompletionSource<PcPanel> decision;
    readonly Timer approvalTimeout = new() { Interval = 45000 };
    readonly Timer fade = new() { Interval = 8000 };
    readonly ForegroundChanged onFocus;
    readonly PcCard card;
    readonly bool automatic;
    readonly PcWindow? shownAdmin;
    bool showingStop, painted, approvalPainted;
    IntPtr notice;
    IntPtr focusHook;
    bool input, hotkey, notifications, physicalDown, physicalClick;
    Point pressed = new(-1, -1);
    Rectangle hovered;
    Form? marker;
    float scale;
    internal PcGrant Grant { get; }
    internal PcWindowList Windows { get; } = new();

    internal static PcPanel Ask(PcGrant grant, Action<string>? report)
    {
        var answer = new TaskCompletionSource<PcPanel>(TaskCreationOptions.RunContinuationsAsynchronously);
        var thread = new Thread(() =>
        {
            try
            {
                using var owner = new Mutex(true, PermissionMutex, out bool created);
                if (!created) throw new InvalidOperationException("Another agent is using or requesting this PC.");
                try
                {
                    PcWindow.Prepare();
                    var admin = grant.AdminWindow ? PcWindow.Current(adminWindow: true) : null;
                    using var panel = new PcPanel(grant, answer, grant.Automatic(PcPermissions.Always), admin);
                    Application.Run(panel);
                }
                finally { owner.ReleaseMutex(); }
            }
            catch (Exception e) { grant.End(e.Message); answer.TrySetException(e); }
            finally
            {
                grant.End("PC sharing stopped.");
                answer.TrySetException(new InvalidOperationException(grant.Ended));
            }
        }) { IsBackground = true, Name = "PC permission" };
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        try { return WaitForDecision(grant, answer.Task, report); }
        catch (TimeoutException)
        {
            grant.End(grant.TimeoutReason(), "timedOut");
            throw new TimeoutException(grant.Ended);
        }
        catch { grant.End("PC permission was not granted."); throw; }
    }

    // Keep stdio on the request thread. A slow reader must never stall the
    // physical controls, the stop shortcut or the permission timer.
    internal static PcPanel WaitForDecision(PcGrant grant, Task<PcPanel> answer, Action<string>? report)
    {
        var deadline = answer.WaitAsync(TimeSpan.FromSeconds(50));
        if (report != null)
        {
            var placement = grant.Placement.Task;
            Task.WhenAny(placement, deadline).GetAwaiter().GetResult();
            if (placement.IsCompletedSuccessfully) report(placement.Result);
        }
        return deadline.GetAwaiter().GetResult();
    }

    PcPanel(PcGrant grant, TaskCompletionSource<PcPanel> answer, bool automatic, PcWindow? admin = null)
    {
        Grant = grant;
        shownAdmin = admin;
        this.automatic = automatic;
        showingStop = automatic;
        card = new PcCard(grant.Mode, grant.Label, grant.AllWindows, admin?.AdminApp);
        decision = answer;
        onFocus = (_, _, window, _, _, _, _) =>
        {
            if (!Grant.Active) return;
            Grant.FocusChanged(window);
            if (!Grant.Active) Close();
            else marker?.Hide();
        };
        Text = "Tachyon PC access";
        BackColor = Color.Black;
        FormBorderStyle = FormBorderStyle.None;
        AutoScaleMode = AutoScaleMode.None;
        ShowInTaskbar = false;
        StartPosition = FormStartPosition.Manual;
        TopMost = true;
        DoubleBuffered = true;
        approvalTimeout.Tick += (_, _) => End(Grant.TimeoutReason(), "timedOut");
        fade.Tick += (_, _) => { fade.Stop(); marker?.Hide(); };
        Location = Screen.PrimaryScreen!.WorkingArea.Location;
    }

    protected override bool ShowWithoutActivation => true;
    protected override CreateParams CreateParams
    {
        get { var p = base.CreateParams; p.ExStyle |= 0x08000080; return p; } // no activation, tool window
    }

    void Place()
    {
        var area = Screen.PrimaryScreen!.WorkingArea;
        scale = Math.Min(DeviceDpi / 96f, (area.Width - 32f) / PcCard.Width);
        var logical = card.Size;
        var size = new Size((int)Math.Ceiling(logical.Width * scale), (int)Math.Ceiling(logical.Height * scale));
        hovered = Rectangle.Empty;
        Cursor = Cursors.Default;
        Bounds = new Rectangle(area.Right - size.Width - 16, area.Bottom - size.Height - 16, size.Width, size.Height);
        using var outline = PcCard.Outline(size, scale);
        Region = new Region(outline);
        Invalidate();
    }

    protected override void OnLoad(EventArgs e)
    {
        base.OnLoad(e);
        Place();
        hotkey = RegisterHotKey(Handle, 1, 0x4003, (int)Keys.F8);
        notifications = WTSRegisterSessionNotification(Handle, 0);
        if (!hotkey || !notifications)
        {
            End("PC access unavailable. Check the Ctrl+Alt+F8 shortcut and Windows session.");
            return;
        }
        if (!automatic) approvalTimeout.Start();
    }

    protected override void OnShown(EventArgs e)
    {
        base.OnShown(e);
        if (IsDisposed) return;
        if (Grant.Ended != null) { Close(); return; }
        if (automatic) { StartSharing(); return; }
        try
        {
            Refresh();
            PcWindow.CheckDesktop();
            if (!approvalPainted || !ButtonVisible(Handle, card.Allow, out var allow))
                throw new InvalidOperationException("PC approval button could not be verified on screen.");
            Grant.RecordApproval(Bounds, allow, ForegroundBounds());
        }
        catch (Exception ex) { End(ex.Message); }
    }

    protected override void OnVisibleChanged(EventArgs e)
    {
        base.OnVisibleChanged(e);
        if (!Visible && Grant?.Active == true) End("PC notification hidden.");
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        e.Graphics.ScaleTransform(scale, scale);
        card.Paint(e.Graphics, showingStop, hovered, hovered.Contains(pressed));
        painted = showingStop;
        approvalPainted = !showingStop;
    }

    Point Logical(MouseEventArgs e) => new((int)(e.X / scale), (int)(e.Y / scale));

    void Hover(Rectangle next)
    {
        if (next == hovered) return;
        hovered = next;
        Cursor = hovered.IsEmpty ? Cursors.Default : Cursors.Hand;
        Invalidate();
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        Hover(card.ButtonAt(Logical(e), showingStop));
        base.OnMouseMove(e);
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        Hover(Rectangle.Empty);
        base.OnMouseLeave(e);
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        pressed = e.Button == MouseButtons.Left ? Logical(e) : new(-1, -1);
        Invalidate();
        base.OnMouseDown(e);
    }

    protected override void OnMouseUp(MouseEventArgs e)
    {
        base.OnMouseUp(e);
        var down = pressed;
        pressed = new(-1, -1);
        Invalidate();
        bool Clicked(Rectangle rect) => e.Button == MouseButtons.Left && rect.Contains(down) && rect.Contains(Logical(e));
        if (showingStop)
        {
            if (Clicked(card.Stop)) End("The user stopped PC sharing.", "takeover");
            return;
        }
        if (Clicked(card.Deny)) { End("The user declined PC access.", "denied"); return; }
        if (!Clicked(card.Allow)) return;
        if (!physicalClick) { End("Permission requires a physical click on this PC."); return; }
        StartSharing();
    }

    void StartSharing()
    {
        try
        {
            // Reinspect the administrator app named on the prompt. An all-window
            // grant starts unbound and can only select ordinary windows later.
            var window = Grant.AllWindows ? null : PcWindow.Current(Grant.AdminWindow);
            focusHook = SetWinEventHook(3, 3, IntPtr.Zero, onFocus, 0, 0, 0);
            if (focusHook == IntPtr.Zero) throw new InvalidOperationException("Cannot monitor the shared window.");
            if (Grant.Mode == "steer")
            {
                input = WatchInput(Handle);
                if (!input) throw new InvalidOperationException("Cannot monitor takeover.");
            }
            showingStop = true;
            hovered = Rectangle.Empty;
            notice = Handle;
            Refresh();
            PcWindow.CheckDesktop();
            if (window != null && !window.InFront)
                throw new InvalidOperationException("The approved window lost focus.");
            Grant.Allow(painted && NoticeVisible(), window, shownAdmin);
            approvalTimeout.Stop();
            decision.TrySetResult(this);
        }
        catch (Exception ex) { End(ex.Message); }
    }

    void End(string reason, string? outcome = null)
    {
        Grant.End(reason, outcome);
        Close();
    }

    // Measure against the real Stop button, including after MoveAside and
    // across DPI scales. A hidden, minimized or covered Stop must fail closed.
    bool NoticeVisible() => ButtonVisible(notice, card.Stop, out _);

    // Measure geometry without reading a window title.
    static Rectangle? ForegroundBounds()
    {
        var window = GetForegroundWindow();
        if (window == IntPtr.Zero || IsIconic(window) || !IsWindowVisible(window) ||
            !GetWindowRect(window, out var box) || box.Left >= box.Right || box.Top >= box.Bottom ||
            GetForegroundWindow() != window) return null;
        return Rectangle.FromLTRB(box.Left, box.Top, box.Right, box.Bottom);
    }

    bool ButtonVisible(IntPtr notice, Rectangle button, out Point center)
    {
        center = new Point((int)((button.Left + button.Width / 2) * scale),
            (int)((button.Top + button.Height / 2) * scale));
        return notice != IntPtr.Zero && IsWindowVisible(notice) && !IsIconic(notice) &&
            ClientToScreen(notice, ref center) && WindowFromPoint(center) == notice;
    }

    internal void CheckNotice()
    {
        if (!NoticeVisible())
            throw new InvalidOperationException("The PC notification is no longer visible. Sharing stopped.");
    }

    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr hwnd, ref Point point);

    internal void Stop()
    {
        Grant.End("PC permission released.");
        try { if (IsHandleCreated) Invoke((Action)Close); }
        catch (InvalidOperationException) { /* Already closing on takeover. */ }
    }

    internal void Highlight(Rectangle area, PcTarget target)
    {
        Invoke((Action)(() =>
        {
            Grant.Check("highlight");
            PcWindow.CheckDesktop();
            Grant.CheckTarget(target, target.Window.InFront);
            MoveAside(area);
            marker ??= new Marker();
            var bounds = Rectangle.Inflate(area, 4, 4);
            marker.Bounds = bounds;
            var old = marker.Region;
            var region = new Region(marker.ClientRectangle);
            region.Exclude(Rectangle.Inflate(marker.ClientRectangle, -4, -4));
            marker.Region = region;
            old?.Dispose();
            marker.Show();
            fade.Stop();
            fade.Start();
        }));
    }

    internal void MoveAside(Rectangle area)
    {
        if (InvokeRequired) { Invoke((Action)(() => MoveAside(area))); return; }
        if (!Bounds.IntersectsWith(area)) return;
        var screen = Screen.PrimaryScreen!.WorkingArea;
        Left = Left > screen.Left + 16 ? screen.Left + 16 : screen.Right - Width - 16;
    }

    sealed class Marker : Form
    {
        internal Marker()
        {
            BackColor = PcCard.Accent;
            Opacity = 0.97;
            FormBorderStyle = FormBorderStyle.None;
            ShowInTaskbar = false;
            StartPosition = FormStartPosition.Manual;
            TopMost = true;
        }
        protected override bool ShowWithoutActivation => true;
        protected override CreateParams CreateParams
        {
            get { var p = base.CreateParams; p.ExStyle |= 0x080800a0; return p; } // layered, click-through
        }
    }

    internal static string? StopReason(int message, bool physical) => message switch
    {
        0x312 => "The user stopped PC sharing with the keyboard shortcut.",
        0x2b1 => "The Windows session changed.",
        0x7e => "The display configuration changed.",
        0xff when physical => "Physical input stopped PC sharing.",
        _ => null
    };

    protected override void WndProc(ref Message m)
    {
        if (m.Msg == 0x21) { m.Result = 3; return; } // MA_NOACTIVATE
        if (m.Msg == 0x201) physicalDown = HardwareClick();
        if (m.Msg == 0x202)
        {
            physicalClick = physicalDown && HardwareClick();
            physicalDown = false;
        }
        var stop = StopReason(m.Msg, m.Msg == 0xff && input && PhysicalInput(m.LParam));
        base.WndProc(ref m);
        if (stop != null && !IsDisposed) End(stop, "takeover");
    }

    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        Grant.End("PC sharing stopped.");
        if (input) WatchInput(IntPtr.Zero);
        if (hotkey) UnregisterHotKey(Handle, 1);
        if (notifications) WTSUnRegisterSessionNotification(Handle);
        if (focusHook != IntPtr.Zero) UnhookWinEvent(focusHook);
        marker?.Dispose();
        card.Dispose();
        approvalTimeout.Dispose();
        fade.Dispose();
        base.OnFormClosing(e);
    }

    // Both halves of a manual Allow must come from a hardware-origin message, never
    // from ordinary injected mouse input or a posted window message.
    [StructLayout(LayoutKind.Sequential)]
    struct Source { public uint Device, Origin; }
    [DllImport("user32.dll")] static extern bool GetCurrentInputMessageSource(out Source source);
    internal static bool HardwareClick() => GetCurrentInputMessageSource(out var source) && source.Origin == 1;

    // Only check the presence of hardware input. No keystrokes are read, stored
    // or suppressed. Synthetic SendInput events have no physical device.
    [StructLayout(LayoutKind.Sequential)]
    struct Device { public ushort Page, Usage; public uint Flags; public IntPtr Target; }
    [StructLayout(LayoutKind.Sequential)]
    struct Header { public uint Type, Size; public IntPtr Device, Param; }

    static bool WatchInput(IntPtr target)
    {
        Device DeviceFor(ushort usage) => new() { Page = 1, Usage = usage, Target = target,
            Flags = target == IntPtr.Zero ? 1u : 0x100u };
        return RegisterRawInputDevices([DeviceFor(2), DeviceFor(6)], 2, (uint)Marshal.SizeOf<Device>());
    }

    static bool PhysicalInput(IntPtr data)
    {
        uint size = (uint)Marshal.SizeOf<Header>();
        return GetRawInputData(data, 0x10000005, out var header, ref size, size) == uint.MaxValue ||
            header.Device != IntPtr.Zero;
    }

    delegate void ForegroundChanged(IntPtr hook, uint type, IntPtr hwnd, int obj, int child, uint thread, uint time);
    [DllImport("user32.dll")] static extern IntPtr SetWinEventHook(uint min, uint max, IntPtr module,
        ForegroundChanged callback, uint process, uint thread, uint flags);
    [DllImport("user32.dll")] static extern bool UnhookWinEvent(IntPtr hook);
    [DllImport("user32.dll")] static extern bool RegisterRawInputDevices(Device[] devices, uint count, uint size);
    [DllImport("user32.dll")] static extern uint GetRawInputData(IntPtr data, uint command, out Header header, ref uint size, uint headerSize);
    [DllImport("user32.dll")] static extern bool RegisterHotKey(IntPtr hwnd, int id, uint modifiers, int key);
    [DllImport("user32.dll")] static extern bool UnregisterHotKey(IntPtr hwnd, int id);
    [DllImport("wtsapi32.dll")] static extern bool WTSRegisterSessionNotification(IntPtr hwnd, int flags);
    [DllImport("wtsapi32.dll")] static extern bool WTSUnRegisterSessionNotification(IntPtr hwnd);

    // On the disposable Windows runner exercise the real message loop, stop
    // shortcut and raw-input registration. Never grant, capture or send input.
    internal static void CheckDismissal()
    {
        var result = new TaskCompletionSource<bool>();
        var thread = new Thread(() =>
        {
            try
            {
                foreach (var (scope, remembered) in new[] { ("window", false), ("window", true),
                    ("all_windows", true), ("admin_window", true) })
                {
                    var grant = PcGrant.Request("guide", "Check dismissal", scope);
                    var answer = new TaskCompletionSource<PcPanel>();
                    bool auto = grant.Automatic(_ => remembered);
                    var app = grant.AdminWindow ? new PcWindow((IntPtr)1, 2, 3, "Example.exe") : null;
                    using var panel = new PcPanel(grant, answer, auto, app);
                    bool ready = false;
                    panel.Shown += (_, _) =>
                    {
                        panel.Refresh();
                        panel.input = WatchInput(panel.Handle);
                        ready = panel.input && panel.hotkey && panel.notifications && panel.painted == auto &&
                            panel.approvalTimeout.Enabled == !auto;
                        panel.Close();
                    };
                    Application.Run(panel);
                    if (!ready || grant.Active || grant.Ended == null || answer.Task.IsCompleted)
                        throw new InvalidOperationException("Dismissal must prevent both manual and automatic grants.");
                }
                CheckActivation();
                result.SetResult(true);
            }
            catch (Exception e) { result.SetException(e); }
        }) { IsBackground = true };
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        if (!result.Task.WaitAsync(TimeSpan.FromSeconds(10)).GetAwaiter().GetResult())
            throw new InvalidOperationException("The Windows permission panel did not dismiss safely.");
    }

    // Both windows belong to the check process on the hosted runner. They
    // exercise native activation but must never be selectable as PC targets.
    static void CheckActivation()
    {
        using var first = new Form { Text = "First window" };
        using var second = new Form { Text = "Second window" };
        first.Show();
        second.Show();
        first.WindowState = FormWindowState.Minimized;
        Application.DoEvents();
        var shown = ShownWindows();
        foreach (var form in new[] { first, second })
        {
            var handle = form.Handle;
            if (!shown.Contains(handle) || WindowTitle(handle) != form.Text || PcWindow.Candidate(handle) != null)
                throw new InvalidOperationException("Window enumeration or self-exclusion failed.");
            WindowApi.Activate(handle);
            Application.DoEvents();
            WaitForActivation(handle);
            if (GetForegroundWindow() != handle || IsIconic(handle))
                throw new InvalidOperationException("Windows did not activate the selected check window.");
        }
    }
}
