$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'test-results.ps1')

$head = 'a' * 40
$tree = 'b' * 40
$source = [pscustomobject]@{commit=('c' * 40); tree=$tree; macos_checked=$true}
$full = @{status='completed'; conclusion='success'; headSha=$head; jobs=@()}
foreach ($job in 'lint','test','tools','desktop (ubuntu-latest)','desktop (macos-latest)','summary') {
    $full.jobs += @{name=$job; conclusion='success'}
}
if (!(Test-CompleteSourcePass $full $source $head $tree)) { throw 'Matching merge preview missed' }
if (Test-CompleteSourcePass $full $source ('d' * 40) $tree) { throw 'Accepted different head' }
if (Test-CompleteSourcePass $full $source $head ('e' * 40)) { throw 'Accepted different tree' }
if (Test-CompleteSourcePass $full $null $head $tree) { throw 'Accepted missing source' }
$full.jobs[4].conclusion = 'skipped'
if (Test-CompleteSourcePass $full $source $head $tree) { throw 'Accepted skipped macOS job when required' }
$optionalMac = [pscustomobject]@{commit=('c' * 40); tree=$tree; macos_checked=$false}
if (!(Test-CompleteSourcePass $full $optionalMac $head $tree)) { throw 'Rejected intentionally skipped macOS job' }
if (Test-CompleteSourcePass $full $optionalMac $head $tree -RequireMacOS) { throw 'Accepted skipped macOS job when -RequireMacOS set' }
$full.jobs[4].conclusion = 'cancelled'
if (Test-CompleteSourcePass $full $source $head $tree) { throw 'Accepted cancelled macOS job' }
if (Test-CompleteSourcePass $full $optionalMac $head $tree) { throw 'Accepted cancelled macOS job even when optional' }
$full.jobs = @($full.jobs[0..3])
if (Test-CompleteSourcePass $full $source $head $tree) { throw 'Accepted partial run' }

$summary = "lint PASS 1s`r`ntest PASS 2s`r`nLinux check PASS 3s`r`nDarwin check FAIL 4s"
foreach ($name in 'lint', 'test', 'Linux') {
    if (-not (Test-PassingLog $summary $name)) { throw "Printed a passing log for $name" }
}
foreach ($name in 'Darwin', 'unknown', 'Linux-download') {
    if (Test-PassingLog $summary $name) { throw "Lost diagnostic log for $name" }
}
if (Test-PassingLog '' 'test') { throw 'Lost log without a summary' }

function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    switch ($Arguments[1]) {
        'repos/org/repo/actions/runs/10/jobs?per_page=100' {
            return '{"jobs":[
                {"name":"test","conclusion":"success","check_run_url":"https://example/check-runs/1"},
                {"name":"lint","conclusion":"skipped","check_run_url":"https://example/check-runs/2"},
                {"name":"desktop (macos-latest)","conclusion":"cancelled","check_run_url":"https://example/check-runs/3"},
                {"name":"summary","conclusion":"failure","check_run_url":"https://example/check-runs/4"}
            ]}'
        }
        'repos/org/repo/check-runs/3/annotations?per_page=100&page=1' {
            return '[{"annotation_level":"failure","message":"Job not acquired"},{"annotation_level":"notice","message":"Capacity constraints"}]'
        }
        'repos/org/repo/check-runs/4/annotations?per_page=100&page=1' {
            $global:LASTEXITCODE = 1
            $script:NativeStderr = 'permission denied'
            return
        }
        default { throw "Unexpected request $Arguments" }
    }
}
$result = (& {
    $jobs = @(Get-CloudJobs org/repo 10)
    $diagnostics = Get-JobDiagnostics org/repo $jobs
    Show-FailedJobs $diagnostics
} 6>&1 3>&1) -join "`n"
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
    $global:LASTEXITCODE = 0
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
            $jobs = foreach ($name in 'lint','test','tools','desktop (ubuntu-latest)','desktop (macos-latest)','summary') {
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

# Exercise the real query and waiter. A permanent failure after progress must end the wait.
$script:calls = 0
function Invoke-Native($Exe, $Arguments) {
    $script:calls++
    $global:LASTEXITCODE = 0
    $script:NativeStderr = ''
    switch ($script:calls) {
        1 { return '{"status":"in_progress","jobs":[{"name":"windows","status":"in_progress","steps":[{"name":"compile","status":"in_progress"}]}]}' }
        2 { return '' }
        3 { $global:LASTEXITCODE = 1; $script:NativeStderr = 'HTTP 404: Not Found'; return }
        default { throw 'Polled again after a permanent failure' }
    }
}
$progress = @()
$failure = ''
try {
    Wait-CloudRun -Repo org/repo -RunId 42 -PollSeconds 0 -ShowQueueAge 6>&1 | ForEach-Object { $progress += "$_" }
} catch { $failure = "$_" }
if ($script:calls -ne 3 -or $failure -notmatch 'HTTP 404' -or ($progress -join ' ') -notmatch 'compile') {
    throw "Wrong polling sequence: $progress / $failure"
}

function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 1
    $script:NativeStderr = 'HTTP 429'
}
if (@(Get-CloudJobs org/repo 42).Count -or !$script:LastCloudRateLimit) {
    throw 'A rate-limited queue lookup appeared to return jobs'
}

# A job GitHub never handed to a runner is told apart from a failed or a cancelled one.
$script:notes = @{ '1' = 'The job was not acquired by Runner of type hosted even after multiple attempts'; '2' = 'The operation was canceled.' }
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    if ($Arguments[1] -notmatch 'check-runs/(\d+)/annotations') { throw "Unexpected request $Arguments" }
    return (ConvertTo-Json @(@{message=$script:notes[$Matches[1]]}))
}
function New-Job($Name, $Conclusion, $Runner, $Check, $Status = 'completed') {
    [pscustomobject]@{ name=$Name; status=$Status; conclusion=$Conclusion; runner_name=$Runner; completedAt="$Name-done"
        steps=@(if ($Runner) { 'step' }); check_run_url="https://example/check-runs/$Check" }
}
$jobs = @(
    (New-Job 'lint' 'success' 'r1' 3),
    (New-Job 'desktop (macos-latest)' 'cancelled' '' 1),
    (New-Job 'desktop (ubuntu-latest)' 'cancelled' '' 2),
    (New-Job 'summary' 'failure' 'r2' 4)
)
$diagnostics = Get-JobDiagnostics org/repo $jobs
if (($diagnostics.Missed.Name -join ',') -cne 'desktop (macos-latest)' -or $diagnostics.Incomplete) {
    throw 'Manual cancellation counted as a runner failure'
}
$said = (Show-FailedJobs $diagnostics 6>&1) -join ' '
if (!$said.Contains($script:notes['2'])) { throw 'Lost manual cancellation annotation' }

