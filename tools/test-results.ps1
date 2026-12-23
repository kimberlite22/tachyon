# GitHub can cancel a job before its first step. Such jobs have no log or summary artifact.
function Show-FailedJobs {
    param([string]$Repo, [string]$RunId)
    try {
        $json = Invoke-Native gh @('api', "repos/$Repo/actions/runs/$RunId/jobs?per_page=100")
        if ($LASTEXITCODE -ne 0) { throw $script:NativeStderr }
        foreach ($job in ($json | ConvertFrom-Json).jobs) {
            if ($job.conclusion -in 'success', 'skipped', 'neutral') { continue }
            Write-Host "$($job.name) $($job.conclusion) $($job.html_url)" -ForegroundColor Yellow
            if ($job.check_run_url -notmatch '/check-runs/(\d+)$') { continue }
            $notes = Invoke-Native gh @('api', "repos/$Repo/check-runs/$($Matches[1])/annotations")
            if ($LASTEXITCODE -ne 0) {
                Write-Warning "Could not read annotations for $($job.name): $script:NativeStderr"
                continue
            }
            $annotations = $notes | ConvertFrom-Json
            foreach ($note in ($annotations | Select-Object -First 5)) {
                $message = ("$($note.message)" -replace '[\x00-\x1f]+', ' ').Trim()
                if ($message.Length -gt 400) { $message = $message.Substring(0, 400) + '...' }
                Write-Host "  $($note.annotation_level) $message"
            }
        }
    } catch {
        Write-Warning "Could not read job diagnostics for run $RunId. $_"
    }
}

function Test-PassingLog {
    param([string]$Summary, [string]$BaseName)
    # Keep unknown logs and failed download attempts when a report is incomplete.
    return $Summary -match ("(?m)^" + [regex]::Escape($BaseName) + "(?: check)? PASS\b")
}

# Compare only unique full Rust test names. A passing test on main cannot
# establish why another commit failed or substitute for checking that commit.
function Get-RecheckedTestNames {
    param([string]$FailedLog, [string]$PassingLog)
    $pattern = '(?m)^test ([a-zA-Z0-9_]+(?:::[a-zA-Z0-9_]+)+) \.\.\. (ok|FAILED|ignored)\r?$'
    $failed = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($match in [regex]::Matches($FailedLog, $pattern)) {
        $name = $match.Groups[1].Value
        if (!$seen.Add($name)) { [void]$failed.Remove($name) }
        elseif ($match.Groups[2].Value -ceq 'FAILED') { [void]$failed.Add($name) }
    }
    $passed = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $seen.Clear()
    foreach ($match in [regex]::Matches($PassingLog, $pattern)) {
        $name = $match.Groups[1].Value
        if (!$failed.Contains($name)) { continue }
        if (!$seen.Add($name)) { [void]$passed.Remove($name) }
        elseif ($match.Groups[2].Value -ceq 'ok') { [void]$passed.Add($name) }
    }
    $passed | Sort-Object -CaseSensitive
}

