<#
.SYNOPSIS
Builds an optimized release tachyon.exe on GitHub's Windows runner and downloads it into dist\cloud\.

.DESCRIPTION
Never runs cargo build --release locally. Dispatches .github\workflows\build.yml on GitHub Actions,
waits for completion (or returns immediately with -NoWait), prints the size lines of the build,
downloads the tachyon-windows-x64 artifact into dist\cloud\, and verifies SHA256SUMS.txt.

-RunId picks up a run dispatched earlier and waits for it too; add -NoWait to only look.
-NoDownload reports whether the build passed and leaves dist\cloud\ alone (the release is about
400 MiB unpacked). -Symbols also downloads the debug symbols into dist\cloud-symbols\.

Exit codes: 0 passed, 1 failed, 2 still running, 3 cancelled.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -Ref main -NoWait
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -Ref main -AgentBenchmark
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -Ref main -NotifyBenchmark
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -Ref main -FrameBenchmark
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -RunId 1234567890
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -Ref t3/my-branch -NoDownload
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -RunId 1234567890 -Symbols
#>
[CmdletBinding()]
param(
    [string]$Ref = 'main',
    [string]$RunId = '',
    [switch]$Desktop,
    [switch]$Benchmark,
    # Measure only the repeated-read workload and wake latency after the packaged smoke check.
    [switch]$AgentBenchmark,
    # Measure what keeping a site that may notify running in the background costs.
    [switch]$NotifyBenchmark,
    # Measure CPU on an animated page at 240 Hz and at each frame rate limit.
    [switch]$FrameBenchmark,
    [switch]$NoWait,
    [switch]$NoDownload,
    [switch]$Symbols
)

$ErrorActionPreference = 'Stop'
if ($Benchmark -and $AgentBenchmark) { throw 'Choose -Benchmark for the full run or -AgentBenchmark for repeated reads.' }
if ($NoDownload -and $Symbols) { throw 'Pass either -NoDownload or -Symbols, not both.' }
. (Join-Path $PSScriptRoot 'native.ps1')
. (Join-Path $PSScriptRoot 'test-results.ps1')
$repoRoot = Split-Path -Parent $PSScriptRoot
$workflow = 'build.yml'

foreach ($tool in @('git', 'gh')) {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
        Write-Host "$tool is not installed or not on PATH." -ForegroundColor Red
        exit 1
    }
}

$url = "$(Invoke-Native git @('-C', $repoRoot, 'remote', 'get-url', 'origin'))".Trim()
if ($url -notmatch 'github\.com[:/]([^/]+/[^/.]+?)(?:\.git)?$') {
    throw "Could not parse GitHub owner/repo from origin URL: $url"
}
$repo = $Matches[1]

function Get-BuildJobs([string]$Id) {
    @(Get-CloudJobs -Repo $repo -RunId $Id)
}

