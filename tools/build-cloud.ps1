<#
.SYNOPSIS
Builds an optimized release tachyon.exe on GitHub's Windows runner and downloads it into dist\cloud\.

.DESCRIPTION
Never runs cargo build --release locally. Dispatches .github\workflows\build.yml on GitHub Actions,
waits for completion (or returns immediately with -NoWait), downloads the tachyon-windows-x64
artifact into dist\cloud\, and verifies SHA256SUMS.txt.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -Ref main -NoWait
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -Ref main -AgentBenchmark
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -Ref main -NotifyBenchmark
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -RunId 1234567890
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
    [switch]$NoWait
)

$ErrorActionPreference = 'Stop'
if ($Benchmark -and $AgentBenchmark) { throw 'Choose -Benchmark for the full run or -AgentBenchmark for repeated reads.' }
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

function Receive-CloudBuild([string]$Id) {
    $meta = (& gh run view $Id --repo $repo --json status,conclusion,url | ConvertFrom-Json)
    if ($meta.status -ne 'completed') {
        Write-Host "Build run $Id is still $($meta.status): $($meta.url)"
        exit 2
    }
    if ($meta.conclusion -ne 'success') {
        Write-Host "Cloud build FAILED ($($meta.conclusion)): $($meta.url)" -ForegroundColor Red
        exit 1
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
    Write-Host "Fetch later with: powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1 -RunId $foundId"
    exit 0
}

$sw = [Diagnostics.Stopwatch]::StartNew()
$lastMinute = -1
while ($true) {
    Start-Sleep -Seconds 20
    $st = (& gh run view $foundId --repo $repo --json status | ConvertFrom-Json).status
    if ($st -eq 'completed') { break }
    $min = [int][Math]::Floor($sw.Elapsed.TotalMinutes)
    if ($min -gt $lastMinute) {
        $lastMinute = $min
        Write-Host ("  [{0}m] status={1} ({2})" -f $min, $st, $foundUrl)
    }
}

Receive-CloudBuild -Id $foundId
