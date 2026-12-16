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
