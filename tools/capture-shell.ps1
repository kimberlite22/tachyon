# Capture isolated native pages in the cloud. MCP stays off, so no endpoint
# or per-run secret can appear in the settings screenshot.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Run this in the Windows build workflow.' }
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class TachyonCapture {
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
    [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr window, uint msg, IntPtr wp, IntPtr lp);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr window, out Rect rect);
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int left, top, right, bottom; }
}
'@
New-Item -ItemType Directory -Force previews | Out-Null
foreach ($page in @('extensions', 'settings', 'memory')) {
    $route = if ($page -eq 'memory') { 'settings' } else { $page }
    $env:TACHYON_DATA = Join-Path $env:RUNNER_TEMP "tachyon-preview-$page"
    New-Item -ItemType Directory -Force $env:TACHYON_DATA | Out-Null
    'mcp_enabled = false' | Set-Content (Join-Path $env:TACHYON_DATA 'config.toml') -Encoding utf8NoBOM
    @{
        tabs = @(@{url = "tachyon://$route"; title = (Get-Culture).TextInfo.ToTitleCase($route)})
        active = 0
        window = @{width = 1000; height = 680; maximized = $false}
    } | ConvertTo-Json -Depth 4 | Set-Content (Join-Path $env:TACHYON_DATA 'session.json') -Encoding utf8NoBOM
    $app = Start-Process -FilePath "$PWD\dist\tachyon.exe" -WindowStyle Hidden -PassThru
    try {
        $null = $app.WaitForInputIdle(10000)
        Start-Sleep -Seconds 3
        $app.Refresh()
        $hwnd = $app.MainWindowHandle
        $null = [TachyonCapture]::SetWindowPos($hwnd,[IntPtr]::Zero,0,0,1000,680,20)
        Start-Sleep -Milliseconds 500
        if ($page -eq 'memory') {
            # Select Performance in the settings sidebar of the 1000x680 test window.
            $point = [IntPtr]((219 -shl 16) + 78)
            $null = [TachyonCapture]::SendMessageW($hwnd, 0x0200, [IntPtr]::Zero, $point)
            $null = [TachyonCapture]::SendMessageW($hwnd, 0x0201, [IntPtr]1, $point)
            $null = [TachyonCapture]::SendMessageW($hwnd, 0x0202, [IntPtr]::Zero, $point)
            Start-Sleep -Milliseconds 400
        }
        $rect = [TachyonCapture+Rect]::new()
        if (-not [TachyonCapture]::GetClientRect($hwnd,[ref]$rect)) { throw "No $page window" }
        $image = [Drawing.Bitmap]::new($rect.right, $rect.bottom)
        $graphics = [Drawing.Graphics]::FromImage($image)
        $dc = $graphics.GetHdc()
        try {
            if (-not [TachyonCapture]::PrintWindow($hwnd, $dc, 3)) { throw "Cannot capture $page" }
        } finally {
            $graphics.ReleaseHdc($dc)
            $graphics.Dispose()
        }
        $image.Save("$PWD\previews\$page.png", [Drawing.Imaging.ImageFormat]::Png)
        $image.Dispose()
    } finally {
        if (-not $app.HasExited) {
            $null = $app.CloseMainWindow()
            if (-not $app.WaitForExit(10000)) { $app.Kill() }
        }
        $app.Dispose()
    }
}
