using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Text;
using System.IO;
using System.Runtime.InteropServices;

namespace TachyonDesk;

// Match the browser's default Theme and Button in ui/app.slint. Desk also runs
// without the browser, so load its private Inter only while a panel is open.
sealed class PcCard : IDisposable
{
    internal const int Width = 500;
    internal static readonly Color Accent = Color.White;
    internal Rectangle Stop => new(Width - 90, (Height - 30) / 2, 72, 30);
    internal Rectangle Allow => new(Width - 125, (Height - 30) / 2, 76, 30);
    internal Rectangle Deny => new(Width - 41, (Height - 32) / 2, 32, 32);
    const int TextLeft = 48, TextWidth = Width - 125 - TextLeft - 12;
    readonly int headingHeight;
    internal int Height { get; }

    readonly PrivateFontCollection fonts = new();
    readonly byte[] data;
    readonly FontFamily family;
    readonly Font title, body, primary;
    readonly string task, kind;
    readonly string heading;
    readonly string status;

    internal PcCard(string mode, string label, bool allWindows = false, string? adminApp = null)
    {
        using var font = typeof(PcCard).Assembly.GetManifestResourceStream("TachyonInter.ttf")
            ?? throw new InvalidDataException("Missing Tachyon Inter.");
        data = GC.AllocateUninitializedArray<byte>((int)font.Length, pinned: true);
        font.ReadExactly(data);
        fonts.AddMemoryFont(Marshal.UnsafeAddrOfPinnedArrayElement(data, 0), data.Length);
        family = fonts.Families[0];
        title = new Font(family, 14, FontStyle.Bold, GraphicsUnit.Pixel);
        body = new Font(family, 13, FontStyle.Regular, GraphicsUnit.Pixel);
        primary = new Font(family, 13, FontStyle.Bold, GraphicsUnit.Pixel);
        kind = mode;
        var scope = adminApp != null ? $"{adminApp} (admin)" : allWindows ? "all windows" : "this window";
        (heading, status) = mode switch
        {
            "launch" => ($"Run and control {adminApp} as admin?", ""),
            "observe" => ($"Agent wants to view {scope}", $"Agent can view {scope}"),
            "guide" => ($"Agent wants to guide you in {scope}", $"Agent can guide you in {scope}"),
            _ => ($"Agent wants to control {scope}", $"Agent can control {scope}")
        };
        // Keep space for the full title and task in both states. The text
        // column must not shift between Allow and Stop.
        using var sample = new Bitmap(1, 1);
        using var g = Graphics.FromImage(sample);
        g.TextRenderingHint = TextRenderingHint.AntiAlias;
        int Lines(string text, Font face) => (int)Math.Ceiling(g.MeasureString(text, face, TextWidth - 4).Height);
        task = mode == "launch" ? label : Balance(g, label);
        headingHeight = Math.Max(Lines(heading, title), Lines(status, title)) + 2;
        Height = 34 + headingHeight + Lines(task, body);
    }

    // Keep a trailing word like the app name from ending up alone. Only
    // introduce a break if both halves fit without another wrap.
    string Balance(Graphics g, string label)
    {
        float WidthOf(string text) => g.MeasureString(text, body).Width;
        const int room = TextWidth - 4;
        if (WidthOf(label) <= room) return label;
        int split = -1;
        float best = float.MaxValue;
        for (int i = 1; i < label.Length - 1; i++)
        {
            if (label[i] != ' ') continue;
            float left = WidthOf(label[..i]), right = WidthOf(label[(i + 1)..]);
            if (left > room || right > room || Math.Abs(left - right) >= best) continue;
            best = Math.Abs(left - right);
            split = i;
        }
        return split < 0 ? label : label[..split] + "\n" + label[(split + 1)..];
    }

    public void Dispose()
    {
        title.Dispose();
        body.Dispose();
        primary.Dispose();
        family.Dispose();
        fonts.Dispose();
        GC.KeepAlive(data);
    }

    internal Size Size => new(Width, Height);
    internal Rectangle ButtonAt(Point p, bool active)
    {
        if (active) return Stop.Contains(p) ? Stop : Rectangle.Empty;
        if (Allow.Contains(p)) return Allow;
        return Deny.Contains(p) ? Deny : Rectangle.Empty;
    }

    internal static GraphicsPath Outline(Size size, float scale)
    {
        var path = new GraphicsPath();
        int diameter = (int)Math.Round(28 * scale);
        path.AddRoundedRectangle(new Rectangle(Point.Empty, size), new Size(diameter, diameter));
        return path;
    }

    void DrawIcon(Graphics g, int height)
    {
        var state = g.Save();
        g.TranslateTransform(14, (height - 24) / 2f);
        using var stroke = new Pen(Accent, 1.65f)
        {
            StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round
        };
        if (kind == "observe")
        {
            g.DrawBezier(stroke, 2, 12, 7, 3, 17, 3, 22, 12);
            g.DrawBezier(stroke, 2, 12, 7, 21, 17, 21, 22, 12);
            g.DrawEllipse(stroke, 9, 9, 6, 6);
        }
        else if (kind == "guide")
        {
            g.DrawEllipse(stroke, 3, 3, 18, 18);
            g.DrawPolygon(stroke, new Point[] { new(16, 8), new(13, 13), new(8, 16), new(11, 11) });
        }
        else
        {
            g.DrawPolygon(stroke, new Point[] { new(4, 3), new(20, 10), new(13, 12), new(10, 19) });
            g.DrawLine(stroke, 13, 12, 20, 20);
        }
        g.Restore(state);
    }

