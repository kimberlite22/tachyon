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

$repo = Get-OriginRepo $repoRoot

# GitHub serves a job's log only once the job has ended.
function Show-BuildSizes([object[]]$Jobs) {
    foreach ($job in $Jobs) {
        if (-not $job -or $job.name -ne 'windows' -or $job.status -ne 'completed') { continue }
        $logRes = Invoke-GitHubNative -Action "reading build log for $($job.name)" -MaxAttempts 2 -Arguments @('api', "repos/$repo/actions/jobs/$($job.databaseId)/logs")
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

function Receive-BuildArtifact([string]$Id, [string]$Name, [string]$Destination) {
    if (Test-Path -LiteralPath $Destination) { Remove-Item -LiteralPath $Destination -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $Destination | Out-Null
    $result = Invoke-GitHubNative -Action "downloading $Name from run $Id" -MaxAttempts 3 -Arguments @(
        'run', 'download', $Id, '--repo', $repo, '--name', $Name, '--dir', $Destination
    )
    if ($result.ExitCode -ne 0) {
        if ($result.RateLimitMessage) { Write-Host $result.RateLimitMessage -ForegroundColor Red }
        else { Write-Host "Failed to download $Name from run $Id : $($result.Stderr)" -ForegroundColor Red }
        exit 1
    }
}

function Receive-CloudBuild([string]$Id) {
    if ($NoWait) {
        $meta = Get-CloudRunState $repo $Id -Retry
    } else {
        $meta = Wait-CloudRun -Repo $repo -RunId $Id -ShowQueueAge
    }
    if ($meta.status -ne 'completed') {
        Write-Host "Build run $Id is still $($meta.status): $($meta.url)"
        exit 2
    }
    $jobs = @($meta.jobs)
    Show-BuildSizes $jobs
    if ($meta.conclusion -ne 'success') {
        $cancelled = $meta.conclusion -eq 'cancelled'
        if ($cancelled) { Write-Host "Cloud build was cancelled: $($meta.url)" -ForegroundColor Yellow }
        else { Write-Host "Cloud build FAILED ($($meta.conclusion)): $($meta.url)" -ForegroundColor Red }
        Show-FailedJobs (Get-JobDiagnostics -Repo $repo -Jobs $jobs)
        if ($cancelled) { exit 3 }
        exit 1
    }
    if ($NoDownload) {
        Write-Host "Cloud build PASSED, nothing downloaded: $($meta.url)" -ForegroundColor Green
        exit 0
    }

    $outDir = Join-Path $repoRoot 'dist\cloud'
    Receive-BuildArtifact $Id 'tachyon-windows-x64' $outDir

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
        Receive-BuildArtifact $Id 'tachyon-windows-x64-symbols' $symbolDir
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

$runKey = New-RunKey 'build-'
$fields = @()
if ($Desktop) { $fields += 'desktop=true' }
if ($Benchmark) { $fields += 'benchmark=true' }
if ($AgentBenchmark) { $fields += 'agent_benchmark=true' }
if ($NotifyBenchmark) { $fields += 'notify_benchmark=true' }
if ($FrameBenchmark) { $fields += 'frame_benchmark=true' }
$found = Start-CloudWorkflow -Repo $repo -Workflow $workflow -Ref $Ref -RunKey $runKey -Inputs $fields
if (!$found) { exit 1 }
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
