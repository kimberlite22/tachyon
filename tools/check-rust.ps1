<#
.SYNOPSIS
Guarded local Rust compile and lint check (cargo fmt --check + cargo check or cargo clippy).

.DESCRIPTION
Runs fast local Rust checks without freezing Windows or filling C:\:
- A local mutex serializes check and clippy across worktrees in FIFO order. Formatting runs
  before the lock. While waiting, the script prints queue position, elapsed wait time, the
  holding PID/age/mode when it changes, and the -CloudIfBusy hint.
- -WaitMinutes adjusts how long to wait for the mutex (default 30; 0 waits indefinitely).
- -Short passes --message-format=short to check/clippy for compact compiler diagnostics.
- Defaults to -Jobs 6 (capped at logical cores) and BelowNormal CPU priority for check/clippy
  (Normal priority for rustfmt). Uses sccache automatically when installed (set
  TACHYON_NO_SCCACHE=1 to bypass).
- Uses one shared Cargo target folder (%USERPROFILE%\.cargo-target\tachyon) across worktrees
  and caches the Windows toolchain/SDK probe in .env-cache.json there.
- -AutoFmt runs cargo fmt --all and continues straight into check/clippy in one invocation.
- Records passing check/clippy runs for the current code tree so tools\test.ps1 and
  tools\build-cloud.ps1 can tell when a Rust change has not been checked locally yet.
- Never runs cargo test or cargo build --release (use tools\test.ps1 and tools\build-cloud.ps1).
- -CloudIfBusy: when another check or another cargo holds a lock this one would wait on, runs
  tools\test.ps1 -Only lint without formatting locally. The workflow checks formatting
  and Linux compilation. Its path filter determines whether macOS runs.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -Clippy
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -Clippy -Short
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -AutoFmt -Clippy
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -Fmt
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -Clippy -CloudIfBusy
#>
[CmdletBinding()]
param(
    [switch]$Clippy,
    [switch]$Fmt,
    [switch]$AutoFmt,
    [switch]$FmtCheck,
    [switch]$NoFmt,
    [switch]$Short,
    [switch]$CloudIfBusy,
    [int]$WaitMinutes = 30,
    [int]$Jobs = 6,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'native.ps1')
. (Join-Path $PSScriptRoot 'test-results.ps1')
$repoRoot = Split-Path -Parent $PSScriptRoot
$cefToolchain = ''
$sccachePath = ''

if ($Fmt -and $NoFmt) { throw 'Pass either -Fmt or -NoFmt, not both.' }
if ($AutoFmt -and $NoFmt) { throw 'Pass either -AutoFmt or -NoFmt, not both.' }
if ($AutoFmt -and $Fmt) { throw 'Pass either -AutoFmt or -Fmt, not both.' }
if ($AutoFmt -and $FmtCheck) { throw 'Pass either -AutoFmt or -FmtCheck, not both.' }
if ($FmtCheck -and $NoFmt) { throw 'Pass either -FmtCheck or -NoFmt, not both.' }
if ($Fmt -and $FmtCheck) { throw 'Pass either -Fmt or -FmtCheck, not both.' }

$logicalCores = [Math]::Max(1, [Environment]::ProcessorCount)
$Jobs = [Math]::Max(1, [Math]::Min($logicalCores, $Jobs))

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
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $quoted = $Args | ForEach-Object { if ($_ -match '[\s"]') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ } }
    $psi.Arguments = ($quoted -join ' ')
    if ($SetTarget) {
        $psi.EnvironmentVariables['CARGO_TARGET_DIR'] = $targetDir
        if ($cefToolchain) { $psi.EnvironmentVariables['RUSTUP_TOOLCHAIN'] = $cefToolchain }
        if ($sccachePath -and -not $psi.EnvironmentVariables['RUSTC_WRAPPER'] -and $env:TACHYON_NO_SCCACHE -ne '1') {
            $psi.EnvironmentVariables['RUSTC_WRAPPER'] = $sccachePath
        }
        if ($env:OS -eq 'Windows_NT') {
            Set-CefCheckEnvironment -Variables $psi.EnvironmentVariables -Target $targetDir -Jobs $Jobs
        }
    }
    $proc = [Diagnostics.Process]::Start($psi)
    try { $proc.PriorityClass = $priority } catch {
        # Short commands can finish before the priority assignment.
        if (-not $proc.HasExited) { Write-Warning "Could not set $Name priority to $priority. $_" }
    }
    # Forward both streams explicitly so redirected callers (including Git Bash) always see errors.
    $outTask = $proc.StandardOutput.ReadLineAsync()
    $errTask = $proc.StandardError.ReadLineAsync()
    while ($null -ne $outTask -or $null -ne $errTask) {
        $progressed = $false
        if ($null -ne $outTask -and $outTask.IsCompleted) {
            $line = $outTask.GetAwaiter().GetResult()
            if ($null -eq $line) { $outTask = $null }
            else {
                [Console]::Out.WriteLine($line)
                $outTask = $proc.StandardOutput.ReadLineAsync()
            }
            $progressed = $true
        }
        if ($null -ne $errTask -and $errTask.IsCompleted) {
            $line = $errTask.GetAwaiter().GetResult()
            if ($null -eq $line) { $errTask = $null }
            else {
                [Console]::Error.WriteLine($line)
                $errTask = $proc.StandardError.ReadLineAsync()
            }
            $progressed = $true
        }
        if (-not $progressed) { Start-Sleep -Milliseconds 15 }
    }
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

