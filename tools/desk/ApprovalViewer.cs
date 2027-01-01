using System;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace TachyonDesk;

// Only the local transport host sees the remote Windows prompt. The paired
// worker can request this viewer and dismiss it. It cannot supply any input,
// read its frames or use the agent endpoint to answer a prompt.
sealed class ApprovalViewer : Form
{
    internal const byte Ready = 1, Finish = 2, ViewerClosed = 3, Cancelled = 4;
    readonly Process transport;
    readonly SemaphoreSlim channel;
    readonly Stream control;
    readonly CancellationToken cancel;
    Bitmap? image;
    Point? queued;
    bool pressed, cancelled, finished;
    internal bool Completed { get; private set; }
    Exception? fault;

    internal static async Task Serve(Pair pair, int worker, Process child, SemaphoreSlim channel,
        CancellationToken cancel)
    {
        while (!cancel.IsCancellationRequested)
        {
            using var pipe = NamedPipeServerStreamAcl.Create(pair.Name + "-approval", PipeDirection.InOut, 1,
                PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 4096, 4096, pair.Permissions());
            await pipe.WaitForConnectionAsync(cancel);
            if (!Desktop.IsWorker(pipe, pair, worker)) continue;
            try
            {
                var done = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
                var thread = new Thread(() =>
                {
                    try
                    {
                        // Do not share the physical display while it shows a Windows prompt.
                        using var owner = new Mutex(true, PcPanel.PermissionMutex, out bool created);
                        if (!created) { done.TrySetResult(false); return; }
                        try
                        {
                            PcWindow.Prepare();
                            using var form = new ApprovalViewer(pair.slot, child, channel, pipe, cancel);
                            Application.Run(form);
                            if (form.fault != null) done.TrySetException(form.fault);
                            else done.TrySetResult(form.Completed);
                        }
                        finally { owner.ReleaseMutex(); }
                    }
                    catch (Exception e) { done.TrySetException(e); }
                }) { IsBackground = true, Name = "Desk permission viewer" };
                thread.SetApartmentState(ApartmentState.STA);
                thread.Start();
                bool closed = await done.Task;
                await pipe.WriteAsync(new byte[] { closed ? ViewerClosed : Cancelled }, cancel);
            }
            catch (Exception e) when (!child.HasExited && !cancel.IsCancellationRequested &&
                e is IOException or InvalidOperationException or System.ComponentModel.Win32Exception)
            {
                Console.Error.WriteLine("The Desk approval viewer closed before approval.");
            }
        }
    }

    ApprovalViewer(int slot, Process child, SemaphoreSlim channel, Stream control, CancellationToken cancel)
    {
        this.channel = channel;
        transport = child;
        this.control = control;
        this.cancel = cancel;
        Text = $"Tachyon Desk {slot} - Administrator approval";
        BackColor = Color.Black;
        DoubleBuffered = true;
        AutoScaleMode = AutoScaleMode.None;
        StartPosition = FormStartPosition.CenterScreen;
        MaximizeBox = false;
        FormBorderStyle = FormBorderStyle.FixedSingle;
        var screen = Screen.PrimaryScreen!.WorkingArea;
        double scale = Math.Min(1, Math.Min((screen.Width - 48.0) / Input.Width, (screen.Height - 96.0) / Input.Height));
        ClientSize = new Size((int)(Input.Width * scale), (int)(Input.Height * scale));
    }

    async Task<string> Exchange(string command)
    {
        // The private child stream is shared with audio. Always drain the
        // reply before the next request, even when the viewer is closing.
        await channel.WaitAsync(cancel);
        try
        {
            await transport.StandardInput.WriteLineAsync(command);
            return await transport.StandardOutput.ReadLineAsync(cancel) ?? throw new EndOfStreamException();
        }
        finally { channel.Release(); }
    }

    protected override async void OnShown(EventArgs e)
    {
        base.OnShown(e);
        try
        {
            if (await Exchange("approval begin") != "ok") throw new IOException("Desk transport unavailable.");
            await control.WriteAsync(new byte[] { Ready }, cancel);
            var end = new byte[1];
            var stop = control.ReadAsync(end.AsMemory(), cancel).AsTask();
            while (!cancelled && !stop.IsCompleted)
            {
                if (queued is Point point)
                {
                    queued = null;
                    PcWindow.CheckDesktop();
                    string result = await Exchange(FormattableString.Invariant($"approval click {point.X} {point.Y}"));
                    if (result is not ("ok" or "changed")) throw new IOException("Viewer input unavailable.");
                }
                var frame = await Exchange("approval frame");
                if (frame != "same")
                {
                    pressed = false;
                    queued = null;
                    var next = Decode(frame);
                    image?.Dispose();
                    image = next;
                    Refresh();
                }
                await Task.WhenAny(stop, Task.Delay(100, cancel));
            }
            Completed = !cancelled && await stop == 1 && end[0] == Finish;
        }
        catch (Exception error) { fault = error; }
        finally
        {
            Hide();
            try { if (!cancel.IsCancellationRequested) await Exchange("approval end"); }
            catch (Exception error) { fault ??= error; }
            finished = true;
            Close();
        }
    }

    static Bitmap Decode(string payload)
    {
        if (payload == "unavailable") throw new IOException("Background display unavailable.");
        var pixels = Convert.FromBase64String(payload);
        if (pixels.Length != Input.Width * Input.Height * 4) throw new InvalidDataException("Invalid display size.");
        for (int i = 0; i < pixels.Length; i += 4)
            (pixels[i], pixels[i + 2]) = (pixels[i + 2], pixels[i]);
        var bitmap = new Bitmap(Input.Width, Input.Height, PixelFormat.Format32bppRgb);
        var data = bitmap.LockBits(new Rectangle(0, 0, Input.Width, Input.Height),
            ImageLockMode.WriteOnly, PixelFormat.Format32bppRgb);
        try { Marshal.Copy(pixels, 0, data.Scan0, pixels.Length); }
        finally { bitmap.UnlockBits(data); }
        return bitmap;
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        if (image != null) e.Graphics.DrawImage(image, ClientRectangle);
    }

    internal static Point? Translate(Point p, Size size) =>
        new Rectangle(Point.Empty, size).Contains(p)
            ? new Point(p.X * Input.Width / size.Width, p.Y * Input.Height / size.Height) : null;

    protected override void WndProc(ref Message m)
    {
        // Only a physical down/up on the same displayed frame is forwarded.
        if (m.Msg == 0x201) pressed = image != null && queued == null && PcPanel.HardwareClick();
        if (m.Msg == 0x202)
        {
            var point = new Point(unchecked((short)m.LParam.ToInt64()), unchecked((short)(m.LParam.ToInt64() >> 16)));
            if (pressed && PcPanel.HardwareClick() && !cancelled && !finished && ContainsFocus &&
                WindowApi.WindowFromPoint(PointToScreen(point)) == Handle)
                queued = Translate(point, ClientSize);
            pressed = false;
        }
        base.WndProc(ref m);
    }

    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        if (!finished && e.CloseReason == CloseReason.UserClosing)
        {
            cancelled = true;
            queued = null;
            e.Cancel = true;
        }
        base.OnFormClosing(e);
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) image?.Dispose();
        base.Dispose(disposing);
    }
}
