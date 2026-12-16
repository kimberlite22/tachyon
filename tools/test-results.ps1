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