if ($Fmt -or $AutoFmt) {
    $code = Invoke-CargoStep -Name 'rust fmt' -Args @('fmt', '--all') -NormalPriority
    if ($code -ne 0) { exit $code }
} elseif (-not $NoFmt) {
    $code = Invoke-CargoStep -Name 'rust fmt --check' -Args @('fmt', '--all', '--', '--check') -NormalPriority
    if ($code -ne 0) { exit $code }
}

if ($fmtOnly) { exit 0 }

$envCachePath = Join-Path $targetDir '.env-cache.json'
$holderPath = Join-Path $targetDir '.check-rust-holder.json'

if ($env:OS -eq 'Windows_NT') {
    . (Join-Path $PSScriptRoot 'cef-check.ps1')
    try {
        $rustcCmd = Get-Command rustc -ErrorAction SilentlyContinue
        $rustcPath = if ($rustcCmd) { $rustcCmd.Source } else { Join-Path $env:USERPROFILE '.cargo\bin\rustc.exe' }
        $rustcMtime = if ($rustcPath -and (Test-Path -LiteralPath $rustcPath -PathType Leaf)) {
            (Get-Item -LiteralPath $rustcPath).LastWriteTimeUtc.Ticks
        } else { 0 }
        $targetEnv = if ($env:CARGO_BUILD_TARGET) { $env:CARGO_BUILD_TARGET } else { '' }
        $libEnv = if ($env:LIB) { $env:LIB } else { '' }

        $cacheHit = $false
        if ($rustcMtime -gt 0 -and (Test-Path -LiteralPath $envCachePath -PathType Leaf)) {
            try {
                $cached = [IO.File]::ReadAllText($envCachePath) | ConvertFrom-Json
                $sccacheOk = (-not $cached.sccachePath) -or (Test-Path -LiteralPath $cached.sccachePath -PathType Leaf)
                if ($cached.version -eq 1 -and
                    $cached.rustcPath -ceq $rustcPath -and
                    [long]$cached.rustcMtime -eq $rustcMtime -and
                    $cached.cargoBuildTarget -ceq $targetEnv -and
                    $cached.libEnv -ceq $libEnv -and
                    $cached.kernel32Lib -and (Test-Path -LiteralPath $cached.kernel32Lib -PathType Leaf) -and
                    $cached.ucrtLib -and (Test-Path -LiteralPath $cached.ucrtLib -PathType Leaf) -and
                    $sccacheOk) {
                    $cefToolchain = if ($cached.cefToolchain) { [string]$cached.cefToolchain } else { '' }
                    $sccachePath = if ($cached.sccachePath) { [string]$cached.sccachePath } else { '' }
                    $cacheHit = $true
                }
            } catch {}
        }

        if (-not $cacheHit) {
            $hostLine = & rustc -vV | Where-Object { $_ -like 'host: *' }
            if (-not $hostLine) { throw 'Could not identify the Windows Rust compiler.' }
            $triple = $hostLine.Substring(6).Trim()
            $installed = @()
            if ($triple -notmatch '-windows-msvc$' -and (Get-Command rustup -ErrorAction SilentlyContinue)) {
                $installed = @(& rustup toolchain list | ForEach-Object { ($_ -split '\s+')[0] })
            }
            $cefToolchain = Get-CefRustToolchain $triple $installed
            $target = if ($targetEnv) { $targetEnv } else { $triple }
            if ($targetEnv -and $target -notmatch '-windows-msvc$') {
                throw "CARGO_BUILD_TARGET points to $target. CEF on Windows needs MSVC."
            }
            $arch = if ($target -like 'aarch64-*') { 'arm64' } else { 'x64' }
            $roots = @($env:WindowsSdkDir, $env:UniversalCRTSdkDir, "$([Environment]::GetFolderPath('ProgramFilesX86'))\Windows Kits\10")
            foreach ($key in 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots','HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots') {
                $roots += (Get-ItemProperty -LiteralPath $key -Name KitsRoot10 -ErrorAction SilentlyContinue).KitsRoot10
            }
            $sdkLibs = Find-CefSdkLibPaths $arch $roots $libEnv
            if (-not $sdkLibs) {
                throw "Incomplete Windows SDK for $arch. Missing kernel32.lib or ucrt.lib."
            }
            $sccacheCmd = Get-Command sccache -ErrorAction SilentlyContinue
            $sccachePath = if ($sccacheCmd) { $sccacheCmd.Source } else { '' }
            if ($rustcMtime -gt 0) {
                try {
                    if (-not (Test-Path -LiteralPath $targetDir -PathType Container)) {
                        $null = New-Item -ItemType Directory -Force -Path $targetDir
                    }
                    $payload = [pscustomobject]@{
                        version = 1
                        rustcPath = $rustcPath
                        rustcMtime = $rustcMtime
                        cargoBuildTarget = $targetEnv
                        libEnv = $libEnv
                        cefToolchain = $cefToolchain
                        kernel32Lib = $sdkLibs.Kernel32
                        ucrtLib = $sdkLibs.Ucrt
                        sccachePath = $sccachePath
                    } | ConvertTo-Json -Compress
                    $tmpCache = "$envCachePath.$PID.tmp"
                    [IO.File]::WriteAllText($tmpCache, $payload, [Text.UTF8Encoding]::new($false))
                    Move-Item -LiteralPath $tmpCache -Destination $envCachePath -Force
                } catch {}
            }
        }
        if ($cefToolchain) { Write-Host "Using $cefToolchain for this CEF check." }
    } catch {
        $reason = "$_ Run tools\test.ps1 -Only lint for GitHub lint."
        if ($DryRun) { Write-Warning $reason }
        else { Write-Host $reason -ForegroundColor Red; exit 1 }
    }
} else {
    $sccacheCmd = Get-Command sccache -ErrorAction SilentlyContinue
    if ($sccacheCmd) { $sccachePath = $sccacheCmd.Source }
}

