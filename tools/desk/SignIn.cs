using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace TachyonDesk;

// A sign-in belongs to the interactive Windows logon. No password in MCP, arguments,
// JSON configuration, browser storage, or a credential that survives Windows sign-out.
static class SignIn
{
    const string Target = "TachyonDesk/WindowsSession";
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Credential
    {
        public int Flags, Type;
        public string TargetName, Comment;
        public long LastWritten;
        public int Size;
        public IntPtr Blob;
        public int Persist, Count;
        public IntPtr Attributes;
        public string Alias, User;
    }

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CredWriteW(ref Credential value, int flags);
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CredReadW(string target, int type, int flags, out IntPtr value);
    [DllImport("advapi32.dll")]
    static extern void CredFree(IntPtr value);
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CredDeleteW(string target, int type, int flags);
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool LogonUserW(string user, string domain, string password, int kind,
        int provider, out SafeAccessTokenHandle token);

    internal static void Forget()
    {
        Desktop.RequireOperator(Program.Load(1));
        if (!CredDeleteW(Target, 1, 0) && Marshal.GetLastWin32Error() != 1168) throw new Win32Exception();
        Console.WriteLine("The saved Desk sign-in was removed. Running desktops were left open.");
    }

    static string Prompt()
    {
        if (Console.IsInputRedirected) throw new InvalidOperationException("Run sign-in in your Windows terminal.");
        Console.Write("Windows password for your current login (hidden): ");
        var buffer = new StringBuilder();
        while (true)
        {
            var key = Console.ReadKey(true);
            if (key.Key == ConsoleKey.Enter) break;
            if (key.Key == ConsoleKey.Escape) throw new OperationCanceledException();
            if (key.Key == ConsoleKey.Backspace && buffer.Length > 0) buffer.Length--;
            if (!char.IsControl(key.KeyChar)) buffer.Append(key.KeyChar);
        }
        Console.WriteLine();
        return buffer.ToString();
    }

    internal static void Save(string? secretPath)
    {
        using var owner = WindowsIdentity.GetCurrent();
        var pair = Program.Load(1);
        Desktop.RequireOperator(pair);
        if (!pair.SameLogin) throw new InvalidOperationException("Enable main-account mode first.");
        var password = secretPath == null ? Prompt() : File.ReadAllText(secretPath).TrimEnd('\r', '\n');
        if (password.Length == 0 || password.Contains('\0')) throw new InvalidDataException("A Windows password is required.");
        string[] account = owner.Name.Split('\\', 2);
        if (account.Length != 2 || !LogonUserW(account[1], account[0], password, 3, 0, out var token))
            throw new InvalidOperationException("Windows could not verify the current account password. No sign-in was saved.");
        using (token)
        using (var verified = new WindowsIdentity(token.DangerousGetHandle()))
            if (verified.User != owner.User) throw new UnauthorizedAccessException("Unexpected account.");
        var credential = new Credential
        {
            Type = 1,
            Persist = 1,
            TargetName = Target,
            User = owner.Name,
            Size = password.Length * 2,
            Blob = Marshal.StringToCoTaskMemUni(password)
        };
        try
        {
            if (!CredWriteW(ref credential, 0)) throw new Win32Exception();
        }
        finally { Marshal.ZeroFreeCoTaskMemUnicode(credential.Blob); }
        Console.WriteLine("Windows verified the sign-in for this logon.");
    }

    // Only the local transport host uses the saved sign-in, after checking the RDP server key.
    internal static string ForLocalSession(Pair pair)
    {
        Desktop.RequireOperator(pair);
        if (!pair.SameLogin || !CredReadW(Target, 1, 0, out var ptr))
            throw new InvalidOperationException("Run TachyonDesk.exe sign-in once for this Windows login.");
        try
        {
            var saved = Marshal.PtrToStructure<Credential>(ptr);
            using var user = WindowsIdentity.GetCurrent();
            if (saved.Persist != 1 || saved.Size < 2 || saved.Size % 2 != 0 ||
                !string.Equals(saved.User, user.Name, StringComparison.OrdinalIgnoreCase))
                throw new UnauthorizedAccessException("The saved Windows sign-in does not match.");
            return Marshal.PtrToStringUni(saved.Blob, saved.Size / 2);
        }
        finally { CredFree(ptr); }
    }
}