function Show-MainTestBaseline {
    param([string]$Repo, [long]$FailedNumber, [string]$Report)
    try {
        if ($FailedNumber -lt 1) { throw 'Missing workflow run number.' }
        $log = Join-Path $Report 'test.log'
        $failedText = if (Test-Path -LiteralPath $log -PathType Leaf) { [IO.File]::ReadAllText($log) }
        $list = Invoke-Native gh @('run','list','--repo',$Repo,'--workflow','tests.yml','--event','push',
            '--branch','main','--status','success','--limit','5','--json','databaseId,number,headSha')
        if ($LASTEXITCODE) { throw $script:NativeStderr }
        $prior = $false
        $later = $false
        foreach ($candidate in (($list | ConvertFrom-Json) | Sort-Object number -Descending)) {
            $id = [string]$candidate.databaseId
            $sha = [string]$candidate.headSha
            $number = [long]$candidate.number
            if ($id -notmatch '^\d+$' -or $sha -cnotmatch '^[a-f0-9]{40}$' -or $number -lt 1 -or $number -eq $FailedNumber) { continue }
            $before = $number -lt $FailedNumber
            if (($before -and $prior) -or (!$before -and ($later -or !$failedText))) { continue }
            $meta = Invoke-Native gh @('run','view',$id,'--repo',$Repo,'--json','headSha,jobs,status,conclusion,url')
            if ($LASTEXITCODE) { continue }
            $state = $meta | ConvertFrom-Json
            $folder = Join-Path $Report "main-$id"
            Invoke-Native gh @('run','download',$id,'--repo',$Repo,'--name','test-report','--dir',$folder) | Out-Null
            $path = Join-Path $folder 'source.json'
            if ($LASTEXITCODE -or !(Test-Path -LiteralPath $path -PathType Leaf)) { continue }
            $source = [IO.File]::ReadAllText($path) | ConvertFrom-Json
            if ($source.commit -cne $sha -or !(Test-CompleteSourcePass $state $source $sha $source.tree)) { continue }
            if ($before) {
                Write-Host "Previous passing main run: commit $sha, tree $($source.tree) $($state.url)"
                $prior = $true
            } else {
                $later = $true
                $path = Join-Path $folder 'test.log'
                if (!(Test-Path -LiteralPath $path -PathType Leaf)) { continue }
                $names = @(Get-RecheckedTestNames $failedText ([IO.File]::ReadAllText($path)))
                if ($names.Count) {
                    Write-Host "Also checked on later main $sha, tree $($source.tree) $($state.url)"
                    $names | Select-Object -First 10 | ForEach-Object { Write-Host "  Failed here, passed on later main: $_" }
                    Write-Host 'The failed run still requires verification on its own source.'
                }
            }
        }
        if (!$prior) { Write-Host 'No previous full main pass verified among the last five successful pushes.' }
    } catch {
        Write-Warning "Could not verify a passing main baseline. $_"
    }
}

# A PR checks a merge preview. Its head SHA alone does not identify the files under test.
function Test-CompleteSourcePass {
    param($Run, $Source, [string]$Head, [string]$Tree)
    if ($Head -cnotmatch '^[0-9a-f]{40}$' -or $Tree -cnotmatch '^[0-9a-f]{40}$' -or
        $Run.headSha -cne $Head -or $Source.tree -cne $Tree -or $Run.status -ne 'completed' -or
        $Run.conclusion -ne 'success' -or $Source.commit -cnotmatch '^[0-9a-f]{40}$') { return $false }
    $desktopRequired = $true
    if ($null -ne $Source.desktop_required) { $desktopRequired = [bool]$Source.desktop_required }
    foreach ($name in 'lint','test','summary') {
        $job = @($Run.jobs | Where-Object { $_.name -ceq $name })
        if ($job.Count -ne 1 -or $job[0].conclusion -ne 'success') { return $false }
    }
    if (-not $desktopRequired) {
        $gate = @($Run.jobs | Where-Object { $_.name -ceq 'changes' })
        if ($gate.Count -ne 1 -or $gate[0].conclusion -ne 'success') { return $false }
    }
    foreach ($name in 'desktop (ubuntu-latest)','desktop (macos-latest)') {
        $job = @($Run.jobs | Where-Object { $_.name -ceq $name })
        if ($desktopRequired) {
            if ($job.Count -ne 1 -or $job[0].conclusion -ne 'success') { return $false }
        } elseif ($job.Count -gt 1 -or ($job.Count -eq 1 -and $job[0].conclusion -notin 'success', 'skipped')) {
            return $false
        }
    }
    return $true
}

