using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;
using Timer = System.Windows.Forms.Timer;

namespace TachyonDesk;

// A separate message loop keeps Stop responsive even when an application's
// accessibility provider is busy. Nothing runs before a foreground request.
sealed class PcPanel : Form
{
    readonly TaskCompletionSource<PcPanel> decision;
    readonly Timer expiry = new() { Interval = 45000 };
    readonly Timer fade = new() { Interval = 8000 };
    readonly ForegroundChanged onFocus;
    IntPtr focusHook;
    bool input, hotkey, notifications;
    Point pressed = new(-1, -1);
    Form? marker;
    float scale;
    internal PcGrant Grant { get; }
    internal PcWindow Target { get; private set; } = null!;

    internal static PcPanel Ask(PcGrant grant)
    {
        var answer = new TaskCompletionSource<PcPanel>(TaskCreationOptions.RunContinuationsAsynchronously);
        var thread = new Thread(() =>
        {
            try
            {
                using var owner = new Mutex(true, @"Local\TachyonDesk-PC", out bool created);
                if (!created) throw new InvalidOperationException("Another agent is using or requesting this PC.");
                try
                {
                    PcWindow.Prepare();
                    using var panel = new PcPanel(grant, answer);
                    Application.Run(panel);
                }
                finally { owner.ReleaseMutex(); }
            }
            catch (Exception e) { answer.TrySetException(e); }
            finally
            {
                grant.End("PC sharing stopped.");
                answer.TrySetException(new InvalidOperationException(grant.Ended));
            }
        }) { IsBackground = true, Name = "PC permission" };
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        try { return answer.Task.WaitAsync(TimeSpan.FromSeconds(50)).GetAwaiter().GetResult(); }
        catch { grant.End("PC permission was not granted."); throw; }
    }

    PcPanel(PcGrant grant, TaskCompletionSource<PcPanel> answer)
    {
        Grant = grant;
        decision = answer;
        onFocus = (_, _, window, _, _, _, _) =>
        {
            if (Grant.Active && window != Target.Handle) End("The shared window lost focus.");
        };
        Text = "Tachyon PC access";
        FormBorderStyle = FormBorderStyle.None;
        AutoScaleMode = AutoScaleMode.None;
        ShowInTaskbar = false;
        StartPosition = FormStartPosition.Manual;
        TopMost = true;
        DoubleBuffered = true;
        expiry.Tick += (_, _) => End("PC permission expired.");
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
        var size = new Size((int)Math.Ceiling(PcCard.Width * scale),
            (int)Math.Ceiling((Grant.Active ? PcCard.Bar : PcCard.Height) * scale));
        Bounds = new Rectangle(area.Right - size.Width - 16, area.Bottom - size.Height - 16, size.Width, size.Height);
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
        expiry.Start();
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        e.Graphics.ScaleTransform(scale, scale);
        PcCard.Paint(e.Graphics, Grant.Mode, Grant.Label, Grant.Active);
    }

    Point Logical(MouseEventArgs e) => new((int)(e.X / scale), (int)(e.Y / scale));

    protected override void OnMouseDown(MouseEventArgs e)
    {
        pressed = e.Button == MouseButtons.Left ? Logical(e) : new(-1, -1);
        base.OnMouseDown(e);
    }

    protected override void OnMouseUp(MouseEventArgs e)
    {
        base.OnMouseUp(e);
        var down = pressed;
        pressed = new(-1, -1);
        bool Clicked(Rectangle rect) => e.Button == MouseButtons.Left && rect.Contains(down) && rect.Contains(Logical(e));
        if (Grant.Active)
        {
            if (Clicked(PcCard.Stop)) End("The user stopped PC sharing.");
            return;
        }
        if (Clicked(PcCard.Deny)) { End("The user declined PC access."); return; }
        if (!Clicked(PcCard.Allow)) return;
        try
        {
            Target = PcWindow.Current();
            focusHook = SetWinEventHook(3, 3, IntPtr.Zero, onFocus, 0, 0, 0);
            if (focusHook == IntPtr.Zero) throw new InvalidOperationException("Cannot monitor the shared window.");
            if (Grant.Mode == "steer")
            {
                input = WatchInput(Handle);
                if (!input) throw new InvalidOperationException("Cannot monitor takeover.");
            }
            Target.Check();
            Grant.Allow();
            expiry.Interval = PcGrant.Minutes * 60000;
            Place();
            Update();
            decision.TrySetResult(this);
        }
        catch (Exception ex) { End(ex.Message); }
    }

    void End(string reason)
    {
        Grant.End(reason);
        Close();
    }

    internal void Stop()
    {
        Grant.End("PC permission released.");
        try { if (IsHandleCreated) Invoke((Action)Close); }
        catch (InvalidOperationException) { /* Already closing on takeover. */ }
    }

    internal void Highlight(Rectangle area)
    {
        Invoke((Action)(() =>
        {
            Grant.Check("highlight");
            Target.Check();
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

    sealed class Marker : Form
    {
        internal Marker()
        {
            BackColor = PcCard.Accent;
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

    protected override void WndProc(ref Message m)
    {
        if (m.Msg == 0x21) { m.Result = 3; return; } // MA_NOACTIVATE
        bool stop = m.Msg is 0x312 or 0x2b1 or 0x7e || (m.Msg == 0xff && input && PhysicalInput(m.LParam));
        base.WndProc(ref m);
        if (stop && !IsDisposed) End("The user reclaimed the PC or the desktop changed.");
    }

    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        Grant.End("PC sharing stopped.");
        if (input) WatchInput(IntPtr.Zero);
        if (hotkey) UnregisterHotKey(Handle, 1);
        if (notifications) WTSUnRegisterSessionNotification(Handle);
        if (focusHook != IntPtr.Zero) UnhookWinEvent(focusHook);
        marker?.Dispose();
        expiry.Dispose();
        fade.Dispose();
        base.OnFormClosing(e);
    }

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
}