# Only a no-runner outcome is rerun, and only once.
$script:attempt = 1
$script:reruns = 0
$script:failedTest = $false
function Get-CloudRunState($Repo, $RunId) {
    $runJobs = @(New-Job 'desktop (macos-latest)' 'cancelled' '' 1)
    if ($script:failedTest) { $runJobs += (New-Job 'test' 'failure' 'r1' 2) }
    [pscustomobject]@{ status='completed'; attempt=$script:attempt; conclusion='cancelled'; url='https://example/run'; jobs=$runJobs }
}
function Start-CloudRerun($Repo, $RunId) { $script:reruns++; $script:attempt++; return $true }
function Invoke-CompleteTest([int]$Attempt, [switch]$FailedTest, [switch]$NoRetry) {
    $script:attempt = $Attempt
    $script:reruns = 0
    $script:failedTest = [bool]$FailedTest
    $null = Complete-CloudRun -Repo org/repo -RunId 1 -NoRetry:$NoRetry -PollSeconds 0 6>$null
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

function GitStep($Dir) {
    Invoke-Native git (@('-C', $Dir, '-c', 'user.name=test', '-c', 'user.email=test@example.invalid', '-c', 'core.autocrlf=false') + $args) | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "git $args failed: $script:NativeStderr" }
}

# The merge check, on a throwaway repository with a main that moved.
. (Join-Path $PSScriptRoot 'native.ps1')
# Earlier mocks must not shadow the global LASTEXITCODE that git updates.
# With -File the script scope itself can be global.
if (![object]::ReferenceEquals((Get-Variable LASTEXITCODE), (Get-Variable LASTEXITCODE -Scope Global))) {
    throw 'A mock leaked script:LASTEXITCODE into later tests'
}
$fixture = Join-Path ([IO.Path]::GetTempPath()) ('tachyon-merge-' + [guid]::NewGuid().ToString('N'))
try {
    $origin = Join-Path $fixture 'origin'
    $clone = Join-Path $fixture 'clone'
    $null = New-Item -ItemType Directory -Path $origin
    GitStep $origin init --quiet --initial-branch=main
    Set-Content (Join-Path $origin 'a.txt') @('one', 'two', 'three', 'four', 'five', 'six', 'seven')
    GitStep $origin add a.txt
    GitStep $origin commit --quiet -m base
    GitStep $fixture clone --quiet $origin $clone
    Set-Content (Join-Path $clone 'a.txt') @('ONE', 'two', 'three', 'four', 'five', 'six', 'seven')
    GitStep $clone commit --quiet -am ours
    Set-Content (Join-Path $origin 'a.txt') @('one', 'two', 'three', 'four', 'five', 'six', 'SEVEN')
    GitStep $origin commit --quiet -am theirs
    $merge = Get-MainMerge -RepoRoot $clone -Commit HEAD 6>$null
    if (!$merge -or $merge.Tree -notmatch '^[0-9a-f]{40}$' -or ($merge.Both -join ',') -cne 'a.txt') { throw 'Clean merge with a shared file missed' }
    $mergedLines = Invoke-Native git @('-C', $clone, 'show', "$($merge.Tree):a.txt")
    if ($LASTEXITCODE -ne 0 -or ($mergedLines -join ',') -cne 'ONE,two,three,four,five,six,SEVEN') {
        throw "Merge lost changes: $mergedLines $script:NativeStderr"
    }
    Set-Content (Join-Path $origin 'a.txt') @('uno', 'two', 'three', 'four', 'five', 'six', 'SEVEN')
    GitStep $origin commit --quiet -am conflict
    $said = (Get-MainMerge -RepoRoot $clone -Commit HEAD 6>&1) -join ' '
    if ($said -notmatch 'conflicts with this branch in a\.txt') { throw "Missed the conflict: $said" }

    $agent = Join-Path $clone 'src/mcp/agent'
    $null = New-Item -ItemType Directory -Force -Path $agent
    $catalog = Join-Path $agent 'catalog.rs'
    Set-Content $catalog '    "Open a tab and read it",'
    GitStep $clone add src
    GitStep $clone commit --quiet -m catalog
    Set-Content $catalog @('    "Open a tab",', '    // says "why it is so"', '    let tab = id("x");')
    Set-Content (Join-Path $agent 'tests.rs') '"Ignored test text"'
    Set-Content (Join-Path $clone 'unrelated.rs') '"Unrelated file text"'
    GitStep $clone add .
    GitStep $clone commit --quiet -m edits
    $listed = @(Get-AgentTextChanges -RepoRoot $clone -Base 'HEAD~1' -Commit HEAD) -join "`n"
    $wanted = @('src/mcp/agent/catalog.rs', '  - "Open a tab and read it",', '  + "Open a tab",') -join "`n"
    if ($listed -cne $wanted) { throw "Listed: $listed" }

    # Git refuses an explicitly ignored source root. Never trust a partial snapshot.
    Set-Content (Join-Path $clone '.gitignore') 'assets/'
    $null = New-Item -ItemType Directory -Path (Join-Path $clone 'assets')
    Set-Content (Join-Path $clone 'assets/file') 'ignored'
    $failure = ''
    try { $null = Get-CodeTreeHash -RepoRoot $clone } catch { $failure = "$_" }
    if ($failure -notmatch 'assets') { throw "Missed a failed snapshot add: $failure" }
} finally {
    if (Test-Path -LiteralPath $fixture) { Remove-Item -LiteralPath $fixture -Recurse -Force }
}

# Rate-limit and transient network detection.
foreach ($msg in @(
    'gh: You have exceeded a secondary rate limit (HTTP 403)',
    'gh: API rate limit exceeded for user ID 1 (HTTP 403)',
    'gh: HTTP 429: Too Many Requests',
    'HTTP 403: abuse detection mechanism triggered'
)) {
    if (-not (Test-GitHubRateLimit $msg)) { throw "Missed rate limit: $msg" }
}
foreach ($msg in @(
    'HTTP 403: Resource not accessible by integration',
    'HTTP 403: Must have admin rights to Repository',
    'permission denied',
    'HTTP 404: Not Found'
)) {
    if (Test-GitHubRateLimit $msg) { throw "False rate limit: $msg" }
}
foreach ($msg in @(
    'Post "https://api.github.com/": net/http: TLS handshake timeout',
    'unexpected EOF',
    'HTTP 502: Bad Gateway',
    'HTTP 503: Service Unavailable',
    'read tcp: connection reset by peer'
)) {
    if (-not (Test-TransientGitHubError $msg)) { throw "Missed transient error: $msg" }
}
if (Test-TransientGitHubError 'could not find workflow file') { throw 'False transient error' }
if (Test-AmbiguousDispatchError 'net/http: TLS handshake timeout') { throw 'TLS timeout cannot reach the server' }
if (-not (Test-AmbiguousDispatchError 'unexpected EOF')) { throw 'EOF after send is ambiguous' }

