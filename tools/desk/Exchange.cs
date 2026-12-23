using System;
using System.IO;
using System.Linq;
using System.Text.Json.Nodes;

namespace TachyonDesk;

// Only bytes cross the pipe. A guest cannot name a path for the host to read or overwrite.
static class Exchange
{
    internal static void Validate(string name)
    {
        if (name.Length is < 1 or > 120 || name.Trim() != name || name.EndsWith('.') ||
            name.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0 ||
            System.Text.RegularExpressions.Regex.IsMatch(name, @"^(CON|PRN|AUX|NUL|COM\d|LPT\d)(\.|$)",
                System.Text.RegularExpressions.RegexOptions.IgnoreCase))
            throw new ArgumentException("Expected a simple filename.");
    }

    internal static object Run(JsonObject args)
    {
        const int max = 128 * 1024;
        var folder = Directory.CreateDirectory(Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "TachyonDesk", "Exchange"));
        if (folder.Attributes.HasFlag(FileAttributes.ReparsePoint))
            throw new IOException("Exchange folder cannot be a link.");
        if (args["file"] == null)
        {
            var entries = folder.EnumerateFiles().Take(101).ToArray();
            return new
            {
                folder = folder.FullName,
                files = entries.Take(100).Select(f => new { file = f.Name, size = f.Length }).ToArray(),
                truncated = entries.Length > 100, limit = 100, maxNameLength = 120
            };
        }
        string name = args["file"]!.GetValue<string>();
        Validate(name);
        string path = Path.Combine(folder.FullName, name);
        if (args["base64"] != null)
        {
            var bytes = Convert.FromBase64String(args["base64"]!.GetValue<string>());
            if (bytes.Length > max) throw new IOException("File exceeds 128 KiB.");
            using var output = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None);
            output.Write(bytes);
            return new { path, size = bytes.Length };
        }
        if (File.GetAttributes(path).HasFlag(FileAttributes.ReparsePoint))
            throw new IOException("Exchange files cannot be links.");
        using var input = File.OpenRead(path);
        if (input.Length > max) throw new IOException("File exceeds 128 KiB.");
        var payload = new byte[input.Length];
        input.ReadExactly(payload);
        return new { file = name, base64 = Convert.ToBase64String(payload) };
    }
}
