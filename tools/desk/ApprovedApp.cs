using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;
using Microsoft.Win32.SafeHandles;
using static TachyonDesk.WindowApi;

namespace TachyonDesk;

// This one-shot process starts via Windows runas inside the claimed session.
// It does not host MCP or expose a general desktop, file or launch service.
static class ApprovedApp
{
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern uint GetFinalPathNameByHandle(SafeFileHandle file, StringBuilder path, uint size, uint flags);

    static string FileName(FileStream file)
    {
        var path = new StringBuilder(260);
        uint size = GetFinalPathNameByHandle(file.SafeFileHandle, path, (uint)path.Capacity, 0);
        if (size >= path.Capacity)
        {
            path.EnsureCapacity(checked((int)size + 1));
            size = GetFinalPathNameByHandle(file.SafeFileHandle, path, (uint)path.Capacity, 0);
        }
        if (size == 0 || size >= path.Capacity || !path.ToString().StartsWith(@"\\?\", StringComparison.Ordinal))
            throw new InvalidDataException("Cannot verify the administrator app path.");
        return AdminApp.ValidatePath(path.ToString()[4..]);
    }

    internal static int Run(Pair pair, int worker, Guid ticket)
    {
        PcWindow.SetDpi(new IntPtr(-4));
        Desktop.CheckApprovedSession(pair);
        using var parent = Process.GetProcessById(worker);
        if (parent.SessionId != Process.GetCurrentProcess().SessionId ||
            !string.Equals(parent.MainModule?.FileName, Environment.ProcessPath, StringComparison.OrdinalIgnoreCase))
            throw new UnauthorizedAccessException("Unexpected Desk worker.");
        using var pipe = new NamedPipeClientStream(".", AdminApp.Pipe(pair, ticket), PipeDirection.InOut,
            PipeOptions.Asynchronous, TokenImpersonationLevel.Identification);
        pipe.Connect(2000);
        if (parent.HasExited || Desktop.ServerProcess(pipe) != worker)
            throw new UnauthorizedAccessException("The Desk worker changed.");
        using var reader = new StreamReader(pipe, Encoding.UTF8, false, 4096, true);
        using var writer = new StreamWriter(pipe, new UTF8Encoding(false), 4096, true) { AutoFlush = true };
        var requested = AdminApp.ValidatePath(reader.ReadLine() ?? throw new EndOfStreamException());
        Process launched;
        using (var file = File.OpenRead(requested))
        {
            // Keep the approved executable open without write or delete sharing
            // until the loader has opened it. Resolve links before showing it.
            string app = FileName(file);
            var start = reader.ReadLineAsync();
            if (!LaunchPrompt.Ask(app, start) || start.IsCompleted)
            {
                writer.WriteLine("declined");
                return 0;
            }
            writer.WriteLine("allowed");
            if (start.GetAwaiter().GetResult() != "start" || parent.HasExited) return 0;
            Desktop.CheckApprovedSession(pair);
            PcWindow.CheckInputDesktop();
            if (!string.Equals(FileName(file), app, StringComparison.OrdinalIgnoreCase)) return 1;
            launched = Process.Start(new ProcessStartInfo(app)
            {
                UseShellExecute = false, WorkingDirectory = Path.GetDirectoryName(app)!
            }) ?? throw new InvalidOperationException("The approved app did not start.");
        }

        using var process = launched;
        if (process.HasExited || process.SessionId != parent.SessionId) return 1;
        writer.WriteLine(process.Id);
        var exit = process.WaitForExitAsync();
        while (!exit.IsCompleted && !parent.HasExited)
        {
            var next = reader.ReadLineAsync();
            if (Task.WhenAny(next, exit).GetAwaiter().GetResult() == exit || next.GetAwaiter().GetResult() is not string line)
                break;
            Desktop.CheckApprovedSession(pair);
            var action = JsonNode.Parse(line)!.AsObject();
            writer.WriteLine(Dispatch(action, process).ToJsonString());
        }
        return 0;
    }

    internal static void ValidateInput(string tool, JsonObject args)
    {
        if (tool is not ("click" or "scroll" or "drag" or "press" or "type") || args.ContainsKey("element"))
            throw new InvalidOperationException("Unsupported administrator app input.");
        Desktop.ValidateAction(args, tool);
        if (tool == "press") Pc.ValidateChord(args["key"]!.GetValue<string>());
    }

    internal static bool Matches(long requested, long foreground, int process, uint owner, bool exited) =>
        requested != 0 && requested == foreground && process > 0 && process == owner && !exited;

    static JsonObject Dispatch(JsonObject action, Process process)
    {
        bool attempted = false;
        try
        {
            var tool = action["tool"]!.GetValue<string>();
            var args = action["args"]!.AsObject();
            ValidateInput(tool, args);
            var handle = new IntPtr(action["window"]!.GetValue<long>());
            int Number(string name) => args[name]!.GetValue<int>();
            PcWindow Check()
            {
                PcWindow.CheckInputDesktop();
                uint thread = GetWindowThreadProcessId(handle, out uint pid);
                if (thread == 0 || !Matches(handle.ToInt64(), GetForegroundWindow().ToInt64(),
                    process.Id, pid, process.HasExited) || IsIconic(handle))
                    throw new InvalidOperationException("The approved app is not in front.");
                return new PcWindow(handle, pid, thread);
            }
            void PointInApp(int x, int y) => Check().CheckPoint(new Point(x, y));
            var window = Check();
            PcWindow.CheckModifiers();
            if (tool is "click" or "scroll" or "drag")
            {
                int x = Number("x"), y = Number("y");
                PointInApp(x, y);
                if (tool == "drag") PointInApp(Number("endX"), Number("endY"));
                attempted = true;
                switch (tool)
                {
                    case "click":
                        Input.Pointer(PcWindow.ScreenBounds(), new Point(x, y), args["button"]?.GetValue<string>() ?? "left", null);
                        break;
                    case "scroll": Input.Scroll(x, y, Number("delta")); break;
                    case "drag": Input.Drag(x, y, Number("endX"), Number("endY"), PointInApp); break;
                }
            }
            else
            {
                window.CheckFocus();
                Check();
                attempted = true;
                if (tool == "press") Input.Chord(args["key"]!.GetValue<string>(), args["ms"]?.GetValue<int>() ?? 0);
                else Input.Text(args["text"]!.GetValue<string>());
            }
            return new JsonObject { ["sent"] = tool, ["verified"] = false, ["windowChanged"] = GetForegroundWindow() != handle };
        }
        catch (Exception e)
        {
            return new JsonObject { ["inputError"] = attempted ? "The app did not confirm delivery." :
                e is ArgumentException or InvalidOperationException ? e.Message : "Unable to verify the approved app.",
                ["attempted"] = attempted, ["delivery"] = attempted ? "unknown" : "notAttempted", ["retryInput"] = false };
        }
    }
}

// This is drawn by the elevated process in the remote session, after UAC.
// The user approves the actual path here, never a caller-provided label.
sealed class LaunchPrompt : Form
{
    readonly PcCard card;
    bool physical, allowed;
    Rectangle hovered;
    Point pressed = new(-1, -1);

    internal static bool Ask(string path, Task disconnected)
    {
        var result = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var thread = new Thread(() =>
        {
            try
            {
                PcWindow.SetDpi(new IntPtr(-4));
                using var form = new LaunchPrompt(path);
                form.Shown += async (_, _) =>
                {
                    try { await disconnected; } catch (IOException) { }
                    if (!form.IsDisposed) form.Close();
                };
                Application.Run(form);
                result.SetResult(form.allowed);
            }
            catch (Exception e) { result.TrySetException(e); }
        }) { IsBackground = true, Name = "Desk app approval" };
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        return result.Task.GetAwaiter().GetResult();
    }

    LaunchPrompt(string path)
    {
        card = new PcCard("launch", path, adminApp: Path.GetFileName(path));
        Text = "Tachyon Desk app approval";
        FormBorderStyle = FormBorderStyle.None;
        AutoScaleMode = AutoScaleMode.None;
        StartPosition = FormStartPosition.CenterScreen;
        ShowInTaskbar = false;
        TopMost = true;
        DoubleBuffered = true;
        BackColor = Color.Black;
        ClientSize = card.Size;
        using var outline = PcCard.Outline(card.Size, 1);
        Region = new Region(outline);
    }

    protected override void OnPaint(PaintEventArgs e) =>
        card.Paint(e.Graphics, false, hovered, hovered.Contains(pressed));

    protected override void OnMouseMove(MouseEventArgs e)
    {
        var next = card.ButtonAt(e.Location, false);
        if (hovered == next) return;
        hovered = next;
        Invalidate();
    }

    protected override void WndProc(ref Message m)
    {
        if (m.Msg == 0x201) physical = PcPanel.HardwareClick();
        if (m.Msg == 0x202) physical &= PcPanel.HardwareClick();
        base.WndProc(ref m);
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        pressed = e.Button == MouseButtons.Left && physical ? e.Location : new(-1, -1);
        Invalidate();
    }

    protected override void OnMouseUp(MouseEventArgs e)
    {
        var down = pressed;
        pressed = new(-1, -1);
        Invalidate();
        if (e.Button != MouseButtons.Left) return;
        if (card.Deny.Contains(e.Location)) { Close(); return; }
        if (physical && card.Allow.Contains(down) && card.Allow.Contains(e.Location) &&
            Screen.FromHandle(Handle).Bounds.Contains(Bounds) && WindowFromPoint(PointToScreen(e.Location)) == Handle)
        {
            PcWindow.CheckInputDesktop();
            allowed = true;
            Close();
        }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) card.Dispose();
        base.Dispose(disposing);
    }
}
