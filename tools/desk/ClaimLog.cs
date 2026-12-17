using System;
using System.IO;
using System.Text.Json;
using System.Threading;

namespace TachyonDesk;

// Correlate claims only within this Desk connection. The audit ID is independent
// of both the browser's thread identity and the desktop control lease.
sealed class ClaimLog(Guid session, string? directory = null)
{
    readonly Guid claim = Guid.NewGuid();
    internal bool Failed { get; private set; }

    internal void Write(string stage, int? desktop)
    {
        try
        {
            var root = directory ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "TachyonDesk");
            string path = Path.Combine(root, "claims.jsonl");
            var line = JsonSerializer.Serialize(new { utc = DateTimeOffset.UtcNow, claim, session, stage, desktop });
            using var guard = new Mutex(false, @"Local\TachyonDesk-claim-log");
            try { if (!guard.WaitOne(500)) throw new IOException("Claim log busy."); }
            catch (AbandonedMutexException) { }
            try
            {
                Directory.CreateDirectory(root);
                if (File.Exists(path) && new FileInfo(path).Length >= 256 * 1024)
                    File.Move(path, path + ".previous", true);
                File.AppendAllText(path, line + Environment.NewLine);
            }
            finally { guard.ReleaseMutex(); }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or WaitHandleCannotBeOpenedException)
        {
            Failed = true;
            Console.Error.WriteLine("Desk claim history unavailable.");
        }
    }
}