function Find-CompleteSourcePass {
    param([string]$Repo, [string]$Head, [string]$Tree)
    $list = Invoke-Native gh @('run','list','--repo',$Repo,'--workflow','tests.yml','--commit',$Head,
        '--status','success','--limit','5','--json','databaseId,event,headSha')
    if ($LASTEXITCODE -ne 0) { throw "Cannot list completed runs: $script:NativeStderr" }
    $runs = $list | ConvertFrom-Json
    foreach ($run in $runs) {
        if ($run.headSha -cne $Head -or $run.event -notin 'pull_request','workflow_dispatch','push') { continue }
        $id = [string]$run.databaseId
        if ($id -notmatch '^\d+$') { continue }
        $meta = Invoke-Native gh @('run','view',$id,'--repo',$Repo,'--json','headSha,jobs,status,conclusion,url')
        if ($LASTEXITCODE -ne 0) { continue }
        $state = $meta | ConvertFrom-Json
        $dir = Join-Path ([IO.Path]::GetTempPath()) ('tachyon-evidence-' + [guid]::NewGuid().ToString('N'))
        try {
            Invoke-Native gh @('run','download',$id,'--repo',$Repo,'--name','test-report','--dir',$dir) | Out-Null
            $path = Join-Path $dir 'source.json'
            if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $path -PathType Leaf)) { continue }
            $source = [IO.File]::ReadAllText($path) | ConvertFrom-Json
            if (Test-CompleteSourcePass $state $source $Head $Tree) {
                return [pscustomobject]@{ RunId=$id; Url=$state.url; Commit=$source.commit; Tree=$source.tree; Base=$source.base }
            }
        } finally {
            if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
        }
    }
}

function Get-CloudRun {
    param([string]$Repo, [string]$RunId)
    $json = Invoke-Native gh @('api', "repos/$Repo/actions/runs/$RunId")
    if ($LASTEXITCODE -ne 0) { return $null }
    return $json | ConvertFrom-Json
}

# The jobs of the newest attempt. A job that still `needs` another one is not listed yet.
function Get-CloudJobs {
    param([string]$Repo, [string]$RunId)
    $json = Invoke-Native gh @('api', "repos/$Repo/actions/runs/$RunId/jobs?per_page=100")
    if ($LASTEXITCODE -ne 0) { return }
    ($json | ConvertFrom-Json).jobs
}

function Format-JobState {
    param([object[]]$Jobs)
    $groups = [ordered]@{ 'done' = @(); 'running' = @(); 'waiting for a runner' = @() }
    foreach ($job in $Jobs) {
        if (!$job) { continue }
        if ($job.status -eq 'completed') { $groups['done'] += "$($job.name) $($job.conclusion)" }
        elseif ($job.status -eq 'in_progress') { $groups['running'] += $job.name }
        else { $groups['waiting for a runner'] += $job.name }
    }
    @($groups.Keys | Where-Object { $groups[$_].Count } | ForEach-Object { "${_}: $($groups[$_] -join ', ')" }) -join '; '
}

# GitHub cancels a job that no hosted runner takes within about 15 minutes. It then has no runner,
# no steps and a note saying so. A job someone cancelled while it waited has no such note.
function Get-NoRunnerJobs {
    param([string]$Repo, [object[]]$Jobs)
    foreach ($job in $Jobs) {
        if (!$job -or $job.conclusion -notin 'cancelled', 'failure' -or $job.runner_name -or @($job.steps).Count) { continue }
        if ($job.check_run_url -notmatch '/check-runs/(\d+)$') { continue }
        $notes = Invoke-Native gh @('api', "repos/$Repo/check-runs/$($Matches[1])/annotations")
        if ($LASTEXITCODE -ne 0) {
            Write-Host "Could not read why $($job.name) got no runner: $script:NativeStderr" -ForegroundColor Yellow
            continue
        }
        if (@($notes | ConvertFrom-Json | Where-Object { $_.message -match 'not acquired by Runner' }).Count) { $job }
    }
}

# Jobs that ran and did not pass. `summary` only repeats the others.
function Get-BrokenJobs {
    param([object[]]$Jobs, [object[]]$NoRunner)
    $skip = @($NoRunner | ForEach-Object { $_.name }) + 'summary'
    $Jobs | Where-Object { $_ -and $_.conclusion -notin 'success', 'skipped', 'neutral' -and $_.name -notin $skip }
}

