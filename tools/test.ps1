<#
.SYNOPSIS
Runs Tachyon test and lint suites on GitHub's Windows, Linux and macOS runners.

.DESCRIPTION
Never runs cargo test locally on your PC. Instead:
1. Creates a snapshot commit of HEAD + tracked edits + untracked code files without modifying
   your branch, index, or working tree.
2. Pushes that commit to a throwaway branch test-run/<id> on origin.
3. Dispatches .github\workflows\tests.yml via gh.
4. Waits, printing each job as it finishes (or returns immediately with -NoWait), prints
   PASS/FAIL + wall times from summary.txt, and deletes the throwaway test-run/<id> branch.

Before dispatching it lists the changed lines with quoted phrases in the files whose strings
agents read (tool descriptions, refusals).

-CheckRun waits for that run too; add -NoWait to only look. Pass multiple run IDs separated by
commas to wait on them together and print one status table (without automatic reruns).

Before dispatching, it reuses an active pull request, push, or matching workflow_dispatch run for
the same commit or git tree instead of queueing a duplicate (-NewRun dispatches a separate snapshot
run), warns if a Rust change has no passing local check-rust.ps1 run recorded for that tree, and
prints the conclusion of the newest completed main build.

Polling fetches run status and jobs in one gh run view call with adaptive backoff (45s initial wait
on newly dispatched runs, then 30s -> 45s -> 60s, or 60s -> 90s -> 120s when only queued jobs
remain) and waits on GitHub rate limits while reporting the next reset time. Transient network
errors and rate limits during dispatch and lookup are retried; if dispatch still fails, the
snapshot branch is deleted.

GitHub cancels a job that no hosted runner takes within about 15 minutes (mostly macOS). When
that is all that went wrong, the job is rerun once and passed jobs are kept (-NoRetry turns this
off). -CheckRun <id> -Rerun reruns the failed and cancelled jobs of a finished run.

Stopping a waiting run with Ctrl+C cancels the run this call started and deletes its branch.
A killed process leaves both behind. Stopping a wait on a reused run leaves that run untouched.

Exit codes: 0 passed, 1 failed, 2 still running or no matching pass, 3 a job got no runner and
nothing else failed.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\test.ps1
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -Only lint
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -Only lint,test,macos
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -NoWait
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -NewRun
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -CheckRun 1234567890
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -CheckRun 1234567890,1234567891
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -CheckRun 1234567890 -NoWait
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -CheckRun 1234567890 -Rerun
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -DownloadShots C:\temp\shots
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -Merged
powershell -ExecutionPolicy Bypass -File tools\test.ps1 -MatchHead
#>
[CmdletBinding()]
param(
    [string[]]$Only = @('lint', 'test'),
    [switch]$NoCache,
    [switch]$NoWait,
    [switch]$NewRun,
    [string[]]$CheckRun = @(),
    # With a single -CheckRun: rerun the failed and cancelled jobs of the finished run.
    [switch]$Rerun,
    [switch]$NoRetry,
    # Save the screenshots the headless UI tests drew into this folder.
    [string]$DownloadShots = '',
    # With -DownloadShots: max age in days for reusable successful runs (0 searches all history).
    [int]$ShotsMaxAgeDays = 7,
    # Test HEAD and your edits merged with origin/main instead of the branch alone.
    [switch]$Merged,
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

function Remove-RemoteBranch([string]$Branch) {
    if ([string]::IsNullOrWhiteSpace($Branch)) { return }
    if (-not $Branch.StartsWith($branchPrefix)) { throw "Unexpected snapshot branch: $Branch" }
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        Invoke-Native git @('-C', $repoRoot, 'push', 'origin', '--delete', $Branch) | Out-Null
        # An earlier look at this run may have deleted it already.
        if ($LASTEXITCODE -eq 0 -or $script:NativeStderr -match 'remote ref does not exist') { return }
        if ($attempt -lt 3 -and ((Test-TransientGitHubError $script:NativeStderr) -or (Test-GitHubRateLimit $script:NativeStderr))) {
            Start-Sleep -Seconds (2 * $attempt)
            continue
        }
        Write-Host "Could not delete the throwaway branch $Branch : $script:NativeStderr" -ForegroundColor Yellow
        Write-Host "Delete it manually with: git push origin --delete $Branch" -ForegroundColor Yellow
        return
    }
}

