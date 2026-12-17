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