$now = [datetimeoffset]::Parse('2026-12-23T01:30:00Z')
$resetEpoch = $now.AddMinutes(12).ToUnixTimeSeconds()
if ((Get-GitHubRetryAfterSeconds 'Retry-After: 45' -Now $now) -ne 45) { throw 'Missed Retry-After header' }
if ((Get-GitHubRetryAfterSeconds "x-ratelimit-reset: $resetEpoch" -Now $now) -ne 720) { throw 'Missed reset header' }

$script:mockRateJson = @{ resources = @{ core = @{ remaining = 0; limit = 5000; reset = $resetEpoch } } } | ConvertTo-Json -Depth 4
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    if ($Arguments -join ' ' -eq 'api rate_limit') { return $script:mockRateJson }
    throw "Unexpected call: $Exe $Arguments"
}
$primary = Get-GitHubRateLimitStatus -Stderr 'HTTP 403: API rate limit exceeded' -Now $now
if ($primary.IsSecondary -or $primary.Remaining -ne 0) { throw "Bad primary limit: $($primary | ConvertTo-Json -Compress)" }
$primaryWait = Get-RateLimitWaitSeconds -Info $primary -Now $now -NoJitter
if ($primaryWait -ne 722) { throw "Wrong primary wait: $primaryWait" }

$script:mockRateJson = @{ resources = @{ core = @{ remaining = 4294; limit = 5000; reset = $resetEpoch } } } | ConvertTo-Json -Depth 4
$secondary = Get-GitHubRateLimitStatus -Stderr 'HTTP 403: rate limit exceeded' -Now $now
if (-not $secondary.IsSecondary -or $secondary.Remaining -ne 4294) { throw "Bad secondary limit: $($secondary | ConvertTo-Json -Compress)" }

# Poll interval backoff.
$runningJobs = @([pscustomobject]@{ name = 'test'; status = 'in_progress' }, [pscustomobject]@{ name = 'desktop (macos-latest)'; status = 'queued' })
$queuedOnly = @([pscustomobject]@{ name = 'lint'; status = 'completed'; conclusion = 'success' }, [pscustomobject]@{ name = 'desktop (macos-latest)'; status = 'queued' })
if ((Get-CloudPollInterval -Jobs $queuedOnly -ElapsedMinutes 1 -BaseSeconds 0) -ne 0) { throw 'Base 0 must not sleep' }
if ((Get-CloudPollInterval -Jobs $runningJobs -ElapsedMinutes 1 -BaseSeconds 30 -NoJitter) -ne 30) { throw 'Running poll changed' }
if ((Get-CloudPollInterval -Jobs $runningJobs -ElapsedMinutes 4 -BaseSeconds 30 -NoJitter) -ne 45) { throw '4m running poll must be 45s' }
if ((Get-CloudPollInterval -Jobs $runningJobs -ElapsedMinutes 8 -BaseSeconds 30 -NoJitter) -ne 60) { throw '8m running poll must be 60s' }
if ((Get-CloudPollInterval -Jobs $queuedOnly -ElapsedMinutes 1 -BaseSeconds 30 -NoJitter) -ne 60) { throw 'Queued-only poll must be 60s' }
if ((Get-CloudPollInterval -Jobs $queuedOnly -ElapsedMinutes 12 -BaseSeconds 30 -NoJitter) -ne 90) { throw '12m queued poll must be 90s' }
if ((Get-CloudPollInterval -Jobs $queuedOnly -ElapsedMinutes 25 -BaseSeconds 30 -NoJitter) -ne 120) { throw '25m queued poll must be 120s' }
$jittered = Get-CloudPollInterval -Jobs $queuedOnly -ElapsedMinutes 1 -BaseSeconds 30
if ($jittered -lt 48 -or $jittered -gt 72) { throw "Jitter out of range: $jittered" }

# Invoke-GitHubNative retries transient TLS errors and recovers ambiguous dispatch drops via BeforeRetry.
$script:calls = 0
function Invoke-Native($Exe, $Arguments) {
    $script:calls++
    if ($script:calls -eq 1) {
        $global:LASTEXITCODE = 1
        $script:NativeStderr = 'net/http: TLS handshake timeout'
        return ''
    }
    $global:LASTEXITCODE = 0
    $script:NativeStderr = ''
    return 'ok'
}
$retryRes = Invoke-GitHubNative -Arguments @('workflow', 'run', 'tests.yml') -Action 'dispatch' -NoSleep 6>$null
if ($retryRes.ExitCode -ne 0 -or $script:calls -ne 2 -or $retryRes.Output -ne 'ok') { throw 'Did not retry TLS timeout' }

$script:calls = 0
function Invoke-Native($Exe, $Arguments) {
    $script:calls++
    $global:LASTEXITCODE = 1
    $script:NativeStderr = 'unexpected EOF'
    return ''
}
$ambiguous = Invoke-GitHubNative -Arguments @('workflow', 'run', 'tests.yml') -Action 'dispatch' -NoSleep -BeforeRetry {
    [pscustomobject]@{ RunId = '555'; Url = 'https://example/555' }
} 6>$null
if ($ambiguous.ExitCode -ne 0 -or $script:calls -ne 1 -or $ambiguous.Recovered.RunId -ne '555') { throw 'Ambiguous drop did not recover existing run' }

$script:calls = 0
function Invoke-Native($Exe, $Arguments) {
    $script:calls++
    $global:LASTEXITCODE = 1
    $script:NativeStderr = 'HTTP 404: Not Found'
    return ''
}
$permErr = Invoke-GitHubNative -Arguments @('run', 'view', '1') -Action 'view' -NoSleep 6>$null
if ($permErr.ExitCode -ne 1 -or $script:calls -ne 1) { throw 'Retried a non-transient error' }