function Get-CloudJobsWithWait([string]$Repo, [string]$RunId) {
    $hits = 0
    while ($true) {
        $jobs = @(Get-CloudJobs $Repo $RunId)
        if (!$script:LastCloudRateLimit) {
            if ($script:LastCloudError) { Write-Warning "Could not read jobs for run $RunId. $script:LastCloudError" }
            return $jobs
        }
        $hits++
        $maxWait = if ($hits -le 4) { 1200 } else { 0 }
        try { Wait-CloudRateLimit "reading jobs for run $RunId" $hits $maxWait }
        catch { Write-Warning "$_"; return @() }
    }
}

function Show-RunResult {
    param(
        [Parameter(Mandatory)][string]$RunId,
        [Parameter(Mandatory)][string]$Repo,
        [string]$ExpectedHead = '',
        [string]$ExpectedTree = '',
        $Meta
    )
    if (!$Meta) { $meta = Get-CloudRunState $Repo $RunId -Retry }
    if ($meta.status -ne 'completed') {
        $jobs = $meta.jobs
        if ($jobs | Where-Object { $_.status -eq 'queued' }) {
            $details = @(Get-CloudJobsWithWait $Repo $RunId)
            if ($details.Count) { $jobs = $details }
        }
        $state = Format-JobState $jobs
        Write-Host "Run $RunId is still $($meta.status): $($meta.url)"
        if ($state) { Write-Host "  $state" }
        exit 2
    }
    $jobs = @($meta.jobs)
    $diagnostics = $meta.Diagnostics
    if ($meta.conclusion -ne 'success' -and !$diagnostics) {
        $diagnostics = Get-JobDiagnostics -Repo $Repo -Jobs $jobs
    }
    $missedNames = $diagnostics.Missed.Name -join ', '

    $tmpDir = Join-Path ([IO.Path]::GetTempPath()) ("tachyon-test-$RunId-" + [guid]::NewGuid().ToString('N'))
    if (Test-Path -LiteralPath $tmpDir) { Remove-Item -LiteralPath $tmpDir -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
    $isTestsWorkflow = (-not $meta.workflowName) -or ($meta.workflowName -eq 'tests')
    if ($isTestsWorkflow) {
        $dlRes = Invoke-GitHubNative -Action "downloading report for run $RunId" -MaxAttempts 3 -Arguments @(
            'run', 'download', $RunId, '--repo', $Repo, '--name', 'test-report', '--dir', $tmpDir
        )
        if ($dlRes.ExitCode -ne 0) {
            if ($dlRes.RateLimitMessage) { Write-Host $dlRes.RateLimitMessage -ForegroundColor Yellow }
            else { Write-Host "Could not download the report of run $RunId : $($dlRes.Stderr)" -ForegroundColor Yellow }
        }
    }

    $summary = ''
    $source = $null
    $sourcePath = Join-Path $tmpDir 'source.json'
    if (Test-Path -LiteralPath $sourcePath -PathType Leaf) {
        $source = [IO.File]::ReadAllText($sourcePath) | ConvertFrom-Json
        Write-Host "Tested commit $($source.commit), tree $($source.tree)"
        if ($source.base) { Write-Host "Merge preview base $($source.base)" }
    }
    if ($ExpectedHead -and $meta.conclusion -eq 'success' -and
        !(Test-CompleteSourcePass $meta $source $ExpectedHead $ExpectedTree)) {
        Write-Host "Run $RunId does not confirm all checks on tree $ExpectedTree. Dispatching the snapshot." -ForegroundColor Yellow
        Remove-Item -LiteralPath $tmpDir -Recurse -Force
        return
    }
    $summaryPath = Join-Path $tmpDir 'summary.txt'
    if (Test-Path -LiteralPath $summaryPath) {
        $summary = [IO.File]::ReadAllText($summaryPath).Trim()
        if ($summary) { Write-Host $summary }
    }

    if ($diagnostics.Incomplete) {
        $passed = @($jobs | Where-Object { $_.conclusion -eq 'success' } | ForEach-Object { $_.name }) -join ', '
        Write-Host "Cloud run INCOMPLETE at $($meta.headSha): GitHub gave no runner to $missedNames. That check did not run and nothing else failed: $($meta.url)" -ForegroundColor Yellow
        Write-Host "Passed: $passed"
        Write-Host "Retry only that job with tools\test.ps1 -CheckRun $RunId -Rerun, or start a new run with tools\test.ps1."
    } elseif ($meta.conclusion -ne 'success') {
        Write-Host "Cloud run FAILED ($($meta.conclusion)) at $($meta.headSha): $($meta.url)" -ForegroundColor Red
        if ($diagnostics.Missed.Count) { Write-Host "GitHub also gave no runner to $missedNames, so that check did not run." -ForegroundColor Yellow }
        Show-FailedJobs $diagnostics
        Show-MainTestBaseline -Repo $Repo -FailedNumber $meta.number -Report $tmpDir
        foreach ($logFile in (Get-ChildItem -LiteralPath $tmpDir -Filter '*.log' -ErrorAction SilentlyContinue)) {
            if (Test-PassingLog -Summary $summary -BaseName $logFile.BaseName) { continue }
            Write-Host "--- $($logFile.Name) (tail) ---" -ForegroundColor Yellow
            Get-Content -LiteralPath $logFile.FullName -Tail 40 | ForEach-Object { Write-Host $_ }
        }
    } else {
        $macSkipped = ($source -and $source.PSObject.Properties['macos_checked'] -and $source.macos_checked -eq $false) -or
            (@($meta.jobs | Where-Object { $_.name -ceq 'desktop (macos-latest)' -and $_.conclusion -eq 'skipped' }).Count -gt 0)
        if ($macSkipped) {
            Write-Host "Cloud run PASSED (macOS skipped by gate; use -Only lint,test,macos to force): $($meta.url)" -ForegroundColor Green
        } else {
            Write-Host "Cloud run PASSED: $($meta.url)" -ForegroundColor Green
        }
    }

    if ($DownloadShots) { Save-TestShots -Repo $Repo -RunId $RunId -Directory $DownloadShots }

    if ($meta.headBranch -and $meta.headBranch.StartsWith($branchPrefix)) {
        Remove-RemoteBranch $meta.headBranch
    }
    try { Remove-Item -LiteralPath $tmpDir -Recurse -Force } catch {}
    if ($meta.conclusion -eq 'success') { exit 0 } elseif ($diagnostics.Incomplete) { exit 3 } else { exit 1 }
}

$repo = Get-OriginRepo $repoRoot
$checkRuns = @($CheckRun | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ } | Select-Object -Unique)

