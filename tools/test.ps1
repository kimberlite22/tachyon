<#
.SYNOPSIS
Runs Tachyon test and lint suites on GitHub's Windows, Linux and macOS runners.

.DESCRIPTION
Never runs cargo test locally on your PC. Instead:
1. Creates a snapshot commit of HEAD + tracked edits + untracked code files without modifying
   your branch, index, or working tree.
2. Pushes that commit to a throwaway branch test-run/<id> on origin.
3. Dispatches .github\workflows\tests.yml via gh.
4. Waits (or returns immediately with -NoWait), prints PASS/FAIL + wall times from summary.txt,
   and deletes the throwaway test-run/<id> branch.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\test.ps1
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -Only lint
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -NoWait
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -CheckRun 1234567890
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -MatchHead
#>
[CmdletBinding()]
param(
    [string[]]$Only = @('lint', 'test'),
    [switch]$NoCache,
    [switch]$NoWait,
    [string]$CheckRun = '',
    # Look up a complete successful run for the clean current commit and identical checked-out files.
    [switch]$MatchHead,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'native.ps1')
. (Join-Path $PSScriptRoot 'test-results.ps1')
$repoRoot = Split-Path -Parent $PSScriptRoot
$workflow = 'tests.yml'
$branchPrefix = 'test-run/'

function Require-Tool([string]$Name) {
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
        Write-Host "$Name is not installed or not on PATH." -ForegroundColor Red
        exit 1
    }
}

Require-Tool 'git'
Require-Tool 'gh'

function Get-OriginRepo {
    $url = Invoke-Native git @('-C', $repoRoot, 'remote', 'get-url', 'origin')
    if ($LASTEXITCODE -ne 0 -or -not $url) {
        throw 'Git remote "origin" is not configured.'
    }
    $u = $url.Trim()
    if ($u -match 'github\.com[:/]([^/]+/[^/.]+?)(?:\.git)?$') {
        return $Matches[1]
    }
    throw "Could not parse GitHub owner/repo from origin URL: $u"
}

function Remove-RemoteBranch([string]$Branch) {
    if ([string]::IsNullOrWhiteSpace($Branch)) { return }
    if (-not $Branch.StartsWith($branchPrefix)) { throw "Unexpected snapshot branch: $Branch" }
    Invoke-Native git @('-C', $repoRoot, 'push', 'origin', '--delete', $Branch) | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Could not delete the throwaway branch $Branch : $script:NativeStderr" -ForegroundColor Yellow
    }
}

function Show-RunResult {
    param(
        [Parameter(Mandatory)][string]$RunId,
        [Parameter(Mandatory)][string]$Repo
    )
    $metaJson = Invoke-Native gh @('run', 'view', $RunId, '--repo', $Repo, '--json', 'status,conclusion,headBranch,headSha,url,number')
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Could not query run $RunId : $script:NativeStderr" -ForegroundColor Red
        exit 1
    }
    $meta = $metaJson | ConvertFrom-Json
    if ($meta.status -ne 'completed') {
        Write-Host "Run $RunId is still $($meta.status): $($meta.url)"
        exit 2
    }

    $tmpDir = Join-Path ([IO.Path]::GetTempPath()) ("tachyon-test-" + $RunId)
    if (Test-Path -LiteralPath $tmpDir) { Remove-Item -LiteralPath $tmpDir -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
    Invoke-Native gh @('run', 'download', $RunId, '--repo', $Repo, '--name', 'test-report', '--dir', $tmpDir) | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Could not download the report of run $RunId : $script:NativeStderr" -ForegroundColor Yellow
    }

    $summary = ''
    $sourcePath = Join-Path $tmpDir 'source.json'
    if (Test-Path -LiteralPath $sourcePath -PathType Leaf) {
        $source = [IO.File]::ReadAllText($sourcePath) | ConvertFrom-Json
        Write-Host "Tested commit $($source.commit), tree $($source.tree)"
        if ($source.base) { Write-Host "Merge preview base $($source.base)" }
    }
    $summaryPath = Join-Path $tmpDir 'summary.txt'
    if (Test-Path -LiteralPath $summaryPath) {
        $summary = [IO.File]::ReadAllText($summaryPath).Trim()
        if ($summary) { Write-Host $summary }
    }

    if ($meta.conclusion -ne 'success') {
        Write-Host "Cloud run FAILED ($($meta.conclusion)) at $($meta.headSha): $($meta.url)" -ForegroundColor Red
        Show-FailedJobs -Repo $Repo -RunId $RunId
        Show-MainTestBaseline -Repo $Repo -FailedNumber $meta.number -Report $tmpDir
        foreach ($logFile in (Get-ChildItem -LiteralPath $tmpDir -Filter '*.log' -ErrorAction SilentlyContinue)) {
            if (Test-PassingLog -Summary $summary -BaseName $logFile.BaseName) { continue }
            Write-Host "--- $($logFile.Name) (tail) ---" -ForegroundColor Yellow
            Get-Content -LiteralPath $logFile.FullName -Tail 40 | ForEach-Object { Write-Host $_ }
        }
    } else {
        Write-Host "Cloud run PASSED: $($meta.url)" -ForegroundColor Green
    }

    if ($meta.headBranch -and $meta.headBranch.StartsWith($branchPrefix)) {
        Remove-RemoteBranch $meta.headBranch
    }
    try { Remove-Item -LiteralPath $tmpDir -Recurse -Force } catch {}
    if ($meta.conclusion -eq 'success') { exit 0 } else { exit 1 }
}