# Wait-CloudRun reports rate-limit reset immediately and uses a single Get-CloudRunState call per tick.
$script:calls = 0
function Get-CloudRunState($Repo, $RunId) {
    $script:calls++
    if ($script:calls -eq 1) {
        $script:LastCloudRateLimit = $true
        $script:LastCloudError = 'HTTP 403: API rate limit exceeded'
        return $null
    }
    $script:LastCloudRateLimit = $false
    $script:LastCloudError = ''
    [pscustomobject]@{ status = 'completed'; attempt = 1; conclusion = 'success'; url = 'https://example/1'; jobs = @() }
}
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    return (@{ resources = @{ core = @{ remaining = 0; limit = 5000; reset = $futureReset.ToUnixTimeSeconds() } } } | ConvertTo-Json -Depth 4)
}
$futureReset = [datetimeoffset]::UtcNow.AddMinutes(12)
$script:resetSeenAt = 0
Wait-CloudRun -Repo org/repo -RunId 1 -PollSeconds 0 6>&1 | ForEach-Object {
    if ("$_".Contains($futureReset.UtcDateTime.ToString('yyyy-MM-dd HH:mm:ss'))) { $script:resetSeenAt = $script:calls }
}
if ($script:resetSeenAt -ne 1) { throw 'Reset timestamp missing before retry' }
if ($script:calls -ne 2) { throw "Expected 2 single-call polls, got $($script:calls)" }

# Active PR/push/workflow_dispatch run reuse.
$sha = 'a' * 40
$treeHash = '1234567890ab' + ('0' * 28)
$candidateRuns = @(
    [pscustomobject]@{ databaseId = 1; event = 'workflow_dispatch'; headSha = $sha; status = 'in_progress'; createdAt = '2026-12-23T01:02:00Z'; url = 'https://example/1'; displayTitle = "tachyon-1234567890ab-lint-test-20261223-010200-abc123" },
    [pscustomobject]@{ databaseId = 2; event = 'pull_request'; headSha = $sha; status = 'completed'; createdAt = '2026-12-23T01:01:00Z'; url = 'https://example/2'; displayTitle = 'PR' },
    [pscustomobject]@{ databaseId = 3; event = 'push'; headSha = $sha; status = 'queued'; createdAt = '2026-12-23T01:00:00Z'; url = 'https://example/3'; displayTitle = 'push' },
    [pscustomobject]@{ databaseId = 4; event = 'pull_request'; headSha = $sha; status = 'in_progress'; createdAt = '2026-12-23T01:00:00Z'; url = 'https://example/4'; displayTitle = 'PR' },
    [pscustomobject]@{ databaseId = 5; event = 'pull_request'; headSha = ('b' * 40); status = 'in_progress'; createdAt = '2026-12-23T01:03:00Z'; url = 'https://example/5'; displayTitle = 'PR' }
)
$picked = Find-ActiveRunForCommit -Repo org/repo -Commit $sha -Runs $candidateRuns
if (-not $picked -or $picked.databaseId -ne 4) { throw "Wrong active run selected: $($picked | ConvertTo-Json -Compress)" }
$pickedDispatch = Find-ActiveRunForCommit -Repo org/repo -Commit ('c' * 40) -Tree $treeHash -Suites 'lint,test' -DispatchOnly -Runs $candidateRuns
if (-not $pickedDispatch -or $pickedDispatch.databaseId -ne 1) { throw "Missed active workflow_dispatch run matching tree: $($pickedDispatch | ConvertTo-Json -Compress)" }
$wrongSuite = Find-ActiveRunForCommit -Repo org/repo -Commit ('c' * 40) -Tree $treeHash -Suites 'lint' -DispatchOnly -Runs $candidateRuns
if ($wrongSuite) { throw "Reused workflow_dispatch run for different suites: $($wrongSuite | ConvertTo-Json -Compress)" }
$script:LastCloudRateLimit = $false
function Get-CloudRunState($Repo, $RunId) {
    if ($RunId -eq '101') {
        return [pscustomobject]@{ status = 'completed'; conclusion = 'success'; url = 'https://example/101'; attempt = 1; jobs = @() }
    }
    return [pscustomobject]@{ status = 'queued'; conclusion = ''; url = 'https://example/102'; attempt = 1; jobs = @() }
}
$watchCode = Watch-CloudRuns -Repo org/repo -RunIds @('101', '102') -NoWait -PollSeconds 0 6>$null
if ($watchCode -ne 2) { throw "Expected exit 2 while 102 is queued, got $watchCode" }
function Get-CloudRunState($Repo, $RunId) {
    if ($RunId -eq '101') {
        return [pscustomobject]@{ status = 'completed'; conclusion = 'success'; url = 'https://example/101'; attempt = 1; jobs = @([pscustomobject]@{ name = 'lint'; status = 'completed'; conclusion = 'success' }) }
    }
    return [pscustomobject]@{ status = 'completed'; conclusion = 'cancelled'; url = 'https://example/102'; attempt = 1; jobs = @([pscustomobject]@{ name = 'desktop (macos-latest)'; status = 'completed'; conclusion = 'cancelled'; databaseId = 77; steps = @() }) }
}
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    return '[{"message":"not acquired by Runner"}]'
}
$watchNoRunner = Watch-CloudRuns -Repo org/repo -RunIds @('101', '102') -PollSeconds 0 6>$null
if ($watchNoRunner -ne 3) { throw "Expected exit 3 on multi-run no-runner outcome, got $watchNoRunner" }

# Watch-CloudRuns deletes completed test-run/* branches and leaves non-test-run branches alone.
$script:deletedBranches = @()
function Get-CloudRunState($Repo, $RunId) {
    if ($RunId -eq '301') {
        return [pscustomobject]@{ status = 'completed'; conclusion = 'success'; headBranch = 'test-run/tachyon-20261226-100000-abcdef'; url = 'https://example/301'; attempt = 1; jobs = @() }
    }
    if ($RunId -eq '302') {
        return [pscustomobject]@{ status = 'completed'; conclusion = 'success'; headBranch = 'main'; url = 'https://example/302'; attempt = 1; jobs = @() }
    }
    return [pscustomobject]@{ status = 'in_progress'; conclusion = ''; headBranch = 'test-run/tachyon-20261226-100001-123456'; url = 'https://example/303'; attempt = 1; jobs = @() }
}
$null = Watch-CloudRuns -Repo org/repo -RunIds @('301', '302', '303') -NoWait -PollSeconds 0 -OnCompletedBranch {
    param($b) $script:deletedBranches += $b
} 6>$null
if (($script:deletedBranches -join ',') -cne 'test-run/tachyon-20261226-100000-abcdef') {
    throw "Wrong deleted branches: $($script:deletedBranches -join ',')"
}