if ($MatchHead) {
    if ($checkRuns.Count -or $NoWait -or $NoCache -or $NewRun -or $DryRun -or $PSBoundParameters.ContainsKey('Only')) {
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
    if ($match.MacOSChecked) {
        Write-Host "Verified the full Windows, Linux and macOS checks for $head, tree $tree"
    } else {
        Write-Host "Verified Windows and Linux checks for $head, tree $tree (macOS skipped by gate; use -Only lint,test,macos to force)"
    }
    Write-Host "Tested commit $($match.Commit) in $($match.Url)"
    if ($match.Base) { Write-Host "Merge preview base $($match.Base)" }
    exit 0
}

if ($Rerun -and $checkRuns.Count -ne 1) { throw 'Use -Rerun with one -CheckRun <id>.' }
if ($DownloadShots -and $checkRuns.Count -gt 1) { throw 'Use -DownloadShots with one -CheckRun <id>.' }
if ($checkRuns.Count -gt 1) {
    $badIds = @($checkRuns | Where-Object { $_ -notmatch '^\d+$' })
    if ($badIds.Count) { throw "Invalid run ID(s): $($badIds -join ', ')" }
    $watchCode = Watch-CloudRuns -Repo $repo -RunIds $checkRuns -NoWait:$NoWait -OnCompletedBranch { param($b) Remove-RemoteBranch $b }
    exit $watchCode
}
if ($checkRuns.Count -eq 1) {
    $singleRun = $checkRuns[0]
    $completed = $null
    if ($Rerun) {
        $before = Get-CloudRun $repo $singleRun
        if (!$before -and $script:LastCloudRateLimit) {
            $info = Get-GitHubRateLimitStatus -Stderr $script:LastCloudError
            throw (Format-RateLimitMessage -Info $info -Action "querying run $singleRun" -WaitSeconds 0)
        }
        if (!$before -or $before.status -ne 'completed' -or $before.conclusion -eq 'success') {
            Write-Host "Run $singleRun has nothing to rerun: it must be finished with a job that did not pass." -ForegroundColor Red
            exit 1
        }
        # The rerun checks the snapshot out again, and an earlier look deleted its branch.
        if ($before.head_branch -and $before.head_branch.StartsWith($branchPrefix)) {
            $ref = "refs/heads/$($before.head_branch)"
            Invoke-Native git @('-C', $repoRoot, 'push', 'origin', "$($before.head_sha):$ref") | Out-Null
            if ($LASTEXITCODE -ne 0) {
                Write-Warning "Could not restore $ref. $script:NativeStderr"
                $remote = Invoke-Native git @('-C', $repoRoot, 'ls-remote', '--exit-code', 'origin', $ref)
                if ($LASTEXITCODE -ne 0 -or $remote -cne "$($before.head_sha)`t$ref") {
                    throw "Cannot verify $ref at $($before.head_sha). $script:NativeStderr"
                }
            }
        }
        if (!(Start-CloudRerun $repo $singleRun)) { exit 1 }
        Write-Host "Rerunning the jobs of run $singleRun that did not pass: $($before.html_url)"
        if ($NoWait) { exit 0 }
        $completed = Wait-CloudRun -Repo $repo -RunId $singleRun -Attempt ([int]$before.run_attempt + 1)
    } elseif (-not $NoWait) {
        $completed = Complete-CloudRun -Repo $repo -RunId $singleRun -NoRetry:$NoRetry
    }
    Show-RunResult -RunId $singleRun -Repo $repo -Meta $completed
}

$Only = @($Only | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim().ToLowerInvariant() } | Where-Object { $_ } | Select-Object -Unique)
$valid = @('lint', 'test', 'macos')
$bad = @($Only | Where-Object { $_ -notin $valid })
if ($bad.Count -gt 0) {
    Write-Host "Unknown suite(s): $($bad -join ', '). Valid suites: lint, test, macos." -ForegroundColor Red
    exit 1
}
$suitesCsv = $Only -join ','

