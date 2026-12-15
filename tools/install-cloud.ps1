<#
.SYNOPSIS
Installs the cloud-built release tachyon.exe to %LOCALAPPDATA%\Tachyon\bin\tachyon.exe and
creates Desktop and Start Menu shortcuts.
#>
[CmdletBinding()]
param(
    [string]$SourceExe = ''
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot

if (-not $SourceExe) {
    $found = Get-ChildItem -LiteralPath (Join-Path $repoRoot 'dist\cloud') -Recurse -Filter 'tachyon.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $found) {
        throw 'No cloud release build found under dist\cloud\. Run tools\build-cloud.ps1 first.'
    }
    $SourceExe = $found.FullName
}

$binDir = Join-Path $env:LOCALAPPDATA 'Tachyon\bin'
New-Item -ItemType Directory -Force -Path $binDir | Out-Null
$destExe = Join-Path $binDir 'tachyon.exe'

# Stop running Tachyon cleanly only if replacing an active binary.
$running = Get-Process -Name 'tachyon' -ErrorAction SilentlyContinue
if ($running) {
    Write-Host 'Tachyon is currently running; close it before replacing tachyon.exe.' -ForegroundColor Yellow
    exit 1
}

Copy-Item -LiteralPath $SourceExe -Destination $destExe -Force

$shell = New-Object -ComObject WScript.Shell
$iconPath = Join-Path $repoRoot 'assets\icon.ico'
$targets = @(
    (Join-Path ([Environment]::GetFolderPath('Desktop')) 'Tachyon.lnk'),
    (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Tachyon.lnk')
)
foreach ($lnkPath in $targets) {
    $sc = $shell.CreateShortcut($lnkPath)
    $sc.TargetPath = $destExe
    $sc.WorkingDirectory = $binDir
    $sc.Description = 'Tachyon Browser (by Paramythion)'
    if (Test-Path -LiteralPath $iconPath) {
        $sc.IconLocation = "$destExe,0"
    }
    $sc.Save()
}

$mb = (Get-Item -LiteralPath $destExe).Length / 1MB
Write-Host ("Installed Tachyon ({0:N2} MB) -> {1}" -f $mb, $destExe) -ForegroundColor Green
Write-Host 'Updated Desktop and Start Menu shortcuts.'
