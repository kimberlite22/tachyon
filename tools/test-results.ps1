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
    foreach ($name in 'lint','test','desktop (ubuntu-latest)','desktop (macos-latest)','summary') {
        $job = @($Run.jobs | Where-Object { $_.name -ceq $name })
        if ($job.Count -ne 1 -or $job[0].conclusion -ne 'success') { return $false }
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