$repo = Get-OriginRepo

if ($MatchHead) {
    if ($CheckRun -or $NoWait -or $NoCache -or $DryRun -or $PSBoundParameters.ContainsKey('Only')) {
        throw 'Use -MatchHead alone.'
    }
    $dirty = & git -C $repoRoot status --porcelain
    if ($LASTEXITCODE -or $dirty) { throw 'Matching a run requires a clean checkout.' }
    $head = & git -C $repoRoot rev-parse HEAD
    $tree = & git -C $repoRoot rev-parse 'HEAD^{tree}'
    if ($LASTEXITCODE -or !$head -or !$tree) { throw 'Cannot identify HEAD.' }
    $match = Find-CompleteSourcePass $repo $head $tree
    if (!$match) {
        Write-Host "No verified full pass found for $head. Run tools\test.ps1 to dispatch tests."
        exit 2
    }
    $dirty = & git -C $repoRoot status --porcelain
    if ($LASTEXITCODE -or $dirty -or (& git -C $repoRoot rev-parse HEAD) -cne $head) {
        throw 'The checkout changed during verification.'
    }
    Write-Host "Verified the full Windows, Linux and macOS checks for $head, tree $tree"
    Write-Host "Tested commit $($match.Commit) in $($match.Url)"
    if ($match.Base) { Write-Host "Merge preview base $($match.Base)" }
    exit 0
}

if ($CheckRun) {
    Show-RunResult -RunId $CheckRun -Repo $repo
}

$Only = @($Only | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim().ToLowerInvariant() } | Where-Object { $_ } | Select-Object -Unique)
$valid = @('lint', 'test')
$bad = @($Only | Where-Object { $_ -notin $valid })
if ($bad.Count -gt 0) {
    Write-Host "Unknown suite(s): $($bad -join ', '). Valid suites: lint, test." -ForegroundColor Red
    exit 1
}
$suitesCsv = $Only -join ','

# A change that touches only Markdown files (rules, README) has nothing for a suite to check, so it
# returns at once instead of taking runner time. -Only asks for a run anyway.
if (-not $PSBoundParameters.ContainsKey('Only')) {
    $changed = @()
    $base = (& git -C $repoRoot merge-base HEAD origin/main 2>$null)
    if ($LASTEXITCODE -eq 0 -and $base) {
        $changed += @(& git -C $repoRoot diff --name-only $base.Trim() HEAD)
        $changed += @(& git -C $repoRoot status --porcelain --untracked-files=all | ForEach-Object { $_.Substring(3).Trim('"') -replace '^.* -> ', '' })
        $changed = @($changed | Where-Object { $_ } | Select-Object -Unique)
        if ($changed.Count -gt 0 -and @($changed | Where-Object { $_ -notmatch '\.md$' }).Count -eq 0) {
            Write-Host ("Only Markdown files changed ({0}), so no suite runs." -f ($changed -join ', '))
            exit 0
        }
    }
}