# A change that touches only Markdown files (rules, README) has nothing for a suite to check, so it
# returns at once instead of taking runner time. -Only asks for a run anyway.
if (-not $PSBoundParameters.ContainsKey('Only')) {
    $base = (& git -C $repoRoot merge-base HEAD origin/main 2>$null)
    if ($LASTEXITCODE -eq 0 -and $base) {
        $changed = @(Invoke-Native git @('-C', $repoRoot, 'diff', '--name-only', $base.Trim(), 'HEAD'))
        if ($LASTEXITCODE -ne 0) { throw "git diff failed. $script:NativeStderr" }
        $status = Invoke-Native git @('-C', $repoRoot, 'status', '--porcelain', '--untracked-files=all')
        if ($LASTEXITCODE -ne 0) { throw "git status failed. $script:NativeStderr" }
        $changed += @($status | Where-Object { $_ } | ForEach-Object { $_.Substring(3).Trim('"') -replace '^.* -> ', '' })
        $changed = @($changed | Where-Object { $_ } | Select-Object -Unique)
        if ($changed.Count -gt 0 -and @($changed | Where-Object { $_ -notmatch '\.md$' }).Count -eq 0) {
            Write-Host ("Only Markdown files changed ({0}), so no suite runs." -f ($changed -join ', '))
            exit 0
        }
    }
}

function New-SnapshotCommit {
    $head = (& git -C $repoRoot rev-parse HEAD).Trim()
    $tree = Get-CodeTreeHash -RepoRoot $repoRoot -Head $head
    $headTree = (& git -C $repoRoot rev-parse "$head^{tree}").Trim()
    if ($LASTEXITCODE -ne 0 -or -not $headTree) { throw 'git rev-parse tree failed.' }
    if ($tree -ceq $headTree) {
        return [pscustomobject]@{ Commit = $head; Tree = $tree; Clean = $true }
    }
    $commit = (& git -C $repoRoot commit-tree $tree -p $head -m 'cloud test snapshot').Trim()
    if ($LASTEXITCODE -ne 0 -or -not $commit) { throw 'git commit-tree failed.' }
    return [pscustomobject]@{ Commit = $commit; Tree = $tree; Clean = $false }
}

$suitesTag = ($Only -join '-')

if ($DryRun) {
    $runKey = New-RunKey "tachyon-dryrun-$suitesTag-"
    $branch = "$branchPrefix$runKey"
    Write-Host "[DryRun] repo=$repo suites=$suitesCsv no_cache=$([bool]$NoCache) new_run=$([bool]$NewRun) branch=$branch"
    exit 0
}

$snapshot = New-SnapshotCommit
$commit = $snapshot.Commit
$snapshotTree = $snapshot.Tree
$effectiveTree = $snapshotTree
$sourceCommit = $commit