$command = if ($Clippy) { 'clippy' } else { 'check' }
$checkArgs = @($command, '--all-targets', '-j', "$Jobs")
if ($Short) { $checkArgs += '--message-format=short' }
if ($Clippy) { $checkArgs += @('--', '-D', 'warnings') }
$checkStep = @{ Name = "rust $command"; Args = $checkArgs; SetTarget = $true }
if ($DryRun) { exit (Invoke-CargoStep @checkStep) }

$queueDir = Join-Path $targetDir '.check-rust-queue'

function Read-MutexHolder {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    try {
        return [IO.File]::ReadAllText($Path) | ConvertFrom-Json
    } catch {
        return $null
    }
}

function Format-MutexWaitMessage {
    param(
        [string]$Path,
        [int]$Position = 0,
        [int]$Total = 0,
        [double]$ElapsedSeconds = 0
    )
    $meta = @()
    if ($Position -gt 0 -and $Total -gt 0) { $meta += "queue $Position/$Total" }
    if ($ElapsedSeconds -ge 1) { $meta += "waited $(Format-Duration $ElapsedSeconds)" }
    $holder = Read-MutexHolder $Path
    if ($holder -and $holder.pid) {
        $age = ''
        $started = [datetimeoffset]::MinValue
        if ($holder.startedUtc -and [datetimeoffset]::TryParse([string]$holder.startedUtc, [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::RoundtripKind, [ref]$started)) {
            $secs = [Math]::Max(0, ([datetimeoffset]::UtcNow - $started).TotalSeconds)
            $age = ", age $(Format-Duration $secs)"
        }
        $mode = if ($holder.mode) { ", $($holder.mode)" } else { '' }
        $who = "held by PID $($holder.pid)$age$mode"
    } else {
        $who = 'held by another Tachyon Rust check'
    }
    $details = if ($meta.Count) { "$($meta -join ', '); $who" } else { $who }
    return "Waiting for Local\TachyonRustCheck mutex ($details). Pass -CloudIfBusy to lint on GitHub instead."
}

function Get-QueuePosition {
    param([string]$QueueDir, [string]$MyTicketName)
    $live = [Collections.Generic.List[string]]::new()
    foreach ($file in (Get-ChildItem -LiteralPath $QueueDir -Filter '*.ticket' -ErrorAction SilentlyContinue | Sort-Object Name)) {
        if ($file.Name -ceq $MyTicketName) {
            $live.Add($file.Name)
            continue
        }
        $keep = $true
        if ($file.Name -match '^\d+-(\d+)\.ticket$') {
            $otherPid = [int]$Matches[1]
            if (-not (Get-Process -Id $otherPid -ErrorAction SilentlyContinue)) {
                Remove-Item -LiteralPath $file.FullName -Force -ErrorAction SilentlyContinue
                $keep = $false
            }
        }
        if ($keep) { $live.Add($file.Name) }
    }
    $idx = $live.IndexOf($MyTicketName)
    $pos = if ($idx -ge 0) { $idx + 1 } else { 1 }
    return [pscustomobject]@{ Position = $pos; Total = [Math]::Max(1, $live.Count) }
}

$mutex = [Threading.Mutex]::new($false, 'Local\TachyonRustCheck')
$acquired = $false
$ticketPath = ''
try {
    try {
        $acquired = $mutex.WaitOne(0)
    } catch [Threading.AbandonedMutexException] {
        $acquired = $true
    }
    if (-not $acquired) {
        if (-not (Test-Path -LiteralPath $queueDir -PathType Container)) {
            $null = New-Item -ItemType Directory -Force -Path $queueDir
        }
        $ticketName = '{0:D20}-{1}.ticket' -f [DateTime]::UtcNow.Ticks, $PID
        $ticketPath = Join-Path $queueDir $ticketName
        [IO.File]::WriteAllText($ticketPath, "$PID", [Text.UTF8Encoding]::new($false))
        $waitSw = [Diagnostics.Stopwatch]::StartNew()
        $lastHolderPid = -1
        $lastPos = -1
        $lastTotal = -1
        $lastPrint = -30.0
        while (-not $acquired) {
            if ($WaitMinutes -gt 0 -and $waitSw.Elapsed.TotalMinutes -ge $WaitMinutes) { break }
            $q = Get-QueuePosition -QueueDir $queueDir -MyTicketName $ticketName
            $holder = Read-MutexHolder $holderPath
            $holderPid = if ($holder -and $holder.pid) { [int]$holder.pid } else { 0 }
            $elapsed = $waitSw.Elapsed.TotalSeconds
            if ($holderPid -ne $lastHolderPid -or $q.Position -ne $lastPos -or $q.Total -ne $lastTotal -or ($elapsed - $lastPrint) -ge 30) {
                Write-Host (Format-MutexWaitMessage $holderPath -Position $q.Position -Total $q.Total -ElapsedSeconds $elapsed) -ForegroundColor Yellow
                $lastHolderPid = $holderPid
                $lastPos = $q.Position
                $lastTotal = $q.Total
                $lastPrint = $elapsed
            }
            if ($q.Position -le 1) {
                try {
                    $acquired = $mutex.WaitOne(1500)
                } catch [Threading.AbandonedMutexException] {
                    $acquired = $true
                }
            } else {
                Start-Sleep -Milliseconds 1000
            }
        }
    }
    if (-not $acquired) {
        Write-Host "Timed out after $WaitMinutes min waiting for another Tachyon Rust check to finish. Pass -WaitMinutes 0 to wait indefinitely or -CloudIfBusy to lint on GitHub." -ForegroundColor Red
        exit 1
    }
    if ($ticketPath -and (Test-Path -LiteralPath $ticketPath -PathType Leaf)) {
        Remove-Item -LiteralPath $ticketPath -Force -ErrorAction SilentlyContinue
        $ticketPath = ''
    }
    try {
        if (-not (Test-Path -LiteralPath $targetDir -PathType Container)) {
            $null = New-Item -ItemType Directory -Force -Path $targetDir
        }
        $holderInfo = [pscustomobject]@{
            pid = $PID
            startedUtc = [datetimeoffset]::UtcNow.ToString('o')
            mode = $checkStep.Name
            repo = $repoRoot
        } | ConvertTo-Json -Compress
        [IO.File]::WriteAllText($holderPath, $holderInfo, [Text.UTF8Encoding]::new($false))
    } catch {}
    $before = $null
    try { $before = Get-CodeTreeHash -RepoRoot $repoRoot }
    catch { Write-Host "Could not identify source before checking: $_" -ForegroundColor Yellow }
    $code = Invoke-CargoStep @checkStep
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
    if ($ticketPath -and (Test-Path -LiteralPath $ticketPath -PathType Leaf)) {
        Remove-Item -LiteralPath $ticketPath -Force -ErrorAction SilentlyContinue
    }
    if ($acquired) {
        try {
            if (Test-Path -LiteralPath $holderPath -PathType Leaf) {
                $existing = [IO.File]::ReadAllText($holderPath) | ConvertFrom-Json
                if ([int]$existing.pid -eq $PID) { Remove-Item -LiteralPath $holderPath -Force -ErrorAction SilentlyContinue }
            }
        } catch {}
        try { $mutex.ReleaseMutex() } catch {}
    }
    $mutex.Dispose()
}