# Get-TestRunBranchTime parses UTC timestamps from snapshot branch names.
$branchTs = Get-TestRunBranchTime 'test-run/tachyon-1234567890ab-lint-test-20261226-152210-df2eb7'
if (-not $branchTs -or $branchTs.UtcDateTime.ToString('yyyy-MM-dd HH:mm:ss') -cne '2026-12-26 15:22:10') {
    throw "Failed to parse branch timestamp: $branchTs"
}
if (Get-TestRunBranchTime 'test-run/custom-name') {
    throw 'Unexpectedly parsed timestamp from branch without date suffix'
}

# Find-ShotsRunForTree reuses a completed run for the same tree with an unexpired result-test artifact.
$shotTree = 'c' * 40
$shotSha = 'd' * 40
$shotRuns = @(
    [pscustomobject]@{ databaseId = 401; event = 'workflow_dispatch'; headSha = ('e' * 40); status = 'completed'; conclusion = 'success'; url = 'https://example/401'; displayTitle = "tachyon-$($shotTree.Substring(0, 12))-lint-test-20261226-100000-abcdef" },
    [pscustomobject]@{ databaseId = 402; event = 'push'; headSha = $shotSha; status = 'completed'; conclusion = 'success'; url = 'https://example/402'; displayTitle = 'main' }
)
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    $joined = $Arguments -join ' '
    if ($joined -match 'runs/401/artifacts') {
        return '{"artifacts":[{"name":"result-test","expired":true}]}'
    }
    if ($joined -match 'runs/402/artifacts') {
        return '{"artifacts":[{"name":"result-test","expired":false}]}'
    }
    if ($Arguments[0] -eq 'run' -and $Arguments[1] -eq 'download' -and $Arguments[2] -eq '402') {
        $dir = $Arguments[-1]
        $null = New-Item -ItemType Directory -Force -Path $dir
        Set-Content (Join-Path $dir 'source.json') (@{ commit = $shotSha; tree = $shotTree } | ConvertTo-Json -Compress)
        return ''
    }
    throw "Unexpected native call in Find-ShotsRunForTree test: $Exe $joined"
}
$pickedShot = Find-ShotsRunForTree -Repo org/repo -Commit $shotSha -Tree $shotTree -Runs $shotRuns
if (-not $pickedShot -or $pickedShot.RunId -ne '402') {
    throw "Wrong shot run reused: $($pickedShot | ConvertTo-Json -Compress)"
}

# Find-ShotsRunForTree paginates artifacts past page 1 and paginates runs past the first 20/100.
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    $script:NativeStderr = ''
    $joined = $Arguments -join ' '
    if ($joined -match 'runs/501/artifacts\?per_page=100&page=1') {
        $filler = @(1..100 | ForEach-Object { @{ name = "other-$_"; expired = $false } })
        return (@{ total_count = 101; artifacts = $filler } | ConvertTo-Json -Compress -Depth 4)
    }
    if ($joined -match 'runs/501/artifacts\?per_page=100&page=2') {
        return '{"total_count":101,"artifacts":[{"name":"result-test","expired":false}]}'
    }
    if ($Arguments[0] -eq 'run' -and $Arguments[1] -eq 'download' -and $Arguments[2] -eq '501') {
        $dir = $Arguments[-1]
        $null = New-Item -ItemType Directory -Force -Path $dir
        Set-Content (Join-Path $dir 'source.json') (@{ commit = $shotSha; tree = $shotTree } | ConvertTo-Json -Compress)
        return ''
    }
    if ($joined -match 'workflows/tests\.yml/runs\?status=success&per_page=100&page=1') {
        $recent = [datetimeoffset]::UtcNow.AddDays(-1).ToString('o')
        $page1 = @(1..100 | ForEach-Object { @{ id = 1000 + $_; head_sha = ('0' * 40); status = 'completed'; conclusion = 'success'; html_url = "https://example/$_"; display_title = 'other'; created_at = $recent } })
        return (@{ total_count = 101; workflow_runs = $page1 } | ConvertTo-Json -Compress -Depth 4)
    }
    if ($joined -match 'workflows/tests\.yml/runs\?status=success&per_page=100&page=2') {
        $old = [datetimeoffset]::UtcNow.AddDays(-10).ToString('o')
        return (@{ total_count = 101; workflow_runs = @(@{ id = 501; head_sha = $shotSha; status = 'completed'; conclusion = 'success'; html_url = 'https://example/501'; url = 'https://api.example/501'; display_title = 'main'; created_at = $old }) } | ConvertTo-Json -Compress -Depth 4)
    }
    throw "Unexpected native call in paginated Find-ShotsRunForTree test: $Exe $joined"
}
$agedOut = (& { $script:agedShot = Find-ShotsRunForTree -Repo org/repo -Commit $shotSha -Tree $shotTree -MaxAgeDays 7 } 6>&1) -join "`n"
if ($script:agedShot) { throw "Expected 10-day-old run to stop at MaxAgeDays=7" }
if ($agedOut -notmatch '-ShotsMaxAgeDays 0' -or $agedOut -notmatch '-CheckRun') {
    throw "Expected incomplete-search guidance when stopped by MaxAgeDays: $agedOut"
}
$allShot = Find-ShotsRunForTree -Repo org/repo -Commit $shotSha -Tree $shotTree -MaxAgeDays 0
if (-not $allShot -or $allShot.RunId -ne '501' -or $allShot.Url -ne 'https://example/501') {
    throw "Expected MaxAgeDays=0 to find run on page 2 with artifact on page 2: $($allShot | ConvertTo-Json -Compress)"
}

# Find-ShotsRunForTree warns on incomplete artifact lookup and run-list errors.
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 1
    $script:NativeStderr = 'HTTP 502 Bad Gateway'
    return ''
}
$artErrOut = (& { $script:artErrShot = Find-ShotsRunForTree -Repo org/repo -Commit $shotSha -Tree $shotTree -Runs @($shotRuns[1]) } 6>&1) -join "`n"
if ($script:artErrShot -or $artErrOut -notmatch '402' -or $artErrOut -notmatch '-CheckRun') {
    throw "Expected warning naming candidate 402 on artifact failure: $artErrOut"
}
$listErrOut = (& { $script:listErrShot = Find-ShotsRunForTree -Repo org/repo -Commit $shotSha -Tree $shotTree } 6>&1) -join "`n"
if ($script:listErrShot -or $listErrOut -notmatch 'stopped early' -or $listErrOut -notmatch '-CheckRun') {
    throw "Expected warning on run-list failure: $listErrOut"
}