# Waits for attempt $Attempt of the run, printing each job as it finishes and once a minute what
# the rest is doing.
function Wait-CloudRun {
    param(
        [string]$Repo, [string]$RunId, [int]$Attempt = 1,
        [hashtable]$Seen = @{}, [int]$PollSeconds = 15
    )
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $lastMinute = 0
    $errors = 0
    while ($true) {
        $run = Get-CloudRun $Repo $RunId
        if (!$run) {
            $errors++
            if ($errors % 8 -eq 0) { Write-Host "  Still cannot query run $RunId : $script:NativeStderr" -ForegroundColor Yellow }
            Start-Sleep -Seconds $PollSeconds
            continue
        }
        $errors = 0
        # Right after a rerun GitHub can still answer with the finished first attempt.
        $current = [int]$run.run_attempt -ge $Attempt
        if ($current) {
            $jobs = @(Get-CloudJobs $Repo $RunId)
            foreach ($job in $jobs) {
                if (!$job -or $job.status -ne 'completed') { continue }
                $key = "$($job.name)|$($job.completed_at)"
                if ($Seen.ContainsKey($key)) { continue }
                $Seen[$key] = $true
                Write-Host "  $($job.name) $($job.conclusion)"
            }
            if ($run.status -eq 'completed') { return }
            $minute = [int][Math]::Floor($watch.Elapsed.TotalMinutes)
            if ($minute -gt $lastMinute) {
                $lastMinute = $minute
                $state = Format-JobState $jobs
                # The job list can fail to load for a moment while the run itself answers.
                if (!$state) { $state = "status=$($run.status)" }
                Write-Host ("  [{0}m] {1} ({2})" -f $minute, $state, $run.html_url)
            }
        }
        Start-Sleep -Seconds $PollSeconds
    }
}

# Reruns the failed and cancelled jobs of a finished run. Jobs that passed are kept.
function Start-CloudRerun {
    param([string]$Repo, [string]$RunId)
    Invoke-Native gh @('run', 'rerun', $RunId, '--repo', $Repo, '--failed') | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Could not rerun run $RunId : $script:NativeStderr" -ForegroundColor Yellow
        return $false
    }
    return $true
}

# Waits for a run to end. When all that went wrong is that GitHub gave a job no runner, reruns it
# once. A run that is already on a later attempt is not rerun again.
function Complete-CloudRun {
    param([string]$Repo, [string]$RunId, [switch]$NoRetry, [int]$PollSeconds = 15)
    $seen = @{}
    Wait-CloudRun -Repo $Repo -RunId $RunId -Seen $seen -PollSeconds $PollSeconds
    if ($NoRetry) { return }
    $run = Get-CloudRun $Repo $RunId
    if (!$run -or [int]$run.run_attempt -ne 1 -or $run.conclusion -eq 'success') { return }
    $jobs = @(Get-CloudJobs $Repo $RunId)
    $missed = @(Get-NoRunnerJobs -Repo $Repo -Jobs $jobs)
    if (!$missed.Count -or @(Get-BrokenJobs -Jobs $jobs -NoRunner $missed).Count) { return }
    $names = ($missed | ForEach-Object { $_.name }) -join ', '
    Write-Host "GitHub gave no runner to $names. Rerunning once; jobs that passed are kept." -ForegroundColor Yellow
    if (Start-CloudRerun $Repo $RunId) {
        Wait-CloudRun -Repo $Repo -RunId $RunId -Attempt 2 -Seen $seen -PollSeconds $PollSeconds
    }
}

# Runs $Work. $OnInterrupt runs only when it is stopped from outside (Ctrl+C), not when it
# returns or throws. A killed process runs neither.
function Invoke-Interruptible {
    param([scriptblock]$Work, [scriptblock]$OnInterrupt)
    $ended = $false
    try {
        & $Work
        $ended = $true
    } catch {
        $ended = $true
        throw
    } finally {
        if (!$ended) { & $OnInterrupt }
    }
}

# Copies the screenshots the headless UI tests drew into $Directory.
function Save-TestShots {
    param([string]$Repo, [string]$RunId, [string]$Directory)
    $download = Join-Path ([IO.Path]::GetTempPath()) ('tachyon-shots-' + [guid]::NewGuid().ToString('N'))
    try {
        Invoke-Native gh @('run', 'download', $RunId, '--repo', $Repo, '--name', 'result-test', '--dir', $download) | Out-Null
        if ($LASTEXITCODE -ne 0) {
            Write-Host "No screenshots: run $RunId has no result-test artifact. $script:NativeStderr" -ForegroundColor Yellow
            return
        }
        $shots = Join-Path $download 'shots'
        $files = @(if (Test-Path -LiteralPath $shots) { Get-ChildItem -LiteralPath $shots -Recurse -File })
        if (!$files.Count) {
            Write-Host "No screenshots in run $RunId." -ForegroundColor Yellow
            return
        }
        $null = New-Item -ItemType Directory -Force -Path $Directory
        Copy-Item -Path (Join-Path $shots '*') -Destination $Directory -Recurse -Force
        Write-Host "Saved $($files.Count) screenshots to $((Resolve-Path -LiteralPath $Directory).Path)"
    } finally {
        if (Test-Path -LiteralPath $download) { Remove-Item -LiteralPath $download -Recurse -Force }
    }
}

