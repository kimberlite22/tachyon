$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'test-results.ps1')

$head = 'a' * 40
$tree = 'b' * 40
$source = @{commit=('c' * 40); tree=$tree}
$full = @{status='completed'; conclusion='success'; headSha=$head; jobs=@()}
foreach ($job in 'lint','test','desktop (ubuntu-latest)','desktop (macos-latest)','summary') {
    $full.jobs += @{name=$job; conclusion='success'}
}
if (!(Test-CompleteSourcePass $full $source $head $tree)) { throw 'Matching merge preview missed' }
if (Test-CompleteSourcePass $full $source ('d' * 40) $tree) { throw 'Accepted different head' }
if (Test-CompleteSourcePass $full $source $head ('e' * 40)) { throw 'Accepted different tree' }
if (Test-CompleteSourcePass $full $null $head $tree) { throw 'Accepted missing source' }
$full.jobs[3].conclusion = 'cancelled'
if (Test-CompleteSourcePass $full $source $head $tree) { throw 'Accepted cancelled macOS job' }
$full.jobs = @($full.jobs[0..2])
if (Test-CompleteSourcePass $full $source $head $tree) { throw 'Accepted partial run' }

$gatedSource = @{commit=('c' * 40); tree=$tree; desktop_required=$false}
$gatedRun = @{status='completed'; conclusion='success'; headSha=$head; jobs=@(
    @{name='changes'; conclusion='success'},
    @{name='lint'; conclusion='success'},
    @{name='test'; conclusion='success'},
    @{name='desktop (ubuntu-latest)'; conclusion='skipped'},
    @{name='desktop (macos-latest)'; conclusion='skipped'},
    @{name='summary'; conclusion='success'}
)}
if (!(Test-CompleteSourcePass $gatedRun $gatedSource $head $tree)) { throw 'Rejected path-gated Windows-only pass' }
$gatedRun.jobs[4].conclusion = 'cancelled'
if (Test-CompleteSourcePass $gatedRun $gatedSource $head $tree) { throw 'Accepted cancelled macOS job on gated run' }
$gatedRun.jobs = @($gatedRun.jobs[1..5])
$gatedRun.jobs[3].conclusion = 'skipped'
if (Test-CompleteSourcePass $gatedRun $gatedSource $head $tree) { throw 'Accepted skipped desktop without changes gate' }

$summary = "lint PASS 1s`r`ntest PASS 2s`r`nLinux check PASS 3s`r`nDarwin check FAIL 4s"
foreach ($name in 'lint', 'test', 'Linux') {
    if (-not (Test-PassingLog $summary $name)) { throw "Printed a passing log for $name" }
}
foreach ($name in 'Darwin', 'unknown', 'Linux-download') {
    if (Test-PassingLog $summary $name) { throw "Lost diagnostic log for $name" }
}
if (Test-PassingLog '' 'test') { throw 'Lost log without a summary' }

function Invoke-Native($Exe, $Arguments) {
    $script:LASTEXITCODE = 0
    switch ($Arguments[1]) {
        'repos/org/repo/actions/runs/10/jobs?per_page=100' {
            return '{"jobs":[
                {"name":"test","conclusion":"success","check_run_url":"https://example/check-runs/1"},
                {"name":"lint","conclusion":"skipped","check_run_url":"https://example/check-runs/2"},
                {"name":"desktop (macos-latest)","conclusion":"cancelled","check_run_url":"https://example/check-runs/3"},
                {"name":"summary","conclusion":"failure","check_run_url":"https://example/check-runs/4"}
            ]}'
        }
        'repos/org/repo/check-runs/3/annotations' {
            return '[{"annotation_level":"failure","message":"Job not acquired"},{"annotation_level":"notice","message":"Capacity constraints"}]'
        }
        'repos/org/repo/check-runs/4/annotations' {
            $script:LASTEXITCODE = 1
            $script:NativeStderr = 'permission denied'
            return
        }
        default { throw "Unexpected request $Arguments" }
    }
}
$result = (Show-FailedJobs -Repo org/repo -RunId 10 6>&1 3>&1) -join "`n"
foreach ($text in 'desktop (macos-latest) cancelled', 'Job not acquired', 'Capacity constraints', 'summary failure', 'permission denied') {
    if (-not $result.Contains($text)) { throw "Missing $text in $result" }
}
if ($result -match 'success|skipped|Unexpected request') { throw $result }

