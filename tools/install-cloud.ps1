<#
.SYNOPSIS
Installs the cloud-built release tachyon.exe and its stripped CEF runtime files to
%LOCALAPPDATA%\Tachyon\bin\ and updates Desktop and Start Menu shortcuts.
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

$sourceDir = Split-Path -Parent $SourceExe
$binDir = Join-Path $env:LOCALAPPDATA 'Tachyon\bin'
New-Item -ItemType Directory -Force -Path $binDir | Out-Null
$destExe = Join-Path $binDir 'tachyon.exe'

# Stop running Tachyon cleanly only if replacing an active binary.
$running = Get-Process -Name 'tachyon' -ErrorAction SilentlyContinue
if ($running) {
    Write-Host 'Tachyon is currently running; close it before replacing tachyon.exe.' -ForegroundColor Yellow
    exit 1
}

& (Join-Path $PSScriptRoot 'verify-bundle.ps1') -Directory $sourceDir
$files = Get-Content -LiteralPath (Join-Path $repoRoot 'assets\windows-runtime.txt')
New-Item -ItemType Directory -Force -Path (Join-Path $binDir 'locales') | Out-Null
foreach ($file in ($files + 'SHA256SUMS.txt')) {
    Copy-Item -LiteralPath (Join-Path $sourceDir $file) -Destination (Join-Path $binDir $file) -Force
}
& (Join-Path $PSScriptRoot 'verify-bundle.ps1') -Directory $binDir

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
$bundleMb = ((Get-ChildItem -LiteralPath $binDir -Recurse -File | Measure-Object -Property Length -Sum).Sum) / 1MB
Write-Host ("Installed Tachyon ({0:N2} MB exe, {1:N1} MB stripped CEF runtime) -> {2}" -f $mb, $bundleMb, $binDir) -ForegroundColor Green
Write-Host 'Updated Desktop and Start Menu shortcuts.'