# Find-ShotsRunForTree warns instead of counting phantom entries when artifacts or workflow_runs is missing/null.
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    $script:NativeStderr = ''
    $joined = $Arguments -join ' '
    if ($joined -match 'runs/402/artifacts') { return '{"total_count":1,"artifacts":null}' }
    if ($joined -match 'workflows/tests\.yml/runs') { return '{"total_count":1}' }
    throw "Unexpected native call in null-payload Find-ShotsRunForTree test: $Exe $joined"
}
$nullArtOut = (& { $script:nullArtShot = Find-ShotsRunForTree -Repo org/repo -Commit $shotSha -Tree $shotTree -Runs @($shotRuns[1]) } 6>&1) -join "`n"
if ($script:nullArtShot -or $nullArtOut -notmatch '402') {
    throw "Expected warning naming candidate 402 on null artifacts: $nullArtOut"
}
$nullRunsOut = (& { $script:nullRunsShot = Find-ShotsRunForTree -Repo org/repo -Commit $shotSha -Tree $shotTree } 6>&1) -join "`n"
if ($script:nullRunsShot -or $nullRunsOut -notmatch 'missing workflow_runs' -or $nullRunsOut -notmatch '0 run\(s\)') {
    throw "Expected warning with 0 runs on missing workflow_runs: $nullRunsOut"
}

# Test-BranchHasActiveRun paginates all runs for a branch and refuses deletion on incomplete history.
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    $script:NativeStderr = ''
    $joined = $Arguments -join ' '
    if ($joined -match 'branch=test-run%2Factive-page2&per_page=100&page=1') {
        $p1 = @(1..100 | ForEach-Object { @{ id = $_; status = 'completed' } })
        return (@{ total_count = 101; workflow_runs = $p1 } | ConvertTo-Json -Compress -Depth 4)
    }
    if ($joined -match 'branch=test-run%2Factive-page2&per_page=100&page=2') {
        return '{"total_count":101,"workflow_runs":[{"id":999,"status":"queued"}]}'
    }
    if ($joined -match 'branch=test-run%2Fclean&per_page=100&page=1') {
        $p1 = @(1..100 | ForEach-Object { @{ id = $_; status = 'completed' } })
        return (@{ total_count = 101; workflow_runs = $p1 } | ConvertTo-Json -Compress -Depth 4)
    }
    if ($joined -match 'branch=test-run%2Fclean&per_page=100&page=2') {
        return '{"total_count":101,"workflow_runs":[{"id":101,"status":"completed"}]}'
    }
    if ($joined -match 'branch=test-run%2Ftruncated&per_page=100&page=1') {
        return '{"total_count":10,"workflow_runs":[{"id":1,"status":"completed"}]}'
    }
    if ($joined -match 'branch=test-run%2Ftruncated&per_page=100&page=2') {
        return '{"total_count":10,"workflow_runs":[]}'
    }
    if ($joined -match 'branch=test-run%2Ferror-page2&per_page=100&page=1') {
        $p1 = @(1..100 | ForEach-Object { @{ id = $_; status = 'completed' } })
        return (@{ total_count = 101; workflow_runs = $p1 } | ConvertTo-Json -Compress -Depth 4)
    }
    if ($joined -match 'branch=test-run%2Ferror-page2&per_page=100&page=2') {
        $global:LASTEXITCODE = 1
        $script:NativeStderr = 'HTTP 503'
        return ''
    }
    throw "Unexpected native call in Test-BranchHasActiveRun test: $Exe $joined"
}
$activeP2 = Test-BranchHasActiveRun -Repo org/repo -Branch 'test-run/active-page2'
if ($activeP2.Status -ne 'active' -or $activeP2.RunId -ne '999') { throw "Missed active run on page 2: $($activeP2 | ConvertTo-Json -Compress)" }
$cleanBranch = Test-BranchHasActiveRun -Repo org/repo -Branch 'test-run/clean'
if ($cleanBranch.Status -ne 'none' -or $cleanBranch.CheckedRuns -ne 101) { throw "Wrong clean branch result: $($cleanBranch | ConvertTo-Json -Compress)" }
$truncBranch = Test-BranchHasActiveRun -Repo org/repo -Branch 'test-run/truncated'
if ($truncBranch.Status -ne 'unknown' -or $truncBranch.Reason -notmatch 'incomplete') { throw "Accepted truncated run history: $($truncBranch | ConvertTo-Json -Compress)" }
$errBranch = Test-BranchHasActiveRun -Repo org/repo -Branch 'test-run/error-page2'
if ($errBranch.Status -ne 'unknown') { throw "Accepted failed page 2 as clean: $($errBranch | ConvertTo-Json -Compress)" }

# -NoWait must not issue serial annotation queries or rate-limit lookups across multiple runs.
$script:annotationCalls = 0
$script:rateLimitCalls = 0
function Get-CloudRunState($Repo, $RunId) {
    $script:LastCloudRateLimit = $false
    $script:LastCloudError = ''
    if ($RunId -eq '201') {
        return [pscustomobject]@{ status = 'completed'; conclusion = 'success'; url = 'https://example/201'; attempt = 1; jobs = @([pscustomobject]@{ name = 'lint'; status = 'completed'; conclusion = 'success' }) }
    }
    return [pscustomobject]@{
        status = 'completed'; conclusion = 'cancelled'; url = "https://example/$RunId"; attempt = 1
        jobs = @(
            [pscustomobject]@{ name = 'desktop (macos-latest)'; status = 'completed'; conclusion = 'cancelled'; databaseId = 77; steps = @() },
            [pscustomobject]@{ name = 'test'; status = 'completed'; conclusion = 'failure'; databaseId = 78; steps = @() }
        )
    }
}
function Invoke-Native($Exe, $Arguments) {
    $joined = $Arguments -join ' '
    if ($joined -match 'check-runs/.*/annotations') {
        $script:annotationCalls++
        throw "Unexpected annotation query during -NoWait: $joined"
    }
    if ($joined -match 'rate_limit') {
        $script:rateLimitCalls++
        throw "Unexpected rate_limit lookup during -NoWait: $joined"
    }
    throw "Unexpected native call during -NoWait: $Exe $joined"
}
$noWaitCode = $null
$noWaitOut = (& { $script:noWaitCode = Watch-CloudRuns -Repo org/repo -RunIds @('201', '202', '203') -NoWait -PollSeconds 0 } 6>&1) -join "`n"
if ($script:noWaitCode -ne 1) { throw "Expected exit 1 on cancelled runs with -NoWait, got $($script:noWaitCode)" }
if ($script:annotationCalls -ne 0) { throw "Expected 0 annotation calls during -NoWait, got $($script:annotationCalls)" }
if ($script:rateLimitCalls -ne 0) { throw "Expected 0 rate_limit calls during -NoWait, got $($script:rateLimitCalls)" }
if ($noWaitOut -notmatch 'no-runner annotations not checked with -NoWait') { throw "Expected -NoWait output to note skipped annotation check: $noWaitOut" }