$failedCases = @'
test bookmarks::sort ... FAILED
test bookmarks::keep ... FAILED
test bookmarks::old ... FAILED
test other::sort ... ok
test other::sort ... FAILED
'@
$passedCases = @'
test bookmarks::sort ... ok
test bookmarks::keep ... ok
test bookmarks::keep ... ok
test bookmarks::OLD ... ok
test other::sort ... ok
'@
if ((@(Get-RecheckedTestNames $failedCases $passedCases) -join ',') -cne 'bookmarks::sort') {
    throw 'Only one exact, unambiguous test passed'
}

function Invoke-Native($Exe, $Arguments) {
    $script:LASTEXITCODE = 0
    switch ($Arguments[1]) {
        'list' {
            if (($Arguments -join ' ') -notlike '*--event push --branch main --status success*') { throw 'Wrong scope' }
            return @(
                @{databaseId=91;number=11;headSha=('f' * 40)},
                @{databaseId=89;number=9;headSha=('d' * 40)},
                @{databaseId=88;number=8;headSha=('c' * 40)}
            ) | ConvertTo-Json
        }
        'view' {
            $id = $Arguments[2]
            $jobs = foreach ($name in 'lint','test','desktop (ubuntu-latest)','desktop (macos-latest)','summary') {
                $status = if ($id -eq '89' -and $name -eq 'test') { 'skipped' } else { 'success' }
                @{name=$name; conclusion=$status}
            }
            $sha = switch ($id) { '91' {'f'*40} '89' {'d'*40} '88' {'c'*40} }
            return @{status='completed';conclusion='success';jobs=$jobs;headSha=$sha;url="https://example/run/$id"} | ConvertTo-Json -Depth 4
        }
        'download' {
            $folder = $Arguments[-1]
            $null = New-Item -ItemType Directory -Path $folder
            $sha = switch ($Arguments[2]) { '91' {'f'*40} '89' {'d'*40} '88' {'c'*40} }
            @{commit=$sha;tree=('b'*40)} | ConvertTo-Json | Set-Content (Join-Path $folder 'source.json')
            $passedCases | Set-Content (Join-Path $folder 'test.log')
        }
        default { throw "Unexpected request $Arguments" }
    }
}
$fixture = Join-Path ([IO.Path]::GetTempPath()) ('tachyon-results-' + [guid]::NewGuid().ToString('N'))
try {
    $null = New-Item -ItemType Directory -Path $fixture
    $failedCases | Set-Content (Join-Path $fixture 'test.log')
    $info = (Show-MainTestBaseline org/repo 10 $fixture 6>&1 3>&1) -join ' '
    foreach ($item in 'Previous passing main run', 'tree bbbbb', 'https://example/run/88',
        'https://example/run/91', 'Failed here, passed on later main: bookmarks::sort') {
        if (!$info.Contains($item)) { throw "Missing $item in $info" }
    }
    if ($info -match 'run/89|bookmarks::keep|other::sort') { throw "Unverified comparison: $info" }
} finally {
    if ((Split-Path -Parent $fixture) -eq [IO.Path]::GetTempPath().TrimEnd('\','/') -and
        (Split-Path -Leaf $fixture) -match '^tachyon-results-[0-9a-f]{32}$') {
        Remove-Item -LiteralPath $fixture -Recurse -Force
    }
}

# A job GitHub never handed to a runner is told apart from a failed or a cancelled one.
$script:notes = @{ '1' = 'The job was not acquired by Runner of type hosted even after multiple attempts'; '2' = 'The operation was canceled.' }
function Invoke-Native($Exe, $Arguments) {
    $script:LASTEXITCODE = 0
    if ($Arguments[1] -notmatch 'check-runs/(\d+)/annotations') { throw "Unexpected request $Arguments" }
    return (ConvertTo-Json @(@{message=$script:notes[$Matches[1]]}))
}
function New-Job($Name, $Conclusion, $Runner, $Check, $Status = 'completed') {
    [pscustomobject]@{ name=$Name; status=$Status; conclusion=$Conclusion; runner_name=$Runner; completed_at="$Name-done"
        steps=@(if ($Runner) { 'step' }); check_run_url="https://example/check-runs/$Check" }
}
$jobs = @(
    (New-Job 'lint' 'success' 'r1' 3),
    (New-Job 'desktop (macos-latest)' 'cancelled' '' 1),
    (New-Job 'desktop (ubuntu-latest)' 'cancelled' '' 2),
    (New-Job 'summary' 'failure' 'r2' 4)
)
$missed = @(Get-NoRunnerJobs -Repo org/repo -Jobs $jobs)
if (($missed.name -join ',') -cne 'desktop (macos-latest)') { throw "Wrong no-runner jobs: $($missed.name -join ',')" }
$broken = @(Get-BrokenJobs -Jobs $jobs -NoRunner $missed)
if (($broken.name -join ',') -cne 'desktop (ubuntu-latest)') { throw "Wrong failed jobs: $($broken.name -join ',')" }
$state = Format-JobState @($jobs[0], (New-Job 'test' '' 'r3' 5 'in_progress'), (New-Job 'desktop (macos-latest)' '' '' 6 'queued'))
if ($state -cne 'done: lint success; running: test; waiting for a runner: desktop (macos-latest)') { throw $state }

# Only a no-runner outcome is rerun, and only once.
$script:attempt = 1
$script:reruns = 0
$script:failedTest = $false
function Get-CloudRun($Repo, $RunId) {
    [pscustomobject]@{ status='completed'; run_attempt=$script:attempt; conclusion='cancelled'; html_url='https://example/run' }
}
function Get-CloudJobs($Repo, $RunId) {
    New-Job 'desktop (macos-latest)' 'cancelled' '' 1
    if ($script:failedTest) { New-Job 'test' 'failure' 'r1' 2 }
}
function Start-CloudRerun($Repo, $RunId) { $script:reruns++; $script:attempt++; return $true }
function Invoke-CompleteTest([int]$Attempt, [switch]$FailedTest, [switch]$NoRetry) {
    $script:attempt = $Attempt
    $script:reruns = 0
    $script:failedTest = [bool]$FailedTest
    Complete-CloudRun -Repo org/repo -RunId 1 -NoRetry:$NoRetry -PollSeconds 0 6>$null
    return $script:reruns
}
if ((Invoke-CompleteTest 1) -ne 1) { throw 'A job without a runner was not rerun once' }
if ((Invoke-CompleteTest 2) -ne 0) { throw 'A later attempt was rerun again' }
if ((Invoke-CompleteTest 1 -FailedTest) -ne 0) { throw 'A run with a failed test was rerun' }
if ((Invoke-CompleteTest 1 -NoRetry) -ne 0) { throw '-NoRetry still reran' }

# Stopping a wait from outside runs the cleanup; returning and throwing do not.
$flags = [hashtable]::Synchronized(@{})
$runner = [powershell]::Create()
try {
    $null = $runner.AddScript({
        param($Library, $Flags)
        . $Library
        Invoke-Interruptible -Work { $Flags.started = $true; Start-Sleep -Seconds 60 } -OnInterrupt { $Flags.cleaned = $true }
    }).AddArgument((Join-Path $PSScriptRoot 'test-results.ps1')).AddArgument($flags)
    $handle = $runner.BeginInvoke()
    for ($i = 0; $i -lt 300 -and !$flags.started; $i++) { Start-Sleep -Milliseconds 100 }
    if (!$flags.started) { throw 'The interrupted wait never started' }
    $runner.Stop()
} finally {
    $runner.Dispose()
}
if (!$flags.cleaned) { throw 'A stopped wait did not run its cleanup' }
$script:cleaned = $false
Invoke-Interruptible -Work { } -OnInterrupt { $script:cleaned = $true }
try { Invoke-Interruptible -Work { throw 'query failed' } -OnInterrupt { $script:cleaned = $true } } catch {}
if ($script:cleaned) { throw 'A finished or failed wait ran the interrupt cleanup' }

# The merge check, on a throwaway repository with a main that moved.
. (Join-Path $PSScriptRoot 'native.ps1')
# The mocks above left a script variable that would hide the exit codes git sets.
Remove-Variable -Name LASTEXITCODE -Scope Script -ErrorAction SilentlyContinue
$fixture = Join-Path ([IO.Path]::GetTempPath()) ('tachyon-merge-' + [guid]::NewGuid().ToString('N'))
try {
    $origin = Join-Path $fixture 'origin'
    $clone = Join-Path $fixture 'clone'
    $null = New-Item -ItemType Directory -Path $origin
    function Step($Dir) {
        Invoke-Native git (@('-C', $Dir, '-c', 'user.name=test', '-c', 'user.email=test@example.invalid', '-c', 'core.autocrlf=false') + $args) | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "git $args failed: $script:NativeStderr" }
    }
    Step $origin init --quiet --initial-branch=main
    Set-Content (Join-Path $origin 'a.txt') @('one', 'two', 'three', 'four', 'five', 'six', 'seven')
    Step $origin add a.txt
    Step $origin commit --quiet -m base
    Step $fixture clone --quiet $origin $clone
    Set-Content (Join-Path $clone 'a.txt') @('ONE', 'two', 'three', 'four', 'five', 'six', 'seven')
    Step $clone commit --quiet -am ours
    Set-Content (Join-Path $origin 'a.txt') @('one', 'two', 'three', 'four', 'five', 'six', 'SEVEN')
    Step $origin commit --quiet -am theirs
    $merge = Get-MainMerge -RepoRoot $clone -Commit HEAD 6>$null
    if (!$merge -or $merge.Tree -notmatch '^[0-9a-f]{40}$' -or ($merge.Both -join ',') -cne 'a.txt') { throw 'Clean merge with a shared file missed' }
    Set-Content (Join-Path $origin 'a.txt') @('uno', 'two', 'three', 'four', 'five', 'six', 'SEVEN')
    Step $origin commit --quiet -am conflict
    $said = (Get-MainMerge -RepoRoot $clone -Commit HEAD 6>&1) -join ' '
    if ($said -notmatch 'conflicts with this branch in a\.txt') { throw "Missed the conflict: $said" }
} finally {
    if (Test-Path -LiteralPath $fixture) { Remove-Item -LiteralPath $fixture -Recurse -Force }
}
# Changed strings in agent-facing files are listed; code, comments and other files are not.
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    'diff --git a/src/mcp/agent/catalog.rs b/src/mcp/agent/catalog.rs'
    '--- a/src/mcp/agent/catalog.rs'
    '+++ b/src/mcp/agent/catalog.rs'
    '@@ -1 +1 @@'
    '-    "Open a tab and read it",'
    '+    "Open a tab",'
    '+    // says "why it is so"'
    '+    let tab = id("x");'
}
$listed = @(Get-AgentTextChanges -RepoRoot . -Base a -Commit b) -join "`n"
$wanted = @('src/mcp/agent/catalog.rs', '  - "Open a tab and read it",', '  + "Open a tab",') -join "`n"
if ($listed -cne $wanted) { throw "Listed: $listed" }
# CI exits with the last native exit code, which is the 1 of the merge that conflicted.
$global:LASTEXITCODE = 0