    internal void Paint(Graphics g, bool active, Rectangle hovered, bool down)
    {
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.TextRenderingHint = TextRenderingHint.AntiAlias;
        var size = Size;
        using var border = new Pen(Color.FromArgb(43, 43, 43));
        using var card = Outline(new Size(size.Width - 1, size.Height - 1), 1);
        g.FillPath(Brushes.Black, card);
        g.DrawPath(border, card);

        DrawIcon(g, size.Height);
        void Button(string caption, Rectangle rect)
        {
            using var shape = new GraphicsPath();
            const int diameter = 2 * 6; // Match Theme.action-radius in the browser.
            shape.AddRoundedRectangle(rect, new Size(diameter, diameter));
            bool hover = hovered == rect;
            int shade = hover ? down ? 189 : 219 : 255;
            using var fill = new SolidBrush(Color.FromArgb(shade, shade, shade));
            g.FillPath(fill, shape);
            using var center = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center };
            g.DrawString(caption, primary, Brushes.Black, rect, center);
        }

        g.DrawString(active ? status : heading, title, Brushes.White, new Rectangle(TextLeft, 13, TextWidth, headingHeight + 2));
        g.DrawString(active && hovered == Stop ? "Ctrl+Alt+F8" : task, body, Brushes.White,
            new Rectangle(TextLeft, 18 + headingHeight, TextWidth, Height - headingHeight - 22));
        if (active)
        {
            Button("Stop", Stop);
            return;
        }

        Button("Allow", Allow);
        if (hovered == Deny)
        {
            using var hover = new SolidBrush(Color.FromArgb(down ? 35 : 22, Accent));
            g.FillEllipse(hover, Deny);
        }
        using var close = new Pen(Accent, 1.5f) { StartCap = LineCap.Round, EndCap = LineCap.Round };
        int x = Deny.Left + 16, y = Deny.Top + 16;
        g.DrawLine(close, x - 5, y - 5, x + 5, y + 5);
        g.DrawLine(close, x - 5, y + 5, x + 5, y - 5);
    }

    internal static void Preview(string folder)
    {
        Directory.CreateDirectory(folder);
        using (var launch = new PcCard("launch", @"C:\Program Files\Example\Example.exe", adminApp: "Example.exe"))
        using (var image = new Bitmap(Width + 32, launch.Height + 32))
        using (var g = Graphics.FromImage(image))
        using (var frame = new Pen(Color.FromArgb(100, 203, 255), 2))
        {
            g.Clear(Color.FromArgb(20, 20, 20));
            g.DrawRectangle(frame, 10, 10, Width + 12, launch.Height + 12);
            g.TranslateTransform(16, 16);
            launch.Paint(g, false, Rectangle.Empty, false);
            image.Save(Path.Combine(folder, "pc-background-launch.png"), System.Drawing.Imaging.ImageFormat.Png);
        }
        foreach (var (allWindows, adminApp) in new (bool, string?)[] { (false, null), (true, null), (false, "Example.exe") })
        foreach (var (mode, task) in new[] { ("observe", "Check which microphone Discord uses during voice calls"),
            ("guide", "Select a microphone in Discord"), ("steer", "Fix the microphone input in Discord") })
        {
            using var card = new PcCard(mode, task, allWindows, adminApp);
            if (card.task.Replace('\n', ' ') != task || card.family.Name != "Tachyon Inter" || card.Deny.IntersectsWith(card.Allow) ||
                card.ButtonAt(card.Allow.Location, false) != card.Allow || card.ButtonAt(card.Stop.Location, true) != card.Stop)
                throw new InvalidDataException("Check the Desk font and button layout.");
            using var image = new Bitmap(Width + 32, card.Height * 2 + 56);
            using var g = Graphics.FromImage(image);
            g.Clear(Color.FromArgb(20, 20, 20));
            using var frame = new Pen(Color.FromArgb(100, 203, 255), 2);
            foreach (bool active in new[] { false, true })
            {
                var size = card.Size;
                int y = active ? card.Height + 40 : 16;
                int x = image.Width - size.Width - 16;
                g.DrawRectangle(frame, x - 6, y - 6, size.Width + 12, size.Height + 12);
                g.TranslateTransform(x, y);
                card.Paint(g, active, Rectangle.Empty, false);
                g.ResetTransform();
            }
            string suffix = adminApp != null ? "-admin" : allWindows ? "-all" : "";
            image.Save(Path.Combine(folder, $"pc-{mode}{suffix}.png"), System.Drawing.Imaging.ImageFormat.Png);
        }
    }
}