# Says what origin/main changed under this branch. Returns the tree of the two merged, or
# nothing when they conflict or cannot be compared.
function Get-MainMerge {
    param([string]$RepoRoot, [string]$Commit)
    Invoke-Native git @('-C', $RepoRoot, 'fetch', '--quiet', 'origin', 'main') | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Could not fetch origin/main, comparing with the last fetched one. $script:NativeStderr" -ForegroundColor Yellow
    }
    $main = "$(Invoke-Native git @('-C', $RepoRoot, 'rev-parse', 'origin/main'))".Trim()
    $base = "$(Invoke-Native git @('-C', $RepoRoot, 'merge-base', $Commit, $main))".Trim()
    if (!$main -or !$base) {
        Write-Host 'Could not compare with origin/main.' -ForegroundColor Yellow
        return
    }
    $merged = @(Invoke-Native git @('-C', $RepoRoot, 'merge-tree', '--write-tree', '--name-only', '--no-messages', $Commit, $main))
    $code = $LASTEXITCODE
    if ($code -eq 1) {
        $files = @($merged | Select-Object -Skip 1 | Where-Object { $_ })
        Write-Host "WARNING: origin/main $($main.Substring(0, 8)) conflicts with this branch in $($files -join ', '). Rebase before relying on this run." -ForegroundColor Yellow
        return
    }
    if ($code -ne 0) {
        Write-Host "Could not try a merge with origin/main: $script:NativeStderr" -ForegroundColor Yellow
        return
    }
    $theirs = @(Invoke-Native git @('-C', $RepoRoot, 'diff', '--name-only', $base, $main))
    $ours = @(Invoke-Native git @('-C', $RepoRoot, 'diff', '--name-only', $base, $Commit))
    $both = @($ours | Where-Object { $_ -and $theirs -ccontains $_ })
    [pscustomobject]@{ Main = $main; Tree = "$($merged[0])".Trim(); Both = $both }
}

# The files whose strings reach agents as tool text or refusals.
$script:AgentTextPaths = @('src/mcp.rs', 'src/mcp', 'src/app/agent.rs', 'src/app/approval.rs',
    'tools/tachyon-stdio.mjs', 'tools/desk/Mcp.cs', ':(exclude)src/mcp/agent/tests.rs')

# The changed lines of those files that quote a phrase. It only lists them: a string it cannot
# see, such as one spread over lines without a space on this one, is not listed.
function Get-AgentTextChanges {
    param([string]$RepoRoot, [string]$Base, [string]$Commit)
    $diff = @(Invoke-Native git (@('-C', $RepoRoot, 'diff', '--unified=0', $Base, $Commit, '--') + $script:AgentTextPaths))
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Could not list changed agent text: $script:NativeStderr" -ForegroundColor Yellow
        return
    }
    $quoted = '"[^"]*[A-Za-z] [^"]*"|''[^'']*[A-Za-z] [^'']*''|`[^`]*[A-Za-z] [^`]*`'
    $file = ''
    $named = ''
    foreach ($line in $diff) {
        if ($line -match '^diff --git a/\S+ b/(\S+)') { $file = $Matches[1]; continue }
        # A comment is not something an agent reads.
        if ($line -cnotmatch '^[+-](?![+-]{2} )' -or $line -match '^[+-]\s*(//|#)' -or $line -notmatch $quoted) { continue }
        if ($file -cne $named) { $named = $file; $file }
        '  ' + $line.Substring(0, 1) + ' ' + $line.Substring(1).Trim()
    }
}
