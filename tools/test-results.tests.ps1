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
