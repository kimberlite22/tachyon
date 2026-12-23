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
    [switch]$NoWait,
    [switch]$NoDownload,
    [switch]$Symbols
)

$ErrorActionPreference = 'Stop'
if ($Benchmark -and $AgentBenchmark) { throw 'Choose -Benchmark for the full run or -AgentBenchmark for repeated reads.' }
if ($NoDownload -and $Symbols) { throw 'Pass either -NoDownload or -Symbols, not both.' }
. (Join-Path $PSScriptRoot 'native.ps1')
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
    $json = Invoke-Native gh @('api', "repos/$repo/actions/runs/$Id/jobs?per_page=100")
    if ($LASTEXITCODE -ne 0) { return }
    ($json | ConvertFrom-Json).jobs
}

# Waits for the run, saying once a minute which step each job is on.
function Wait-CloudBuild([string]$Id) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $lastMinute = -1
    while ($true) {
        $json = Invoke-Native gh @('run', 'view', $Id, '--repo', $repo, '--json', 'status,url')
        if ($lastMinute -lt 0 -and ($LASTEXITCODE -ne 0 -or !$json)) {
            throw "Could not query build $Id : $script:NativeStderr"
        }
        if ($LASTEXITCODE -eq 0 -and $json) {
            $meta = $json | ConvertFrom-Json
            if ($meta.status -eq 'completed') { return }
            $min = [int][Math]::Floor($sw.Elapsed.TotalMinutes)
            if ($min -gt $lastMinute) {
                $lastMinute = $min
                $state = @(Get-BuildJobs $Id | ForEach-Object {
                    $step = $_.steps | Where-Object { $_.status -eq 'in_progress' } | Select-Object -First 1
                    if ($step) { "$($_.name): $($step.name)" } elseif ($_.status -eq 'completed') { "$($_.name) $($_.conclusion)" } else { "$($_.name) $($_.status)" }
                }) -join '; '
                if (-not $state) { $state = "status=$($meta.status)" }
                Write-Host ("  [{0}m] {1} ({2})" -f $min, $state, $meta.url)
            }
        }
        Start-Sleep -Seconds 20
    }
}

# GitHub serves a job's log only once the job has ended.
function Show-BuildSizes([object[]]$Jobs) {
    foreach ($job in $Jobs) {
        if (-not $job -or $job.name -ne 'windows' -or $job.status -ne 'completed') { continue }
        $log = @(Invoke-Native gh @('api', "repos/$repo/actions/jobs/$($job.id)/logs"))
        if ($LASTEXITCODE -ne 0) {
            Write-Host "Could not read the build log for sizes: $script:NativeStderr" -ForegroundColor Yellow
            continue
        }
        # The digit after each name keeps out the log's echo of the script that prints the line.
        $log | Select-String -Pattern '(Built tachyon\.exe \(\d|tachyon\.dll is \d|tachyon\.pdb \d|Size against v\d).*' |
            ForEach-Object { Write-Host $_.Matches[0].Value }
    }
}

function Receive-CloudBuild([string]$Id) {
    if (-not $NoWait) { Wait-CloudBuild $Id }
    $json = Invoke-Native gh @('run', 'view', $Id, '--repo', $repo, '--json', 'status,conclusion,url')
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Could not query run $Id : $script:NativeStderr" -ForegroundColor Red
        exit 1
    }
    $meta = $json | ConvertFrom-Json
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

    & gh run download $Id --repo $repo --name tachyon-windows-x64 --dir $outDir
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Failed to download build artifact from run $Id." -ForegroundColor Red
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
        & gh run download $Id --repo $repo --name tachyon-windows-x64-symbols --dir $symbolDir
        if ($LASTEXITCODE -ne 0) {
            Write-Host "Failed to download the symbols of run $Id." -ForegroundColor Red
            exit 1
        }
        Write-Host "Debug symbols ready in $symbolDir"
    }
    exit 0
}

if ($RunId) {
    Receive-CloudBuild -Id $RunId
}

$runKey = "build-" + (Get-Date -Format 'yyyyMMdd-HHmmss') + "-" + ([Guid]::NewGuid().ToString('N').Substring(0, 6))
$dispatch = @('workflow', 'run', $workflow, '--repo', $repo, '--ref', $Ref, '-f', "run_key=$runKey")
if ($Desktop) { $dispatch += @('-f', 'desktop=true') }
if ($Benchmark) { $dispatch += @('-f', 'benchmark=true') }
if ($AgentBenchmark) { $dispatch += @('-f', 'agent_benchmark=true') }
if ($NotifyBenchmark) { $dispatch += @('-f', 'notify_benchmark=true') }
& gh @dispatch
if ($LASTEXITCODE -ne 0) {
    Write-Host "Failed to dispatch $workflow on ref $Ref." -ForegroundColor Red
    exit 1
}

$foundId = ''
$foundUrl = ''
for ($attempt = 0; $attempt -lt 20; $attempt++) {
    Start-Sleep -Seconds 3
    $listJson = Invoke-Native gh @('run', 'list', '--repo', $repo, '--workflow', $workflow, '--limit', '10', '--json', 'databaseId,displayTitle,url')
    if ($LASTEXITCODE -eq 0 -and $listJson) {
        $runs = $listJson | ConvertFrom-Json
        $match = $runs | Where-Object { $_.displayTitle -eq $runKey } | Select-Object -First 1
        if ($match) {
            $foundId = "$($match.databaseId)"
            $foundUrl = "$($match.url)"
            break
        }
    }
}

if (-not $foundId) {
    Write-Host 'Build workflow dispatched, but could not find run ID yet.' -ForegroundColor Yellow
    exit 1
}

Write-Host "Dispatched cloud build $foundId on $Ref : $foundUrl"
if ($NoWait) {
    Write-Host "Wait for it with: powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -RunId $foundId"
    exit 0
}

Receive-CloudBuild -Id $foundId
