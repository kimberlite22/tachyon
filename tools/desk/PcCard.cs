using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Text;
using System.IO;

namespace TachyonDesk;

// The companion can run without the browser. Use the same dark surface and
// agent colors as the default Tachyon theme.
static class PcCard
{
    internal const int Width = 480, Height = 276, Bar = 80;
    internal static readonly Color Accent = Color.FromArgb(168, 85, 247);
    internal static readonly Rectangle Allow = new(314, 216, 144, 40);
    internal static readonly Rectangle Deny = new(214, 216, 90, 40);
    internal static readonly Rectangle Stop = new(382, 20, 78, 40);

    internal static void Paint(Graphics g, string mode, string label, bool active)
    {
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
        int height = active ? Bar : Height;
        using var surface = new SolidBrush(Color.FromArgb(23, 21, 28));
        g.FillRectangle(surface, 0, 0, Width, height);
        using var border = new Pen(Color.FromArgb(105, 80, 135));
        g.DrawRectangle(border, 0, 0, Width - 1, height - 1);
        using var white = new SolidBrush(Color.FromArgb(245, 243, 255));
        using var muted = new SolidBrush(Color.FromArgb(196, 190, 207));
        using var purple = new SolidBrush(Color.FromArgb(205, 166, 255));
        using var primary = new SolidBrush(Color.FromArgb(124, 58, 237));
        using var secondary = new SolidBrush(Color.FromArgb(54, 49, 64));
        using var red = new SolidBrush(Color.FromArgb(177, 41, 54));

        void Text(string text, int size, Brush brush, Rectangle area, bool bold = false, bool centered = false)
        {
            using var font = new Font("Segoe UI", size, bold ? FontStyle.Bold : FontStyle.Regular, GraphicsUnit.Pixel);
            using var format = new StringFormat { Alignment = centered ? StringAlignment.Center : StringAlignment.Near,
                LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter };
            g.DrawString(text, font, brush, area, format);
        }
        void Button(string caption, Rectangle rect, Brush color)
        {
            using var outline = new GraphicsPath();
            outline.AddRoundedRectangle(rect, new Size(8, 8));
            g.FillPath(color, outline);
            Text(caption, 15, white, rect, true, true);
        }
        if (active)
        {
            string status = mode switch { "observe" => "observing", "guide" => "guiding", _ => "steering" };
            Text("Tachyon is " + status, 17, white, new(16, 10, 340, 26), true);
            Text(mode == "steer" ? "Move the mouse or press a key to stop" : "Press Ctrl+Alt+F8 to stop",
                15, purple, new(16, 39, 362, 26));
            Button("Stop", Stop, red);
            return;
        }

        string title = mode switch { "observe" => "Observe my PC", "guide" => "Guide me", _ => "Steer my PC" };
        string ability = mode switch
        {
            "observe" => "Read controls and take screenshots. You keep control.",
            "guide" => "Read, take screenshots and highlight. You keep control.",
            _ => "Read, take screenshots, click, scroll and type."
        };
        Text("TACHYON", 13, purple, new(18, 14, 150, 21), true);
        Text(PcGrant.Minutes + " minutes", 14, muted, new(388, 14, 88, 21));
        Text(title, 24, white, new(17, 38, 446, 34), true);
        Text(label, label.Length > 52 ? 13 : 16, white, new(18, 73, 444, 47));
        Text(ability, 15, purple, new(18, 125, 450, 24));
        Text("Bring the window you want to share to the front. Screenshots include anything covering it.",
            15, muted, new(18, 151, 444, 48));
        Text("Ctrl+Alt+F8 to stop", 14, muted, new(18, 216, 190, 40));
        Button("Deny", Deny, secondary);
        Button("Allow once", Allow, primary);
    }

    // Render the live drawing code on the Windows runner without opening a window.
    internal static void Preview(string folder)
    {
        Directory.CreateDirectory(folder);
        using var image = new Bitmap(Width + 32, Height + Bar + 56);
        using var g = Graphics.FromImage(image);
        g.Clear(Color.FromArgb(12, 12, 14));
        using var frame = new Pen(Color.FromArgb(100, 203, 255), 2);
        foreach (var (mode, task) in new[] { ("observe", "Explain the microphone settings in Discord"),
            ("guide", "Show me where to select a microphone in Discord"), ("steer", "Fix the microphone input in Discord") })
        {
            foreach (bool active in new[] { false, true })
            {
                int y = active ? Height + 40 : 16;
                g.DrawRectangle(frame, 10, y - 6, Width + 12, (active ? Bar : Height) + 12);
                g.TranslateTransform(16, y);
                Paint(g, mode, task, active);
                g.ResetTransform();
            }
            image.Save(Path.Combine(folder, $"pc-{mode}.png"), System.Drawing.Imaging.ImageFormat.Png);
        }
    }
}