$script:stateCalls = 0
function Get-CloudRunState($Repo, $RunId) {
    $script:stateCalls++
    $script:LastCloudRateLimit = $true
    $script:LastCloudError = 'HTTP 403: API rate limit exceeded; Retry-After: 120'
    return $null
}
$rateLimitOut = (& { $script:noWaitCode = Watch-CloudRuns -Repo org/repo -RunIds @('201', '202') -NoWait -PollSeconds 0 -MaxRateLimitWaitSeconds 1 } 6>&1) -join "`n"
if ($script:noWaitCode -ne 2) { throw "Expected exit 2 on rate-limited -NoWait, got $($script:noWaitCode)" }
if ($script:stateCalls -ne 1) { throw "Expected Watch-CloudRuns to stop on first rate limit, got $($script:stateCalls) state calls" }
if ($script:rateLimitCalls -ne 0) { throw "Expected 0 rate_limit lookups on rate-limited -NoWait, got $($script:rateLimitCalls)" }
if ($rateLimitOut -notmatch 'rate limit' -or $rateLimitOut -notmatch '2m') { throw "Expected rate limit message with retry-after duration: $rateLimitOut" }

# Get-JobDiagnostics stops after the first rate-limited annotation query instead of querying the rest.
$script:annotationCalls = 0
function Invoke-Native($Exe, $Arguments) {
    $script:annotationCalls++
    $global:LASTEXITCODE = 1
    $script:NativeStderr = 'HTTP 403: secondary rate limit'
    return ''
}
$rlJobs = @(
    [pscustomobject]@{ name = 'job1'; conclusion = 'cancelled'; databaseId = 1; steps = @() },
    [pscustomobject]@{ name = 'job2'; conclusion = 'cancelled'; databaseId = 2; steps = @() }
)
$null = @(Get-JobDiagnostics -Repo org/repo -Jobs $rlJobs 3>$null)
if ($script:annotationCalls -ne 1) { throw "Expected Get-JobDiagnostics to stop on rate limit, got $($script:annotationCalls) calls" }

# Get-CloudJobs and Get-JobDiagnostics paginate past the first page and warn on incomplete reads.
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    $script:NativeStderr = ''
    $path = $Arguments[1]
    if ($path -eq 'repos/org/repo/actions/runs/50/jobs?per_page=100') {
        $j1 = @(1..100 | ForEach-Object { @{ name = "job-$_"; conclusion = 'success' } })
        return (@{ total_count = 101; jobs = $j1 } | ConvertTo-Json -Compress -Depth 4)
    }
    if ($path -eq 'repos/org/repo/actions/runs/50/jobs?per_page=100&page=2') {
        return '{"total_count":101,"jobs":[{"name":"job-101","conclusion":"failure"}]}'
    }
    if ($path -eq 'repos/org/repo/actions/runs/51/jobs?per_page=100') {
        return '{"total_count":10,"jobs":[{"name":"job-1","conclusion":"success"}]}'
    }
    if ($path -eq 'repos/org/repo/actions/runs/51/jobs?per_page=100&page=2') {
        return '{"total_count":10,"jobs":[]}'
    }
    if ($path -eq 'repos/org/repo/actions/runs/52/jobs?per_page=100') {
        $j1 = @(1..100 | ForEach-Object { @{ name = "job-$_"; conclusion = 'success' } })
        return (@{ total_count = 101; jobs = $j1 } | ConvertTo-Json -Compress -Depth 4)
    }
    if ($path -eq 'repos/org/repo/actions/runs/52/jobs?per_page=100&page=2') {
        $global:LASTEXITCODE = 1
        $script:NativeStderr = 'HTTP 429'
        return ''
    }
    if ($path -eq 'repos/org/repo/check-runs/81/annotations?per_page=100&page=1') {
        $a1 = @(1..100 | ForEach-Object { @{ message = "note $_" } })
        return (ConvertTo-Json $a1 -Compress -Depth 4)
    }
    if ($path -eq 'repos/org/repo/check-runs/81/annotations?per_page=100&page=2') {
        return '[{"message":"The job was not acquired by Runner of type hosted"}]'
    }
    if ($path -eq 'repos/org/repo/check-runs/82/annotations?per_page=100&page=1') {
        $a1 = @(1..100 | ForEach-Object { @{ message = "keep $_" } })
        return (ConvertTo-Json $a1 -Compress -Depth 4)
    }
    if ($path -eq 'repos/org/repo/check-runs/82/annotations?per_page=100&page=2') {
        $global:LASTEXITCODE = 1
        $script:NativeStderr = 'HTTP 502'
        return ''
    }
    throw "Unexpected pagination request: $path"
}
$pagedJobs = @(Get-CloudJobs org/repo 50)
if ($pagedJobs.Count -ne 101 -or $pagedJobs[-1].name -cne 'job-101') { throw "Missed job on page 2: count=$($pagedJobs.Count)" }
$truncWarns = @()
$truncJobs = @(Get-CloudJobs org/repo 51 3>&1 | ForEach-Object { if ($_ -is [System.Management.Automation.WarningRecord]) { $truncWarns += $_.Message } else { $_ } })
if ($truncJobs.Count -ne 1 -or ($truncWarns -join ' ') -notmatch 'Incomplete pagination' -or $script:LastCloudError -notmatch 'Incomplete pagination') {
    throw "Did not warn on incomplete job pagination: warns=$($truncWarns -join ';') err=$script:LastCloudError"
}
$rlWarns = @()
$rlPage2Jobs = @(Get-CloudJobs org/repo 52 3>&1 | ForEach-Object { if ($_ -is [System.Management.Automation.WarningRecord]) { $rlWarns += $_.Message } else { $_ } })
if ($rlPage2Jobs.Count -ne 0 -or !$script:LastCloudRateLimit -or ($rlWarns -join ' ') -notmatch 'Rate limited') {
    throw "Page-2 rate limit must clear partial jobs and flag rate limit: count=$($rlPage2Jobs.Count) rl=$script:LastCloudRateLimit warns=$($rlWarns -join ';')"
}
$p2Diag = Get-JobDiagnostics -Repo org/repo -Jobs @((New-Job 'mac' 'cancelled' '' 81))
if (-not $p2Diag.Incomplete -or ($p2Diag.Missed.Name -join ',') -cne 'mac') {
    throw "Missed no-runner annotation on page 2: $($p2Diag | ConvertTo-Json -Compress -Depth 4)"
}
$p2AnnWarns = @()
$p2AnnDiag = $null
$null = & { $script:p2AnnDiag = Get-JobDiagnostics -Repo org/repo -Jobs @((New-Job 'linux' 'failure' 'r1' 82)) } 3>&1 | ForEach-Object { if ($_ -is [System.Management.Automation.WarningRecord]) { $p2AnnWarns += $_.Message } }
if (@($script:p2AnnDiag.Failed[0].Notes).Count -ne 100 -or ($p2AnnWarns -join ' ') -notmatch 'page 2') {
    throw "Expected page 1 annotations kept and page 2 warning: count=$(@($script:p2AnnDiag.Failed[0].Notes).Count) warns=$($p2AnnWarns -join ';')"
}

