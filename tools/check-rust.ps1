<#
.SYNOPSIS
Guarded local Rust compile and lint check (cargo fmt --check + cargo check or cargo clippy).

.DESCRIPTION
Runs fast local Rust checks without freezing Windows or filling C:\:
- Serialized via a local named mutex (at most one agent checks Rust at a time).
- Capped to -Jobs 4 (max 6) and BelowNormal CPU priority for check/clippy (Normal priority for rustfmt).
- Uses one shared Cargo target folder (%USERPROFILE%\.cargo-target\tachyon) across worktrees.
- Records passing check/clippy runs for the current code tree so tools\test.ps1 and
  tools\build-cloud.ps1 can tell when a Rust change has not been checked locally yet.
- Never runs cargo test or cargo build --release (use tools\test.ps1 and tools\build-cloud.ps1).
- -CloudIfBusy: when another check or another cargo holds a lock this one would wait on, runs
  GitHub's lint (tools\test.ps1 -Only lint, which includes the format check and the Linux and
  macOS compile checks) instead of waiting, and formats nothing.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -Clippy
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -Fmt
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -Clippy -CloudIfBusy
#>
[CmdletBinding()]
param(
    [switch]$Clippy,
    [switch]$Fmt,
    [switch]$FmtCheck,
    [switch]$NoFmt,
    [switch]$CloudIfBusy,
    [int]$Jobs = 4,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'native.ps1')
. (Join-Path $PSScriptRoot 'test-results.ps1')
$repoRoot = Split-Path -Parent $PSScriptRoot
$cefToolchain = ''

if ($Fmt -and $NoFmt) { throw 'Pass either -Fmt or -NoFmt, not both.' }
if ($FmtCheck -and $NoFmt) { throw 'Pass either -FmtCheck or -NoFmt, not both.' }
if ($Fmt -and $FmtCheck) { throw 'Pass either -Fmt or -FmtCheck, not both.' }

$Jobs = [Math]::Max(1, [Math]::Min(6, $Jobs))

$cargoCmd = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargoCmd) {
    $fallback = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path -LiteralPath $fallback) { $cargoPath = $fallback }
    elseif ($DryRun) { $cargoPath = 'cargo' }
    else { Write-Host 'cargo is not installed (https://rustup.rs).' -ForegroundColor Red; exit 1 }
} else {
    $cargoPath = $cargoCmd.Source
}

# What this check would have to wait for, or nothing.
function Get-BusyReason {
    $check = [Threading.Mutex]::new($false, 'Local\TachyonRustCheck')
    try {
        if (!$check.WaitOne(0)) { return 'Another Tachyon Rust check is running' }
        $check.ReleaseMutex()
    } catch [Threading.AbandonedMutexException] {
        $check.ReleaseMutex()
    } finally {
        $check.Dispose()
    }
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $cache = Join-Path $cargoHome '.package-cache'
    if (!(Test-Path -LiteralPath $cache -PathType Leaf)) { return }
    $file = [IO.File]::Open($cache, 'Open', 'ReadWrite', 'ReadWrite')
    try {
        $file.Lock(0, 1)
        $file.Unlock(0, 1)
    } catch [IO.IOException] {
        return 'Another cargo holds the package cache lock'
    } finally {
        $file.Dispose()
    }
}

if ($CloudIfBusy -and -not $DryRun) {
    $busy = Get-BusyReason
    if ($busy) {
        Write-Host "$busy, so GitHub runs the lint instead (tools\test.ps1 -Only lint). Nothing is formatted here." -ForegroundColor Yellow
        & (Join-Path $PSScriptRoot 'test.ps1') -Only lint
        exit $LASTEXITCODE
    }
}

$targetDir = if ($env:TACHYON_CARGO_TARGET_DIR) {
    $env:TACHYON_CARGO_TARGET_DIR
} else {
    Join-Path $env:USERPROFILE '.cargo-target\tachyon'
}

function Invoke-CargoStep {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string[]]$Args,
        [switch]$SetTarget,
        [switch]$NormalPriority
    )
    $priority = if ($NormalPriority) { [Diagnostics.ProcessPriorityClass]::Normal } else { [Diagnostics.ProcessPriorityClass]::BelowNormal }
    $display = "cargo $($Args -join ' ')"
    if ($DryRun) {
        Write-Host "[DryRun] $Name ($priority): $display"
        return 0
    }
    Write-Host "== $Name ==" -ForegroundColor Cyan
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $psi = [Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $cargoPath
    $psi.WorkingDirectory = $repoRoot
    $psi.UseShellExecute = $false
    $quoted = $Args | ForEach-Object { if ($_ -match '[\s"]') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ } }
    $psi.Arguments = ($quoted -join ' ')
    if ($SetTarget) {
        $psi.EnvironmentVariables['CARGO_TARGET_DIR'] = $targetDir
        if ($cefToolchain) { $psi.EnvironmentVariables['RUSTUP_TOOLCHAIN'] = $cefToolchain }
        if ($env:OS -eq 'Windows_NT') {
            Set-CefCheckEnvironment -Variables $psi.EnvironmentVariables -Target $targetDir -Jobs $Jobs
        }
    }
    $proc = [Diagnostics.Process]::Start($psi)
    try { $proc.PriorityClass = $priority } catch {}
    $proc.WaitForExit()
    $sw.Stop()
    $code = $proc.ExitCode
    $status = if ($code -eq 0) { 'PASS' } else { 'FAIL' }
    $color = if ($code -eq 0) { 'Green' } else { 'Red' }
    $secs = [string]::Format([Globalization.CultureInfo]::InvariantCulture, '{0:F1}s', $sw.Elapsed.TotalSeconds)
    Write-Host "$Name $status ($secs)" -ForegroundColor $color
    return $code
}

