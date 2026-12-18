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
    internal const int Width = 364, BarWidth = 202, BarHeight = 54;
    internal static readonly Color Accent = Color.White;
    internal static readonly Rectangle Stop = new(118, 11, 72, 32);
    internal Rectangle Allow => new(Width - 126, Height - 50, 106, 32);
    internal Rectangle Deny => new(Width - 210, Height - 50, 76, 32);
    internal int Height { get; }

    readonly PrivateFontCollection fonts = new();
    readonly byte[] data;
    readonly FontFamily family;
    readonly Font title, body, primary, secondary;
    readonly string task;
    readonly string heading;
    readonly string status;

    internal PcCard(string mode, string label)
    {
        using var font = typeof(PcCard).Assembly.GetManifestResourceStream("TachyonInter.ttf")
            ?? throw new InvalidDataException("Missing Tachyon Inter.");
        data = GC.AllocateUninitializedArray<byte>((int)font.Length, pinned: true);
        font.ReadExactly(data);
        fonts.AddMemoryFont(Marshal.UnsafeAddrOfPinnedArrayElement(data, 0), data.Length);
        family = fonts.Families[0];
        title = new Font(family, 18, FontStyle.Bold, GraphicsUnit.Pixel);
        body = new Font(family, 14, FontStyle.Regular, GraphicsUnit.Pixel);
        primary = new Font(family, 13, FontStyle.Bold, GraphicsUnit.Pixel);
        secondary = new Font(family, 13, FontStyle.Regular, GraphicsUnit.Pixel);
        (heading, status) = mode switch
        {
            "observe" => ("Observe my PC", "Observing"),
            "guide" => ("Guide me", "Guiding"),
            _ => ("Steer my PC", "Steering")
        };
        task = label;
        // Never ellipsize the task the user is approving.
        using var sample = new Bitmap(1, 1);
        using var g = Graphics.FromImage(sample);
        Height = 122 + (int)Math.Ceiling(g.MeasureString(task, body, Width - 40).Height);
    }

    public void Dispose()
    {
        title.Dispose();
        body.Dispose();
        primary.Dispose();
        secondary.Dispose();
        family.Dispose();
        fonts.Dispose();
        GC.KeepAlive(data);
    }

    internal Size SizeFor(bool active) => active ? new(BarWidth, BarHeight) : new(Width, Height);
    internal Rectangle ButtonAt(Point p, bool active)
    {
        if (active) return Stop.Contains(p) ? Stop : Rectangle.Empty;
        if (Allow.Contains(p)) return Allow;
        return Deny.Contains(p) ? Deny : Rectangle.Empty;
    }

    internal static GraphicsPath Outline(Size size, float scale)
    {
        var path = new GraphicsPath();
        int radius = (int)Math.Round(16 * scale);
        path.AddRoundedRectangle(new Rectangle(Point.Empty, size), new Size(radius, radius));
        return path;
    }

    internal void Paint(Graphics g, bool active, Rectangle hovered, bool down)
    {
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.TextRenderingHint = TextRenderingHint.AntiAlias;
        var size = SizeFor(active);
        using var border = new Pen(Color.FromArgb(43, 43, 43));
        using var card = Outline(new Size(size.Width - 1, size.Height - 1), 1);
        g.FillPath(Brushes.Black, card);
        g.DrawPath(border, card);

        void Button(string caption, Rectangle rect, bool solid)
        {
            using var pill = new GraphicsPath();
            pill.AddRoundedRectangle(rect, new Size(rect.Height / 2, rect.Height / 2));
            bool hover = hovered == rect;
            int shade = solid ? (hover ? down ? 189 : 219 : 255) : (hover ? down ? 31 : 20 : 0);
            using var fill = new SolidBrush(Color.FromArgb(shade, shade, shade));
            g.FillPath(fill, pill);
            if (!solid) g.DrawPath(hover ? Pens.White : border, pill);
            using var center = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center };
            g.DrawString(caption, solid ? primary : secondary, solid ? Brushes.Black : Brushes.White, rect, center);
        }

        if (active)
        {
            using var middle = new StringFormat { LineAlignment = StringAlignment.Center };
            g.DrawString(hovered == Stop ? "Ctrl+Alt+F8" : status, body, Brushes.White, new Rectangle(16, 0, 100, BarHeight), middle);
            Button("Stop", Stop, true);
            return;
        }

        g.DrawString(heading, title, Brushes.White, 17, 16);
        g.DrawString(task, body, Brushes.White, new Rectangle(18, 48, Width - 38, Height - 102));
        Button("Deny", Deny, false);
        Button("Allow once", Allow, true);
    }

    internal static void Preview(string folder)
    {
        Directory.CreateDirectory(folder);
        foreach (var (mode, task) in new[] { ("observe", "Explain the microphone settings in Discord"),
            ("guide", "Show me where to select a microphone in Discord"), ("steer", "Fix the microphone input in Discord") })
        {
            using var card = new PcCard(mode, task);
            if (card.family.Name != "Tachyon Inter" || card.Deny.IntersectsWith(card.Allow) ||
                card.ButtonAt(card.Allow.Location, false) != card.Allow || card.ButtonAt(Stop.Location, true) != Stop)
                throw new InvalidDataException("Check the Desk font and button layout.");
            using var image = new Bitmap(Width + 32, card.Height + BarHeight + 56);
            using var g = Graphics.FromImage(image);
            g.Clear(Color.FromArgb(20, 20, 20));
            using var frame = new Pen(Color.FromArgb(100, 203, 255), 2);
            foreach (bool active in new[] { false, true })
            {
                var size = card.SizeFor(active);
                int y = active ? card.Height + 40 : 16;
                int x = image.Width - size.Width - 16;
                g.DrawRectangle(frame, x - 6, y - 6, size.Width + 12, size.Height + 12);
                g.TranslateTransform(x, y);
                card.Paint(g, active, Rectangle.Empty, false);
                g.ResetTransform();
            }
            image.Save(Path.Combine(folder, $"pc-{mode}.png"), System.Drawing.Imaging.ImageFormat.Png);
        }
    }
}