# Waits for the run, saying once a minute which step each job is on, backing off with jitter
# when only queued jobs remain and waiting on GitHub rate limits.
function Wait-CloudBuild([string]$Id) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $lastMinute = -1
    $errors = 0
    $rateLimitHits = 0
    $lastJobs = @()
    while ($true) {
        $json = Invoke-Native gh @('run', 'view', $Id, '--repo', $repo, '--json', 'status,url')
        if ($LASTEXITCODE -ne 0 -or !$json) {
            $errText = $script:NativeStderr
            if (Test-GitHubRateLimit $errText) {
                $rateLimitHits++
                $info = Get-GitHubRateLimitStatus -Stderr $errText
                $wait = Get-RateLimitWaitSeconds -Info $info -Attempt $rateLimitHits -MaxWaitSeconds 3600
                if ($null -eq $wait) {
                    throw (Format-RateLimitMessage -Info $info -Action "polling build $Id" -WaitSeconds 0)
                }
                Write-Host (Format-RateLimitMessage -Info $info -Action "polling build $Id" -WaitSeconds $wait) -ForegroundColor Yellow
                Start-Sleep -Seconds $wait
                continue
            }
            if ($lastMinute -lt 0 -and -not (Test-TransientGitHubError $errText)) {
                throw "Could not query build $Id : $errText"
            }
            $errors++
            if ($errors -eq 1 -or $errors % 4 -eq 0) {
                Write-Host "  Still cannot query build $Id : $errText" -ForegroundColor Yellow
            }
            $sleep = Get-CloudPollInterval -ElapsedMinutes $sw.Elapsed.TotalMinutes -BaseSeconds ([Math]::Min(60, 20 * [Math]::Pow(2, [Math]::Min(2, $errors - 1))))
            Start-Sleep -Seconds $sleep
            continue
        }
        $errors = 0
        $rateLimitHits = 0
        $meta = ($json -join "`n") | ConvertFrom-Json
        if ($meta.status -eq 'completed') { return }
        $min = [int][Math]::Floor($sw.Elapsed.TotalMinutes)
        $sleep = Get-CloudPollInterval -Jobs $lastJobs -ElapsedMinutes $sw.Elapsed.TotalMinutes -BaseSeconds 30
        if ($min -gt $lastMinute) {
            $lastMinute = $min
            $fetched = @(Get-BuildJobs $Id)
            if ($fetched.Count -gt 0) {
                $lastJobs = $fetched
                $sleep = Get-CloudPollInterval -Jobs $lastJobs -ElapsedMinutes $sw.Elapsed.TotalMinutes -BaseSeconds 30
            } elseif ($script:LastCloudRateLimit) {
                $info = Get-GitHubRateLimitStatus -Stderr $script:LastCloudError
                $wait = Get-RateLimitWaitSeconds -Info $info -Attempt 1 -MaxWaitSeconds 3600
                if ($null -ne $wait) {
                    Write-Host (Format-RateLimitMessage -Info $info -Action "reading jobs for build $Id" -WaitSeconds $wait) -ForegroundColor Yellow
                    Start-Sleep -Seconds $wait
                    continue
                }
            }
            $now = [datetimeoffset]::UtcNow
            $state = @($lastJobs | ForEach-Object {
                $step = $_.steps | Where-Object { $_.status -eq 'in_progress' } | Select-Object -First 1
                if ($step) { "$($_.name): $($step.name)" }
                elseif ($_.status -eq 'completed') { "$($_.name) $($_.conclusion)" }
                else {
                    $label = "$($_.name) $($_.status)"
                    $created = [datetimeoffset]::MinValue
                    if ($_.created_at -and [datetimeoffset]::TryParse([string]$_.created_at, [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::RoundtripKind, [ref]$created)) {
                        $mins = [int][Math]::Floor([Math]::Max(0, ($now - $created).TotalSeconds) / 60)
                        if ($mins -ge 1) { $label = "$label (${mins}m)" }
                    }
                    $label
                }
            }) -join '; '
            if (-not $state) { $state = "status=$($meta.status)" }
            $nextNote = if ($sleep -ge 45) { ", next check in ${sleep}s" } else { '' }
            Write-Host ("  [{0}m] {1}{2} ({3})" -f $min, $state, $nextNote, $meta.url)
        }
        Start-Sleep -Seconds $sleep
    }
}

# GitHub serves a job's log only once the job has ended.
function Show-BuildSizes([object[]]$Jobs) {
    foreach ($job in $Jobs) {
        if (-not $job -or $job.name -ne 'windows' -or $job.status -ne 'completed') { continue }
        $logRes = Invoke-GitHubNative -Action "reading build log for $($job.name)" -MaxAttempts 2 -Arguments @('api', "repos/$repo/actions/jobs/$($job.id)/logs")
        if ($logRes.ExitCode -ne 0) {
            if ($logRes.RateLimitMessage) { Write-Host $logRes.RateLimitMessage -ForegroundColor Yellow }
            else { Write-Host "Could not read the build log for sizes: $($logRes.Stderr)" -ForegroundColor Yellow }
            continue
        }
        $log = @($logRes.Output)
        # The digit after each name keeps out the log's echo of the script that prints the line.
        $log | Select-String -Pattern '(Built tachyon\.exe \(\d|tachyon\.dll is \d|tachyon\.pdb \d|Size against v\d).*' |
            ForEach-Object { Write-Host $_.Matches[0].Value }
    }
}