$fmtOnly = ($Fmt -or $FmtCheck) -and (-not $Clippy)

if ($Fmt) {
    $code = Invoke-CargoStep -Name 'rust fmt' -Args @('fmt', '--all') -NormalPriority
    if ($code -ne 0) { exit $code }
} elseif (-not $NoFmt) {
    $code = Invoke-CargoStep -Name 'rust fmt --check' -Args @('fmt', '--all', '--', '--check') -NormalPriority
    if ($code -ne 0) { exit $code }
}

if ($fmtOnly) { exit 0 }

if ($env:OS -eq 'Windows_NT') {
    . (Join-Path $PSScriptRoot 'cef-check.ps1')
    try {
        $hostLine = & rustc -vV | Where-Object { $_ -like 'host: *' }
        if (-not $hostLine) { throw 'Could not identify the Windows Rust compiler.' }
        $triple = $hostLine.Substring(6).Trim()
        $installed = @()
        if ($triple -notmatch '-windows-msvc$' -and (Get-Command rustup -ErrorAction SilentlyContinue)) {
            $installed = @(& rustup toolchain list | ForEach-Object { ($_ -split '\s+')[0] })
        }
        $cefToolchain = Get-CefRustToolchain $triple $installed
        if ($cefToolchain) { Write-Host "Using $cefToolchain for this CEF check." }
        $target = if ($env:CARGO_BUILD_TARGET) { $env:CARGO_BUILD_TARGET } else { $triple }
        if ($env:CARGO_BUILD_TARGET -and $target -notmatch '-windows-msvc$') {
            throw "CARGO_BUILD_TARGET points to $target. CEF on Windows needs MSVC."
        }
        $arch = if ($target -like 'aarch64-*') { 'arm64' } else { 'x64' }
        $roots = @($env:WindowsSdkDir, $env:UniversalCRTSdkDir, "$([Environment]::GetFolderPath('ProgramFilesX86'))\Windows Kits\10")
        foreach ($key in 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots','HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots') {
            $roots += (Get-ItemProperty -LiteralPath $key -Name KitsRoot10 -ErrorAction SilentlyContinue).KitsRoot10
        }
        if (-not (Test-CefSdk $arch $roots $env:LIB)) {
            throw "Incomplete Windows SDK for $arch. Missing kernel32.lib or ucrt.lib."
        }
    } catch {
        $reason = "$_ Run tools\test.ps1 -Only lint for GitHub lint."
        if ($DryRun) { Write-Warning $reason }
        else { Write-Host $reason -ForegroundColor Red; exit 1 }
    }
}

if ($DryRun) {
    if ($Clippy) {
        $code = Invoke-CargoStep -Name 'rust clippy' -Args @('clippy', '--all-targets', '-j', "$Jobs", '--', '-D', 'warnings') -SetTarget
    } else {
        $code = Invoke-CargoStep -Name 'rust check' -Args @('check', '--all-targets', '-j', "$Jobs") -SetTarget
    }
    exit $code
}

$mutex = [Threading.Mutex]::new($false, 'Local\TachyonRustCheck')
$acquired = $false
try {
    $acquired = $mutex.WaitOne([TimeSpan]::FromMinutes(15))
    if (-not $acquired) {
        Write-Host 'Timed out waiting for another Tachyon Rust check to finish.' -ForegroundColor Red
        exit 1
    }
    $before = $null
    try { $before = Get-CodeTreeHash -RepoRoot $repoRoot }
    catch { Write-Host "Could not identify source before checking: $_" -ForegroundColor Yellow }
    if ($Clippy) {
        $code = Invoke-CargoStep -Name 'rust clippy' -Args @('clippy', '--all-targets', '-j', "$Jobs", '--', '-D', 'warnings') -SetTarget
    } else {
        $code = Invoke-CargoStep -Name 'rust check' -Args @('check', '--all-targets', '-j', "$Jobs") -SetTarget
    }
    if ($code -eq 0 -and $before) {
        try {
            $tree = Get-CodeTreeHash -RepoRoot $repoRoot
            if ($tree -ceq $before) { Add-PassingRustCheck -RepoRoot $repoRoot -Tree $tree }
            else { Write-Host 'Source changed during the check. No local pass recorded.' -ForegroundColor Yellow }
        } catch {
            Write-Host "Could not compute code tree to record passing check: $_" -ForegroundColor Yellow
        }
    }
    exit $code
} finally {
    if ($acquired) { try { $mutex.ReleaseMutex() } catch {} }
    $mutex.Dispose()
}