$main = Get-MainMerge -RepoRoot $repoRoot -Commit $commit
if ($Merged) {
    if (!$main) { Write-Host '-Merged needs a clean merge with origin/main.' -ForegroundColor Red; exit 1 }
    $commit = "$(Invoke-Native git @('-C', $repoRoot, 'commit-tree', $main.Tree, '-p', $commit, '-p', $main.Main, '-m', 'cloud test merge'))".Trim()
    if ($LASTEXITCODE -ne 0 -or -not $commit) { throw "git commit-tree failed. $script:NativeStderr" }
    $effectiveTree = $main.Tree
    Write-Host "Testing this branch merged with origin/main $($main.Main.Substring(0, 8))."
} elseif ($main -and $main.Both.Count) {
    Write-Host "origin/main also changed $($main.Both -join ', ') since this branch left it. This run does not include those changes; -Merged tests the two together." -ForegroundColor Yellow
}
$treePrefix = Get-RunKeyPrefix -Tree $effectiveTree -Suites $suitesCsv
$runKey = New-RunKey $treePrefix
$branch = "$branchPrefix$runKey"
$concurrencyKey = ''
if (-not $NewRun) {
    $currentBranch = "$(Invoke-Native git @('-C', $repoRoot, 'symbolic-ref', '--quiet', '--short', 'HEAD'))".Trim()
    if ($LASTEXITCODE -eq 0 -and $currentBranch) {
        $safeBranch = ($currentBranch -replace '[^a-zA-Z0-9._-]+', '-').Trim('-')
        if ($safeBranch.Length -gt 60) { $safeBranch = $safeBranch.Substring(0, 60) }
        if ($safeBranch) { $concurrencyKey = "branch-$safeBranch-$suitesTag" }
    }
}
if ($main) {
    $base = "$(Invoke-Native git @('-C', $repoRoot, 'merge-base', $commit, $main.Main))".Trim()
    $texts = @(Get-AgentTextChanges -RepoRoot $repoRoot -Base $base -Commit $commit)
    if ($texts.Count) {
        Write-Host 'Text agents may read changed on this branch:' -ForegroundColor Yellow
        $texts | Select-Object -First 80 | ForEach-Object { Write-Host $_ }
        if ($texts.Count -gt 80) {
            Write-Host "  $($texts.Count - 80) more lines: git diff $($base.Substring(0, 8)) -- $(($script:AgentTextPaths | ForEach-Object { "'$_'" }) -join ' ')"
        }
    }
}
if ($suitesCsv -ne 'lint') {
    Show-MissingRustCheckWarning -RepoRoot $repoRoot -Commit $sourceCommit -Tree $snapshotTree
}
Show-MainBuildStatus -Repo $repo

$needMacOS = $Only -contains 'macos'
if ($ShotsMaxAgeDays -lt 0) { throw "-ShotsMaxAgeDays must be 0 (search all history) or positive, got $ShotsMaxAgeDays." }
if ($DownloadShots -and -not $NewRun) {
    $shotRun = Find-ShotsRunForTree -Repo $repo -Commit $commit -Tree $effectiveTree -MaxAgeDays $ShotsMaxAgeDays
    if ($shotRun) {
        Write-Host "Reusing screenshots from completed run $($shotRun.RunId) for tree $($effectiveTree.Substring(0, 12)): $($shotRun.Url)"
        Save-TestShots -Repo $repo -RunId $shotRun.RunId -Directory $DownloadShots
        exit 0
    }
}
if (-not $NoCache -and -not $NewRun -and -not $needMacOS) {
    $existing = Find-ActiveRunForCommit -Repo $repo -Commit $commit -Tree $effectiveTree -Suites $suitesCsv -DispatchOnly:(-not $snapshot.Clean -or $Merged)
    if ($existing) {
        $existingId = "$($existing.databaseId)"
        Write-Host "Reusing active $($existing.event) run $existingId ($($existing.status)) for tree $($effectiveTree.Substring(0, 12)): $($existing.url)"
        if ($existing.event -eq 'pull_request') {
            Write-Host 'Note: a pull request run tests GitHub merge preview with main. Pass -NewRun to dispatch a separate snapshot run.'
        } else {
            Write-Host 'Pass -NewRun to dispatch a separate snapshot run.'
        }
        if ($NoWait) {
            Write-Host "Check later with: powershell -ExecutionPolicy Bypass -File tools\test.ps1 -CheckRun $existingId"
            exit 0
        }
        $completed = Wait-CloudRun -Repo $repo -RunId $existingId
        if ($existing.event -eq 'pull_request') {
            Show-RunResult -RunId $existingId -Repo $repo -Meta $completed -ExpectedHead $commit -ExpectedTree $snapshotTree
        } else {
            Show-RunResult -RunId $existingId -Repo $repo -Meta $completed
        }
    }
}