# Missing runs must not hang.
function Get-CloudRunState($Repo, $RunId) {
    $script:LastCloudRateLimit = $false
    $script:LastCloudError = 'HTTP 404: Not Found'
    return $null
}
if ((Watch-CloudRuns -Repo org/repo -RunIds @('101','102') -NoWait -PollSeconds 0 6>$null) -ne 1) {
    throw 'Missing runs counted as still pending'
}
function Invoke-Native($Exe, $Arguments) {
    $global:LASTEXITCODE = 0
    return '[{"databaseId":1,"displayTitle":"other"},{"databaseId":2,"displayTitle":"expected"}]'
}
$found = Find-RunIdByKey -Repo org/repo -Workflow tests.yml -RunKey expected -Branch fixture -MaxAttempts 1 -NoSleep
if ($found.RunId -ne '2') { throw 'Did not find exact dispatch key' }
$absent = Find-RunIdByKey -Repo org/repo -Workflow tests.yml -RunKey missing -Branch fixture -MaxAttempts 1 -NoSleep
if ($absent.RunId) { throw 'Adopted a different dispatch' }

# A lost dispatch response must recover the same run without sending a second request.
& {
    $script:dispatches = 0
    function Start-Sleep($Seconds) {}
    function Invoke-Native($Exe, $Arguments) {
        if ($Arguments[0] -eq 'workflow') {
            if ($Arguments -notcontains 'run_key=expected' -or $Arguments -notcontains 'suites=test') { throw "Missing input: $Arguments" }
            $script:dispatches++
            $global:LASTEXITCODE = 1
            $script:NativeStderr = 'unexpected EOF'
            return
        }
        if ($Arguments[1] -ne 'list' -or $Arguments[-1] -ne 'fixture') { throw "Wrong lookup: $Arguments" }
        $global:LASTEXITCODE = 0
        return '[{"databaseId":2,"displayTitle":"expected"}]'
    }
    $found = Start-CloudWorkflow org/repo tests.yml fixture expected @('suites=test') -Branch fixture -Limit 5
    if ($found.RunId -ne '2' -or $script:dispatches -ne 1) { throw 'Did not recover the existing dispatch' }
}

# Local check-rust.ps1 pass recording and missing-check warning.
. (Join-Path $PSScriptRoot 'native.ps1')
$rustFixture = Join-Path ([IO.Path]::GetTempPath()) ('tachyon-rustcheck-' + [guid]::NewGuid().ToString('N'))
try {
    $null = New-Item -ItemType Directory -Path $rustFixture
    GitStep $rustFixture init --quiet --initial-branch=main
    New-Item -ItemType Directory -Path (Join-Path $rustFixture 'src') | Out-Null
    Set-Content (Join-Path $rustFixture 'src/lib.rs') 'pub fn a() {}'
    GitStep $rustFixture add src/lib.rs
    GitStep $rustFixture commit --quiet -m base
    GitStep $rustFixture update-ref refs/remotes/origin/main HEAD
    Set-Content (Join-Path $rustFixture 'src/lib.rs') 'pub fn b() {}'
    GitStep $rustFixture commit --quiet -am change
    $commitSha = "$(Invoke-Native git @('-C', $rustFixture, 'rev-parse', 'HEAD'))".Trim()
    $treeSha = Get-CodeTreeHash -RepoRoot $rustFixture -Head $commitSha
    if (-not (Test-HasRustChanges -RepoRoot $rustFixture -Commit $commitSha)) { throw 'Missed Rust change' }
    if (Test-PassingRustCheck -RepoRoot $rustFixture -Tree $treeSha) { throw 'False passing check' }
    $warnOut = (Show-MissingRustCheckWarning -RepoRoot $rustFixture -Commit $commitSha -Tree $treeSha 6>&1) -join "`n"
    if (-not $warnOut) { throw 'Expected a warning before local check-rust pass was recorded' }
    Add-PassingRustCheck -RepoRoot $rustFixture -Tree $treeSha
    if (-not (Test-PassingRustCheck -RepoRoot $rustFixture -Tree $treeSha)) { throw 'Did not record passing check' }
    $afterOut = (Show-MissingRustCheckWarning -RepoRoot $rustFixture -Commit $commitSha -Tree $treeSha 6>&1) -join "`n"
    if ($afterOut) { throw "Warned after pass was recorded: $afterOut" }
} finally {
    if (Test-Path -LiteralPath $rustFixture) { Remove-Item -LiteralPath $rustFixture -Recurse -Force }
}

# check-rust.ps1 runs rustfmt at Normal priority and check/clippy at BelowNormal, and -AutoFmt runs both.
$fmtDry = (& (Join-Path $PSScriptRoot 'check-rust.ps1') -FmtCheck -DryRun 6>&1) -join "`n"
if ($fmtDry -notmatch 'rust fmt --check \(Normal\)') { throw "rustfmt must run at Normal priority: $fmtDry" }
$checkDry = (& (Join-Path $PSScriptRoot 'check-rust.ps1') -NoFmt -DryRun 6>&1) -join "`n"
if ($checkDry -notmatch 'rust check \(BelowNormal\)') { throw "rust check must stay at BelowNormal priority: $checkDry" }
$autoFmtDry = (& (Join-Path $PSScriptRoot 'check-rust.ps1') -AutoFmt -DryRun 6>&1) -join "`n"
if ($autoFmtDry -notmatch 'rust fmt \(Normal\)' -or $autoFmtDry -notmatch 'rust check \(BelowNormal\)') {
    throw "AutoFmt must run fmt then check in one pass: $autoFmtDry"
}
$shortDry = (& (Join-Path $PSScriptRoot 'check-rust.ps1') -NoFmt -Short -Clippy -DryRun 6>&1) -join "`n"
if ($shortDry -notmatch 'clippy --all-targets.*--message-format=short -- -D warnings') {
    throw "-Short must pass --message-format=short before --: $shortDry"
}

# CI exits with the last native exit code, which is the 1 of the merge that conflicted.
$global:LASTEXITCODE = 0