function Receive-CloudBuild([string]$Id) {
    if (-not $NoWait) { Wait-CloudBuild $Id }
    $metaRes = Invoke-GitHubNative -Action "reading build $Id" -Arguments @('run', 'view', $Id, '--repo', $repo, '--json', 'status,conclusion,url')
    if ($metaRes.ExitCode -ne 0 -or -not $metaRes.Output) {
        if ($metaRes.RateLimitMessage) { Write-Host $metaRes.RateLimitMessage -ForegroundColor Red }
        else { Write-Host "Could not query run $Id : $($metaRes.Stderr)" -ForegroundColor Red }
        exit 1
    }
    $meta = ($metaRes.Output -join "`n") | ConvertFrom-Json
    if ($meta.status -ne 'completed') {
        Write-Host "Build run $Id is still $($meta.status): $($meta.url)"
        exit 2
    }
    $jobs = @(Get-BuildJobs $Id)
    Show-BuildSizes $jobs
    if ($meta.conclusion -ne 'success') {
        $cancelled = $meta.conclusion -eq 'cancelled'
        if ($cancelled) { Write-Host "Cloud build was cancelled: $($meta.url)" -ForegroundColor Yellow }
        else { Write-Host "Cloud build FAILED ($($meta.conclusion)): $($meta.url)" -ForegroundColor Red }
        foreach ($job in $jobs) {
            if (-not $job -or $job.conclusion -in 'success', 'skipped', 'neutral') { continue }
            $step = $job.steps | Where-Object { $_.conclusion -in 'failure', 'cancelled' } | Select-Object -First 1
            $where = if ($step) { " in step '$($step.name)'" } elseif (-not $job.runner_name) { ', no runner ever took it' } else { '' }
            Write-Host "  $($job.name) $($job.conclusion)$where"
        }
        if ($cancelled) { exit 3 }
        exit 1
    }
    if ($NoDownload) {
        Write-Host "Cloud build PASSED, nothing downloaded: $($meta.url)" -ForegroundColor Green
        exit 0
    }

    $outDir = Join-Path $repoRoot 'dist\cloud'
    if (Test-Path -LiteralPath $outDir) { Remove-Item -LiteralPath $outDir -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null

    $dlRes = Invoke-GitHubNative -Action "downloading build artifact from run $Id" -MaxAttempts 3 -Arguments @(
        'run', 'download', $Id, '--repo', $repo, '--name', 'tachyon-windows-x64', '--dir', $outDir
    )
    if ($dlRes.ExitCode -ne 0) {
        if ($dlRes.RateLimitMessage) { Write-Host $dlRes.RateLimitMessage -ForegroundColor Red }
        else { Write-Host "Failed to download build artifact from run $Id : $($dlRes.Stderr)" -ForegroundColor Red }
        exit 1
    }

    $exe = Get-ChildItem -LiteralPath $outDir -Recurse -Filter 'tachyon.exe' | Select-Object -First 1
    if (-not $exe) {
        Write-Host "Artifact downloaded to $outDir, but tachyon.exe was not found." -ForegroundColor Red
        exit 1
    }

    & (Join-Path $PSScriptRoot 'verify-bundle.ps1') -Directory $exe.DirectoryName
    $mb = ((Get-ChildItem -LiteralPath $exe.DirectoryName -Recurse -File | Measure-Object Length -Sum).Sum / 1MB)
    Write-Host ("Cloud release ready: {0} ({1:N1} MiB including Chromium)" -f $exe.FullName, $mb) -ForegroundColor Green
    if ($Symbols) {
        $symbolDir = Join-Path $repoRoot 'dist\cloud-symbols'
        if (Test-Path -LiteralPath $symbolDir) { Remove-Item -LiteralPath $symbolDir -Recurse -Force }
        $symRes = Invoke-GitHubNative -Action "downloading symbols from run $Id" -MaxAttempts 3 -Arguments @(
            'run', 'download', $Id, '--repo', $repo, '--name', 'tachyon-windows-x64-symbols', '--dir', $symbolDir
        )
        if ($symRes.ExitCode -ne 0) {
            if ($symRes.RateLimitMessage) { Write-Host $symRes.RateLimitMessage -ForegroundColor Red }
            else { Write-Host "Failed to download the symbols of run $Id : $($symRes.Stderr)" -ForegroundColor Red }
            exit 1
        }
        Write-Host "Debug symbols ready in $symbolDir"
    }
    exit 0
}

if ($RunId) {
    Receive-CloudBuild -Id $RunId
}

$refCommit = "$(Invoke-Native git @('-C', $repoRoot, 'rev-parse', '--verify', '--quiet', "$Ref^{commit}"))".Trim()
if ($LASTEXITCODE -eq 0 -and $refCommit) {
    $refTree = "$(Invoke-Native git @('-C', $repoRoot, 'rev-parse', '--verify', '--quiet', "$refCommit^{tree}"))".Trim()
    if ($LASTEXITCODE -eq 0 -and $refTree) {
        Show-MissingRustCheckWarning -RepoRoot $repoRoot -Commit $refCommit -Tree $refTree
    }
}

$runKey = "build-" + (Get-Date -Format 'yyyyMMdd-HHmmss') + "-" + ([Guid]::NewGuid().ToString('N').Substring(0, 6))
$dispatch = @('workflow', 'run', $workflow, '--repo', $repo, '--ref', $Ref, '-f', "run_key=$runKey")
if ($Desktop) { $dispatch += @('-f', 'desktop=true') }
if ($Benchmark) { $dispatch += @('-f', 'benchmark=true') }
if ($AgentBenchmark) { $dispatch += @('-f', 'agent_benchmark=true') }
if ($NotifyBenchmark) { $dispatch += @('-f', 'notify_benchmark=true') }
if ($FrameBenchmark) { $dispatch += @('-f', 'frame_benchmark=true') }
$dispatchRes = Invoke-GitHubNative -Action "dispatching $workflow on $Ref" -MaxAttempts 5 -MaxRateLimitWaitSeconds 1200 -Arguments $dispatch -BeforeRetry {
    $check = Find-RunIdByKey -Repo $repo -Workflow $workflow -RunKey $runKey -Limit 10 -MaxAttempts 2
    if ($check.RunId) { return $check }
    return $null
}
if ($dispatchRes.ExitCode -ne 0) {
    if ($dispatchRes.RateLimitMessage) { Write-Host $dispatchRes.RateLimitMessage -ForegroundColor Red }
    else { Write-Host "Failed to dispatch $workflow on ref $Ref : $($dispatchRes.Stderr)" -ForegroundColor Red }
    exit 1
}

$found = if ($dispatchRes.Recovered) {
    $dispatchRes.Recovered
} else {
    Find-RunIdByKey -Repo $repo -Workflow $workflow -RunKey $runKey -Limit 10 -MaxAttempts 12
}
$foundId = $found.RunId
$foundUrl = $found.Url

if (-not $foundId) {
    Write-Host 'Build workflow dispatched, but could not find run ID yet.' -ForegroundColor Yellow
    if ($found.RateLimitMessage) { Write-Host $found.RateLimitMessage -ForegroundColor Yellow }
    elseif ($found.Stderr) { Write-Host "Last lookup error: $($found.Stderr)" -ForegroundColor Yellow }
    exit 1
}

Write-Host "Dispatched cloud build $foundId on $Ref : $foundUrl"
if ($NoWait) {
    Write-Host "Wait for it with: powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -RunId $foundId"
    exit 0
}

Receive-CloudBuild -Id $foundId
