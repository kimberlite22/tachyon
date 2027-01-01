using System;
using System.Buffers;
using System.Collections.Generic;
using System.ComponentModel;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text.Json.Nodes;
using System.Threading;
using System.Windows.Forms;

namespace TachyonDesk;

static class Input
{
    internal const int Width = 1280, Height = 720;

    // Native INPUT layout for win-x64. The paired desktop uses fixed coordinates.
    [StructLayout(LayoutKind.Explicit, Size = 40)]
    struct Event
    {
        [FieldOffset(0)] public uint type;
        [FieldOffset(8)] public int x;
        [FieldOffset(12)] public int y;
        [FieldOffset(16)] public int wheel;
        [FieldOffset(20)] public uint mouse;
        [FieldOffset(8)] public ushort vk;
        [FieldOffset(10)] public ushort unicode;
        [FieldOffset(12)] public uint keyboard;
    }
    [DllImport("user32.dll", SetLastError = true)]
    static extern uint SendInput(uint count, Event[] events, int size);

    static void Send(params Event[] events)
    {
        if (events.Length > 0 && SendInput((uint)events.Length, events, 40) != events.Length)
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Windows rejected desktop input.");
    }

    // Foreground input is in physical pixels, including displays left of the primary.
    internal static int Absolute(int offset, int size)
    {
        if (offset < 0 || offset >= size) throw new ArgumentOutOfRangeException(nameof(offset));
        return (int)((2L * offset + 1) * 32768 / size);
    }

    internal static uint ButtonFlag(string button) => button switch
    {
        "left" => 2u, "right" => 8u, "middle" => 32u, _ => throw new ArgumentException("Unknown button.")
    };

    static Event Wheel(int delta) => new() { wheel = 120 * delta, mouse = 0x0800 };

    // Foreground clicks send both events together. Viewer drags hold the button
    // between down and up, with a five-second safety release.
    internal static void Pointer(Rectangle screen, Point point, string button, int? wheel)
    {
        var move = new Event { mouse = 0xc001,
            x = Absolute(point.X - screen.X, screen.Width), y = Absolute(point.Y - screen.Y, screen.Height) };
        if (wheel is int delta)
        {
            if (delta is < -20 or > 20 or 0) throw new ArgumentException("Scroll by 1 to 20 notches.");
            Send(move, Wheel(delta));
            return;
        }
        uint down = ButtonFlag(button);
        Send(move, new Event { mouse = down }, new Event { mouse = down * 2 });
    }

    static Bitmap Screen()
    {
        var bitmap = new Bitmap(Width, Height, PixelFormat.Format32bppRgb);
        try
        {
            using var g = Graphics.FromImage(bitmap);
            g.CopyFromScreen(0, 0, 0, 0, bitmap.Size);
            var position = Cursor.Position;
            Cursors.Default.Draw(g, new Rectangle(position, Cursors.Default.Size));
            return bitmap;
        }
        catch { bitmap.Dispose(); throw; }
    }

    internal static string Png()
    {
        using var bitmap = Screen();
        using var stream = new MemoryStream();
        bitmap.Save(stream, ImageFormat.Png);
        return Convert.ToBase64String(stream.GetBuffer(), 0, (int)stream.Length);
    }

    // Hash the locked bitmap in a small pooled buffer. Only convert and send changed frames.
    internal static byte[]? ChangedFrame(Bitmap bitmap, string? previous, out string stamp)
    {
        const int stride = Width * 4;
        const int length = stride * Height;
        var data = bitmap.LockBits(new Rectangle(0, 0, Width, Height), ImageLockMode.ReadOnly, PixelFormat.Format32bppRgb);
        try
        {
            if (data.Stride != stride) throw new InvalidDataException("Unexpected screen stride.");
            using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
            var chunk = ArrayPool<byte>.Shared.Rent(65536);
            try
            {
                for (int offset = 0; offset < length; offset += chunk.Length)
                {
                    int count = Math.Min(chunk.Length, length - offset);
                    Marshal.Copy(data.Scan0 + offset, chunk, 0, count);
                    hash.AppendData(chunk, 0, count);
                }
                stamp = Convert.ToHexString(hash.GetHashAndReset());
            }
            finally { ArrayPool<byte>.Shared.Return(chunk, clearArray: true); }
            if (previous == stamp) return null;
            var bytes = GC.AllocateUninitializedArray<byte>(length);
            Marshal.Copy(data.Scan0, bytes, 0, bytes.Length);
            for (int i = 0; i < bytes.Length; i += 4)
            {
                (bytes[i], bytes[i + 2]) = (bytes[i + 2], bytes[i]);
                bytes[i + 3] = 255;
            }
            return bytes;
        }
        finally { bitmap.UnlockBits(data); }
    }

    internal static byte[]? Frame(string? previous, out string stamp)
    {
        using var bitmap = Screen();
        return ChangedFrame(bitmap, previous, out stamp);
    }

    static uint held;
    static readonly object pointerLock = new();
    static readonly System.Threading.Timer releaseAfterDisconnect = new(_ =>
    {
        try { Release(); } catch (Win32Exception e) { Console.Error.WriteLine(e.Message); }
    });
    internal static void Release()
    {
        lock (pointerLock)
        {
            releaseAfterDisconnect.Change(Timeout.Infinite, Timeout.Infinite);
            if (held != 0) { Send(new Event { mouse = held }); held = 0; }
        }
    }
    static void Down(string button)
    {
        Release();
        uint flag = ButtonFlag(button);
        lock (pointerLock)
        {
            held = flag * 2;
            Send(new Event { mouse = flag });
            releaseAfterDisconnect.Change(5000, Timeout.Infinite);
        }
    }