function Remove-StaleTestRunBranches {
    param([string]$Repo, [double]$OlderThanHours = 24)
    $refs = @(Invoke-Native git @('-C', $repoRoot, 'ls-remote', '--heads', 'origin', "$branchPrefix*"))
    if ($LASTEXITCODE -ne 0 -or -not $refs.Count) { return }
    $now = [datetimeoffset]::UtcNow
    $removed = 0
    $keptReasons = [System.Collections.Generic.List[string]]::new()
    foreach ($line in $refs) {
        if ($line -notmatch "refs/heads/($([regex]::Escape($branchPrefix))\S+)$") { continue }
        $oldBranch = $Matches[1]
        $ts = Get-TestRunBranchTime $oldBranch
        if (-not $ts -or ($now - $ts).TotalHours -le $OlderThanHours) { continue }
        $check = Test-BranchHasActiveRun -Repo $Repo -Branch $oldBranch
        if ($check.Status -eq 'active') {
            $keptReasons.Add("$oldBranch (active run $($check.RunId): $($check.RunStatus))")
            continue
        }
        if ($check.Status -ne 'none') {
            $keptReasons.Add("$oldBranch ($($check.Reason))")
            continue
        }
        Remove-RemoteBranch $oldBranch
        $removed++
    }
    if ($removed -gt 0) { Write-Host "Cleaned up $removed stale $branchPrefix* branch(es) older than ${OlderThanHours}h." }
    if ($keptReasons.Count -gt 0) {
        Write-Host "Note: $($keptReasons.Count) old $branchPrefix* branch(es) were kept:" -ForegroundColor Yellow
        foreach ($reason in $keptReasons) { Write-Host "  $reason" -ForegroundColor Yellow }
    }
}

Remove-StaleTestRunBranches -Repo $repo

Write-Host "Pushing snapshot $($commit.Substring(0, 8)) to $branch..."
& git -C $repoRoot push origin "${commit}:refs/heads/$branch" --quiet
if ($LASTEXITCODE -ne 0) {
    Write-Host 'Failed to push snapshot branch to origin.' -ForegroundColor Red
    exit 1
}

$fields = @("suites=$suitesCsv", "no_cache=$($NoCache.ToString().ToLowerInvariant())")
if ($concurrencyKey) { $fields += "concurrency_key=$concurrencyKey" }
$found = Start-CloudWorkflow -Repo $repo -Workflow $workflow -Ref $branch -RunKey $runKey -Inputs $fields -Branch $branch -Limit 5
if (!$found) {
    Remove-RemoteBranch $branch
    exit 1
}
$runId = $found.RunId
$runUrl = $found.Url

if (-not $runId) {
    Write-Host "Workflow dispatched on $branch, but could not find run ID yet." -ForegroundColor Yellow
    if ($found.RateLimitMessage) { Write-Host $found.RateLimitMessage -ForegroundColor Yellow }
    elseif ($found.Stderr) { Write-Host "Last lookup error: $($found.Stderr)" -ForegroundColor Yellow }
    Write-Host "Check with: gh run list --repo $repo --workflow $workflow --branch $branch" -ForegroundColor Yellow
    exit 1
}

Write-Host "Dispatched cloud test run $runId ($suitesCsv): $runUrl"
Write-Host 'If a duplicate job is waiting for a runner, use tools\test.ps1 -MatchHead to check for a completed full pass.'
if ($NoWait) {
    Write-Host "Check later with: powershell -ExecutionPolicy Bypass -File tools\test.ps1 -CheckRun $runId"
    exit 0
}

$completed = Invoke-Interruptible -Work {
    Complete-CloudRun -Repo $repo -RunId $runId -NoRetry:$NoRetry -InitialWaitSeconds 45
} -OnInterrupt {
    Write-Host "Stopped. Cancelling run $runId and deleting $branch." -ForegroundColor Yellow
    Invoke-Native gh @('run', 'cancel', $runId, '--repo', $repo) | Out-Null
    if ($LASTEXITCODE -ne 0) { Write-Host "Could not cancel run $runId : $script:NativeStderr" -ForegroundColor Yellow }
    Remove-RemoteBranch $branch
}

Show-RunResult -RunId $runId -Repo $repo -Meta $completed