function New-SnapshotCommit {
    $status = & git -C $repoRoot status --porcelain
    if ($LASTEXITCODE -ne 0) { throw 'git status failed.' }
    $head = (& git -C $repoRoot rev-parse HEAD).Trim()
    if (-not $status) {
        return $head
    }
    $tmpIndex = Join-Path ([IO.Path]::GetTempPath()) ("tachyon-idx-" + [Guid]::NewGuid().ToString('N'))
    $prevIndex = $env:GIT_INDEX_FILE
    try {
        $env:GIT_INDEX_FILE = $tmpIndex
        & git -C $repoRoot read-tree $head
        if ($LASTEXITCODE -ne 0) { throw 'git read-tree failed.' }
        & git -C $repoRoot add -u
        if ($LASTEXITCODE -ne 0) { throw 'git add -u failed.' }
        $codeRoots = @('src', 'ui', 'assets', 'tools', '.github', 'Cargo.toml', 'Cargo.lock', 'build.rs', 'README.md', 'AGENTS.md')
        foreach ($r in $codeRoots) {
            if (Test-Path -LiteralPath (Join-Path $repoRoot $r)) {
                & git -C $repoRoot add -- $r
            }
        }
        $tree = (& git -C $repoRoot write-tree).Trim()
        if ($LASTEXITCODE -ne 0 -or -not $tree) { throw 'git write-tree failed.' }
        $commit = (& git -C $repoRoot commit-tree $tree -p $head -m 'cloud test snapshot').Trim()
        if ($LASTEXITCODE -ne 0 -or -not $commit) { throw 'git commit-tree failed.' }
        return $commit
    } finally {
        if ($null -eq $prevIndex) { Remove-Item Env:GIT_INDEX_FILE -ErrorAction SilentlyContinue }
        else { $env:GIT_INDEX_FILE = $prevIndex }
        if (Test-Path -LiteralPath $tmpIndex) { Remove-Item -LiteralPath $tmpIndex -Force -ErrorAction SilentlyContinue }
    }
}

$runKey = "tachyon-" + (Get-Date -Format 'yyyyMMdd-HHmmss') + "-" + ([Guid]::NewGuid().ToString('N').Substring(0, 6))
$branch = "$branchPrefix$runKey"

if ($DryRun) {
    Write-Host "[DryRun] repo=$repo suites=$suitesCsv no_cache=$([bool]$NoCache) branch=$branch"
    exit 0
}

$commit = New-SnapshotCommit
Write-Host "Pushing snapshot $($commit.Substring(0, 8)) to $branch..."
& git -C $repoRoot push origin "${commit}:refs/heads/$branch" --quiet
if ($LASTEXITCODE -ne 0) {
    Write-Host 'Failed to push snapshot branch to origin.' -ForegroundColor Red
    exit 1
}

$dispatchArgs = @(
    'workflow', 'run', $workflow,
    '--repo', $repo,
    '--ref', $branch,
    '-f', "suites=$suitesCsv",
    '-f', "no_cache=$(if ($NoCache) { 'true' } else { 'false' })",
    '-f', "run_key=$runKey"
)
& gh @dispatchArgs
if ($LASTEXITCODE -ne 0) {
    Remove-RemoteBranch $branch
    Write-Host 'Failed to dispatch GitHub Actions workflow.' -ForegroundColor Red
    exit 1
}

$runId = ''
$runUrl = ''
for ($attempt = 0; $attempt -lt 20; $attempt++) {
    Start-Sleep -Seconds 3
    $listJson = Invoke-Native gh @('run', 'list', '--repo', $repo, '--workflow', $workflow, '--branch', $branch, '--limit', '5', '--json', 'databaseId,displayTitle,url')
    if ($LASTEXITCODE -eq 0 -and $listJson) {
        $runs = $listJson | ConvertFrom-Json
        $match = $runs | Where-Object { $_.displayTitle -eq $runKey } | Select-Object -First 1
        if (-not $match) { $match = $runs | Select-Object -First 1 }
        if ($match) {
            $runId = "$($match.databaseId)"
            $runUrl = "$($match.url)"
            break
        }
    }
}

if (-not $runId) {
    Write-Host "Workflow dispatched on $branch, but could not find run ID yet." -ForegroundColor Yellow
    exit 1
}

Write-Host "Dispatched cloud test run $runId ($suitesCsv): $runUrl"
Write-Host 'If a duplicate job is waiting for a runner, use tools\test.ps1 -MatchHead to check for a completed full pass.'
if ($NoWait) {
    Write-Host "Check later with: powershell -ExecutionPolicy Bypass -File tools\test.ps1 -CheckRun $runId"
    exit 0
}

$sw = [Diagnostics.Stopwatch]::StartNew()
$lastMinute = -1
while ($true) {
    Start-Sleep -Seconds 15
    $statusJson = Invoke-Native gh @('run', 'view', $runId, '--repo', $repo, '--json', 'status')
    if ($LASTEXITCODE -eq 0 -and $statusJson) {
        $st = ($statusJson | ConvertFrom-Json).status
        if ($st -eq 'completed') { break }
        $min = [int][Math]::Floor($sw.Elapsed.TotalMinutes)
        if ($min -gt $lastMinute) {
            $lastMinute = $min
            Write-Host ("  [{0}m] status={1} ({2})" -f $min, $st, $runUrl)
        }
    }
}

Show-RunResult -RunId $runId -Repo $repo