    internal static void Validate(int x, int y)
    {
        if (x is < 0 or >= Width || y is < 0 or >= Height) throw new ArgumentOutOfRangeException("Desktop point");
    }
    static void Move(int x, int y)
    {
        Validate(x, y);
        Send(new Event { x = Absolute(x, Width), y = Absolute(y, Height), mouse = 0x8001 });
    }
    internal static void Click(int x, int y, string button)
    {
        Move(x, y);
        try { Down(button); } finally { Release(); }
    }
    internal static void ValidateDelta(int delta)
    {
        if (delta is < -100 or > 100) throw new ArgumentException("Wheel delta out of range.");
    }
    internal static void Scroll(int x, int y, int delta)
    {
        ValidateDelta(delta);
        Move(x, y);
        Send(Wheel(delta));
    }
    internal static void Drag(int x, int y, int endX, int endY, Action<int, int>? check = null)
    {
        Validate(endX, endY);
        Move(x, y);
        try
        {
            Down("left");
            for (int i = 1; i <= 16; i++)
            {
                Thread.Sleep(12);
                int nextX = x + (endX - x) * i / 16, nextY = y + (endY - y) * i / 16;
                check?.Invoke(nextX, nextY);
                Move(nextX, nextY);
            }
        }
        finally { Release(); }
    }

    internal static ushort Code(string key)
    {
        key = key.ToUpperInvariant() switch
        {
            "CTRL" => "ControlKey",
            "SHIFT" => "ShiftKey",
            "ALT" => "Menu",
            "WIN" => "LWin",
            "RETURN" => "Enter",
            "ESC" => "Escape",
            "BACKSPACE" => "Back",
            "SPACE" => "Space",
            _ when key.Length == 1 && char.IsAsciiDigit(key[0]) => "D" + key,
            _ => key
        };
        if (key.Length == 0 || !char.IsAsciiLetter(key[0]) || key.Contains(',') ||
            !Enum.TryParse<Keys>(key, true, out var value) || !Enum.IsDefined(value) || (int)value is < 8 or > 254)
            throw new ArgumentException("Unknown key.");
        return (ushort)value;
    }
    static Event Key(ushort code, bool up) => new()
    {
        type = 1,
        vk = code,
        keyboard = (up ? 2u : 0u) | (code is >= 33 and <= 40 or 45 or 46 or 91 or 92 ? 1u : 0u)
    };
    internal static ushort[] ChordCodes(string key, int ms)
    {
        var codes = key.Split('+').Select(Code).ToArray();
        if (codes.Length > 5 || ms is < 0 or > 2000) throw new ArgumentException("Chord or hold too long.");
        return codes;
    }
    internal static void Chord(string key, int ms)
    {
        var codes = ChordCodes(key, ms);
        try
        {
            Send(codes.Select(k => Key(k, false)).ToArray());
            if (ms > 0) Thread.Sleep(ms);
        }
        finally { Send(codes.Reverse().Select(k => Key(k, true)).ToArray()); }
    }
    internal static void ValidateText(string text)
    {
        if (text.Length > 4096) throw new ArgumentException("Type up to 4096 characters at a time.");
    }
    internal static void Text(string text)
    {
        ValidateText(text);
        var keys = new List<Event>();
        foreach (char c in text)
        {
            keys.Add(new Event { type = 1, unicode = c, keyboard = 4 });
            keys.Add(new Event { type = 1, unicode = c, keyboard = 6 });
        }
        Send(keys.ToArray());
    }
    internal static string ViewerKey(string key)
    {
        if (key.Length == 0) return "";
        var c = key[^1];
        if (c is >= '\x10' and <= '\x13') return "";
        string? code = c switch
        {
            '\b' => "Backspace",
            '\t' or '\x19' => "Tab",
            '\n' or '\r' => "Enter",
            '\x7f' => "Delete",
            '\uf700' => "Up",
            '\uf701' => "Down",
            '\uf702' => "Left",
            '\uf703' => "Right",
            '\uf729' => "Home",
            '\uf72b' => "End",
            '\uf72c' => "PageUp",
            '\uf72d' => "PageDown",
            >= '\uf704' and <= '\uf70f' => "F" + (c - 0xf704 + 1),
            _ => null
        };
        if (code != null) return key[..^1] + code;
        if (key.Length == 7 && key.StartsWith("Shift+", StringComparison.Ordinal)) return c.ToString();
        return key;
    }

    internal static void Viewer(string verb, JsonObject op)
    {
        int x = (int)Math.Round(op["x"]!.GetValue<double>() * (Width - 1));
        int y = (int)Math.Round(op["y"]!.GetValue<double>() * (Height - 1));
        string key = op["key"]!.ToString();
        switch (verb)
        {
            case "down": Move(x, y); Down(key); break;
            case "move": if (held != 0) Move(x, y); break;
            case "up": try { Move(x, y); } finally { Release(); } break;
            case "wheel": Scroll(x, y, key == "up" ? 1 : -1); break;
            case "key":
                key = ViewerKey(key);
                if (key.Length == 0) break;
                if (key.Length == 1 && !char.IsControl(key[0]) && char.GetUnicodeCategory(key[0]) != System.Globalization.UnicodeCategory.PrivateUse) Text(key);
                else Chord(key, 0);
                break;
        }
    }
}
