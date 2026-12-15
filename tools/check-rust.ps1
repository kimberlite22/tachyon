<#
.SYNOPSIS
Guarded local Rust compile and lint check (cargo fmt --check + cargo check or cargo clippy).

.DESCRIPTION
Runs fast local Rust checks without freezing Windows or filling C:\:
- Serialized via a local named mutex (at most one agent checks Rust at a time).
- Capped to -Jobs 4 (max 6) and BelowNormal CPU priority.
- Uses one shared Cargo target folder (%USERPROFILE%\.cargo-target\tachyon) across worktrees.
- Never runs cargo test or cargo build --release (use tools\test.ps1 and tools\build-cloud.ps1).

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -Clippy
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -Fmt
#>
[CmdletBinding()]
param(
    [switch]$Clippy,
    [switch]$Fmt,
    [switch]$FmtCheck,
    [switch]$NoFmt,
    [int]$Jobs = 4,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot

if ($Fmt -and $NoFmt) { throw 'Pass either -Fmt or -NoFmt, not both.' }
if ($FmtCheck -and $NoFmt) { throw 'Pass either -FmtCheck or -NoFmt, not both.' }
if ($Fmt -and $FmtCheck) { throw 'Pass either -Fmt or -FmtCheck, not both.' }

$Jobs = [Math]::Max(1, [Math]::Min(6, $Jobs))

$cargoCmd = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargoCmd) {
    $fallback = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path -LiteralPath $fallback) { $cargoPath = $fallback }
    else { Write-Host 'cargo is not installed (https://rustup.rs).' -ForegroundColor Red; exit 1 }
} else {
    $cargoPath = $cargoCmd.Source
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
        [switch]$SetTarget
    )
    $display = "cargo $($Args -join ' ')"
    if ($DryRun) {
        Write-Host "[DryRun] $Name : $display"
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
    }
    $proc = [Diagnostics.Process]::Start($psi)
    try { $proc.PriorityClass = [Diagnostics.ProcessPriorityClass]::BelowNormal } catch {}
    $proc.WaitForExit()
    $sw.Stop()
    $code = $proc.ExitCode
    $status = if ($code -eq 0) { 'PASS' } else { 'FAIL' }
    $color = if ($code -eq 0) { 'Green' } else { 'Red' }
    $secs = [string]::Format([Globalization.CultureInfo]::InvariantCulture, '{0:0.1}s', $sw.Elapsed.TotalSeconds)
    Write-Host "$Name $status ($secs)" -ForegroundColor $color
    return $code
}

$fmtOnly = ($Fmt -or $FmtCheck) -and (-not $Clippy)

if ($Fmt) {
    $code = Invoke-CargoStep -Name 'rust fmt' -Args @('fmt', '--all')
    if ($code -ne 0) { exit $code }
} elseif (-not $NoFmt) {
    $code = Invoke-CargoStep -Name 'rust fmt --check' -Args @('fmt', '--all', '--', '--check')
    if ($code -ne 0) { exit $code }
}

if ($fmtOnly) { exit 0 }

$mutex = [Threading.Mutex]::new($false, 'Local\TachyonRustCheck')
$acquired = $false
try {
    $acquired = $mutex.WaitOne([TimeSpan]::FromMinutes(15))
    if (-not $acquired) {
        Write-Host 'Timed out waiting for another Tachyon Rust check to finish.' -ForegroundColor Red
        exit 1
    }
    if ($Clippy) {
        $code = Invoke-CargoStep -Name 'rust clippy' -Args @('clippy', '--all-targets', '-j', "$Jobs", '--', '-D', 'warnings') -SetTarget
    } else {
        $code = Invoke-CargoStep -Name 'rust check' -Args @('check', '--all-targets', '-j', "$Jobs") -SetTarget
    }
    exit $code
} finally {
    if ($acquired) { try { $mutex.ReleaseMutex() } catch {} }
    $mutex.Dispose()
}
