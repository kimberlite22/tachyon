function Get-OriginRepo {
    param([string]$RepoRoot)
    foreach ($tool in 'git', 'gh') {
        if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
            throw "$tool is not installed or not on PATH."
        }
    }
    $url = Invoke-Native git @('-C', $RepoRoot, 'remote', 'get-url', 'origin')
    if ($LASTEXITCODE -ne 0 -or -not $url) { throw "Git remote origin is not configured. $script:NativeStderr" }
    if ($url.Trim() -match 'github\.com[:/]([^/]+/[^/.]+?)(?:\.git)?$') { return $Matches[1] }
    throw "Could not parse GitHub owner/repo from origin URL: $url"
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
    param($Run, $Source, [string]$Head, [string]$Tree, [switch]$RequireMacOS)
    if ($Head -cnotmatch '^[0-9a-f]{40}$' -or $Tree -cnotmatch '^[0-9a-f]{40}$' -or
        $Run.headSha -cne $Head -or $Source.tree -cne $Tree -or $Run.status -ne 'completed' -or
        $Run.conclusion -ne 'success' -or $Source.commit -cnotmatch '^[0-9a-f]{40}$') { return $false }
    foreach ($name in 'lint','test','tools','desktop (ubuntu-latest)','summary') {
        $job = @($Run.jobs | Where-Object { $_.name -ceq $name })
        if ($job.Count -ne 1 -or $job[0].conclusion -ne 'success') { return $false }
    }
    $mac = @($Run.jobs | Where-Object { $_.name -ceq 'desktop (macos-latest)' })
    if ($mac.Count -ne 1) { return $false }
    $macOptional = (-not $RequireMacOS) -and $Source.PSObject.Properties['macos_checked'] -and ($Source.macos_checked -eq $false)
    if ($mac[0].conclusion -ne 'success' -and -not ($macOptional -and $mac[0].conclusion -eq 'skipped')) { return $false }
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
                $macJob = @($state.jobs | Where-Object { $_.name -ceq 'desktop (macos-latest)' })
                $macChecked = $macJob[0].conclusion -eq 'success'
                return [pscustomobject]@{ RunId=$id; Url=$state.url; Commit=$source.commit; Tree=$source.tree; Base=$source.base; MacOSChecked=$macChecked }
            }
        } finally {
            if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
        }
    }
}

$script:LastCloudRateLimit = $false
$script:LastCloudError = ''

function Format-Duration {
    param([double]$Seconds)
    $s = [int][Math]::Max(0, [Math]::Ceiling($Seconds))
    if ($s -lt 60) { return "${s}s" }
    if ($s -lt 3600) {
        $m = [int][Math]::Floor($s / 60)
        $r = $s % 60
        if ($r -eq 0) { return "${m}m" }
        return "${m}m ${r}s"
    }
    $h = [int][Math]::Floor($s / 3600)
    $m = [int][Math]::Floor(($s % 3600) / 60)
    return "${h}h ${m}m"
}

function Test-GitHubRateLimit {
    param([string]$Text)
    if ([string]::IsNullOrWhiteSpace($Text)) { return $false }
    return ($Text -match '(?i)secondary rate limit|API rate limit exceeded|rate limit exceeded|abuse detection|Too Many Requests|\bHTTP 429\b') -or
        ($Text -match '(?i)\bHTTP 403\b' -and $Text -match '(?i)rate limit|quota|exceeded')
}

function Test-TransientGitHubError {
    param([string]$Text)
    if ([string]::IsNullOrWhiteSpace($Text)) { return $false }
    return $Text -match '(?i)TLS handshake timeout|i/o timeout|connection reset|connection refused|unexpected EOF|\bEOF\b|temporary failure|no such host|dial tcp|server misbehaving|Client\.Timeout|\bHTTP 50[0234]\b|bad gateway|service unavailable|gateway timeout|stream error|INTERNAL_ERROR|GOAWAY|network is unreachable|socket'
}

function Test-AmbiguousDispatchError {
    param([string]$Text)
    if ([string]::IsNullOrWhiteSpace($Text)) { return $false }
    if (Test-GitHubRateLimit $Text) { return $false }
    if ($Text -match '(?i)TLS handshake timeout|no such host|dial tcp|connection refused|network is unreachable') { return $false }
    return Test-TransientGitHubError $Text
}

function Get-GitHubRetryAfterSeconds {
    param(
        [string]$Text,
        [datetimeoffset]$Now = [datetimeoffset]::UtcNow
    )
    if ([string]::IsNullOrWhiteSpace($Text)) { return $null }
    if ($Text -match '(?i)retry-after["'']?\s*[:=]\s*(\d+)') {
        return [int][Math]::Max(1, [long]$Matches[1])
    }
    if ($Text -match '(?i)x-ratelimit-reset["'']?\s*[:=]\s*(\d+)') {
        $reset = [datetimeoffset]::FromUnixTimeSeconds([long]$Matches[1])
        return [int][Math]::Max(1, [Math]::Ceiling(($reset - $Now).TotalSeconds))
    }
    return $null
}

function Get-GitHubRateLimitStatus {
    param(
        [string]$Stderr,
        [datetimeoffset]$Now = [datetimeoffset]::UtcNow,
        [switch]$LocalOnly
    )
    $info = [pscustomobject]@{
        IsSecondary = $Stderr -match '(?i)secondary rate limit|abuse detection|Too Many Requests|\bHTTP 429\b'
        Remaining = $null
        Limit = $null
        ResetUtc = $null
        RetryAfterSeconds = Get-GitHubRetryAfterSeconds -Text $Stderr -Now $Now
    }
    if ($LocalOnly) { return $info }
    try {
        $raw = Invoke-Native gh @('api', 'rate_limit')
        if ($LASTEXITCODE -eq 0 -and $raw) {
            $parsed = ($raw -join "`n") | ConvertFrom-Json
            $core = $parsed.resources.core
            if ($core) {
                if ($null -ne $core.remaining) { $info.Remaining = [int]$core.remaining }
                if ($null -ne $core.limit) { $info.Limit = [int]$core.limit }
                if ($null -ne $core.reset) { $info.ResetUtc = [datetimeoffset]::FromUnixTimeSeconds([long]$core.reset) }
                if ($info.Remaining -gt 0) { $info.IsSecondary = $true }
            }
        }
    } catch {}
    return $info
}

function Get-RateLimitWaitSeconds {
    param(
        $Info,
        [int]$Attempt = 1,
        [int]$MaxWaitSeconds = 1200,
        [datetimeoffset]$Now = [datetimeoffset]::UtcNow,
        [switch]$NoJitter
    )
    if ($Info -and $Info.RetryAfterSeconds -and $Info.RetryAfterSeconds -gt 0) {
        $base = [double]$Info.RetryAfterSeconds
    } elseif ($Info -and -not $Info.IsSecondary -and $Info.ResetUtc) {
        $base = [Math]::Max(5.0, [Math]::Ceiling(($Info.ResetUtc - $Now).TotalSeconds) + 2.0)
    } else {
        $base = 60.0 * [Math]::Pow(2, [Math]::Min(2, [Math]::Max(0, $Attempt - 1)))
    }
    if ($base -gt $MaxWaitSeconds) { return $null }
    $seconds = $base
    if (-not $NoJitter) {
        $seconds = $base * (1.0 + ((Get-Random -Minimum 0 -Maximum 201) / 1000.0))
    }
    return [int][Math]::Min($MaxWaitSeconds, [Math]::Max(1, [Math]::Ceiling($seconds)))
}

function Format-RateLimitMessage {
    param(
        $Info,
        [string]$Action = 'GitHub request',
        [int]$WaitSeconds = 0,
        [datetimeoffset]$Now = [datetimeoffset]::UtcNow
    )
    if ($Info -and $Info.IsSecondary) {
        $msg = "GitHub secondary rate limit during $Action"
        if ($null -ne $Info.Remaining -and $null -ne $Info.Limit) {
            $msg += " (core quota shows $($Info.Remaining)/$($Info.Limit) left; secondary limits do not appear in remaining)"
        }
        if ($Info.ResetUtc) {
            $msg += ", core resets at $($Info.ResetUtc.UtcDateTime.ToString('yyyy-MM-dd HH:mm:ss')) UTC"
        }
    } else {
        $msg = "GitHub API rate limit exhausted during $Action"
        if ($Info -and $null -ne $Info.Remaining -and $null -ne $Info.Limit) {
            $msg += " ($($Info.Remaining)/$($Info.Limit) left)"
        }
        if ($Info -and $Info.ResetUtc) {
            $until = Format-Duration (($Info.ResetUtc - $Now).TotalSeconds)
            $msg += ", resets at $($Info.ResetUtc.UtcDateTime.ToString('yyyy-MM-dd HH:mm:ss')) UTC (in $until)"
        }
    }
    if ($WaitSeconds -gt 0) {
        $msg += ". Waiting $(Format-Duration $WaitSeconds) before retrying."
    }
    return $msg
}

function Invoke-GitHubNative {
    param(
        [Parameter(Mandatory)][string[]]$Arguments,
        [string]$Action = 'GitHub request',
        [int]$MaxAttempts = 5,
        [int]$MaxRateLimitWaitSeconds = 1200,
        [scriptblock]$BeforeRetry = $null,
        [switch]$NoSleep
    )
    for ($attempt = 1; $attempt -le $MaxAttempts; $attempt++) {
        $output = Invoke-Native gh $Arguments
        $code = $LASTEXITCODE
        $stderr = $script:NativeStderr
        if ($code -eq 0) {
            return [pscustomobject]@{
                ExitCode = 0
                Output = $output
                Stderr = $stderr
                RateLimited = $false
                RateLimitMessage = ''
                Recovered = $null
            }
        }
        $rateLimited = Test-GitHubRateLimit $stderr
        $transient = Test-TransientGitHubError $stderr
        if (-not $rateLimited -and -not $transient) {
            return [pscustomobject]@{
                ExitCode = $code
                Output = $output
                Stderr = $stderr
                RateLimited = $false
                RateLimitMessage = ''
                Recovered = $null
            }
        }
        if ($rateLimited) {
            $info = Get-GitHubRateLimitStatus -Stderr $stderr
            $wait = if ($attempt -lt $MaxAttempts) {
                Get-RateLimitWaitSeconds -Info $info -Attempt $attempt -MaxWaitSeconds $MaxRateLimitWaitSeconds -NoJitter:$NoSleep
            } else { $null }
            $lastRateLimitMessage = Format-RateLimitMessage -Info $info -Action $Action -WaitSeconds $(if ($null -ne $wait) { $wait } else { 0 })
            Write-Host $lastRateLimitMessage -ForegroundColor Yellow
            if ($null -eq $wait) {
                return [pscustomobject]@{
                    ExitCode = $code
                    Output = $output
                    Stderr = $stderr
                    RateLimited = $true
                    RateLimitMessage = $lastRateLimitMessage
                    Recovered = $null
                }
            }
            if (-not $NoSleep) { Start-Sleep -Seconds $wait }
            continue
        }
        if ($BeforeRetry -and (Test-AmbiguousDispatchError $stderr)) {
            $recovered = & $BeforeRetry
            if ($recovered) {
                return [pscustomobject]@{
                    ExitCode = 0
                    Output = $output
                    Stderr = ''
                    RateLimited = $false
                    RateLimitMessage = ''
                    Recovered = $recovered
                }
            }
        }
        if ($attempt -ge $MaxAttempts) {
            return [pscustomobject]@{
                ExitCode = $code
                Output = $output
                Stderr = $stderr
                RateLimited = $false
                RateLimitMessage = ''
                Recovered = $null
            }
        }
        $base = [Math]::Min(60.0, 5.0 * [Math]::Pow(2, $attempt - 1))
        $wait = if ($NoSleep) { 0 } else { [int][Math]::Ceiling($base * (1.0 + ((Get-Random -Minimum 0 -Maximum 201) / 1000.0))) }
        Write-Host "Transient error during $Action (attempt $attempt/$MaxAttempts), retrying in ${wait}s: $stderr" -ForegroundColor Yellow
        if (-not $NoSleep) { Start-Sleep -Seconds $wait }
    }
}

function Find-RunIdByKey {
    param(
        [Parameter(Mandatory)][string]$Repo,
        [Parameter(Mandatory)][string]$Workflow,
        [Parameter(Mandatory)][string]$RunKey,
        [string]$Branch = '',
        [int]$Limit = 10,
        [int]$MaxAttempts = 10,
        [switch]$NoSleep
    )
    $listArgs = @('run', 'list', '--repo', $Repo, '--workflow', $Workflow, '--limit', "$Limit", '--json', 'databaseId,displayTitle,url')
    if ($Branch) { $listArgs += @('--branch', $Branch) }
    $lastRateLimitMessage = ''
    $lastStderr = ''
    for ($attempt = 1; $attempt -le $MaxAttempts; $attempt++) {
        if (-not $NoSleep) {
            $delay = if ($attempt -eq 1) { 3 } else { [Math]::Min(20, 3 + ($attempt * 2)) }
            $jittered = [int][Math]::Max(1, [Math]::Round($delay * (1.0 + ((Get-Random -Minimum -100 -Maximum 201) / 1000.0))))
            Start-Sleep -Seconds $jittered
        }
        $res = Invoke-GitHubNative -Action "looking up run $RunKey" -MaxAttempts 2 -Arguments $listArgs -NoSleep:$NoSleep
        if ($res.ExitCode -eq 0 -and $res.Output) {
            $runs = ($res.Output -join "`n") | ConvertFrom-Json
            $match = $runs | Where-Object { $_ -and $_.displayTitle -eq $RunKey } | Select-Object -First 1
            if ($match) {
                return [pscustomobject]@{
                    RunId = "$($match.databaseId)"
                    Url = "$($match.url)"
                    RateLimitMessage = ''
                    Stderr = ''
                }
            }
        } else {
            $lastStderr = $res.Stderr
            if ($res.RateLimitMessage) { $lastRateLimitMessage = $res.RateLimitMessage }
            if ($res.RateLimited) {
                return [pscustomobject]@{ RunId = ''; Url = ''; RateLimitMessage = $lastRateLimitMessage; Stderr = $lastStderr }
            }
        }
    }
    return [pscustomobject]@{ RunId = ''; Url = ''; RateLimitMessage = $lastRateLimitMessage; Stderr = $lastStderr }
}

function New-RunKey([string]$Prefix) {
    $Prefix + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0, 6)
}

function Start-CloudWorkflow {
    param(
        [string]$Repo, [string]$Workflow, [string]$Ref, [string]$RunKey,
        [string[]]$Inputs, [string]$Branch = '', [int]$Limit = 10
    )
    $dispatch = @('workflow', 'run', $Workflow, '--repo', $Repo, '--ref', $Ref, '-f', "run_key=$RunKey")
    foreach ($field in $Inputs) { $dispatch += @('-f', $field) }
    $lookup = @{ Repo=$Repo; Workflow=$Workflow; RunKey=$RunKey; Branch=$Branch; Limit=$Limit }
    $result = Invoke-GitHubNative -Arguments $dispatch -Action "dispatching $Workflow on $Ref" -BeforeRetry {
        $check = Find-RunIdByKey @lookup -MaxAttempts 2
        if ($check.RunId) { return $check }
    }
    if ($result.ExitCode -ne 0) {
        if ($result.RateLimitMessage) { Write-Host $result.RateLimitMessage -ForegroundColor Red }
        else { Write-Host "Failed to dispatch $Workflow on $Ref : $($result.Stderr)" -ForegroundColor Red }
        return $null
    }
    if ($result.Recovered) { return $result.Recovered }
    Find-RunIdByKey @lookup -MaxAttempts 12
}

function Get-RunKeyPrefix {
    param([string]$Tree = '', [string]$Suites = '')
    $treeTag = if ($Tree -and $Tree.Length -ge 12) { $Tree.Substring(0, 12) } else { '' }
    $suitesTag = ($Suites -replace '[^a-zA-Z0-9]+', '-').Trim('-')
    if ($treeTag -and $suitesTag) { return "tachyon-$treeTag-$suitesTag-" }
    if ($treeTag) { return "tachyon-$treeTag-" }
    return ''
}

function Find-ActiveRunForCommit {
    param(
        [Parameter(Mandatory)][string]$Repo,
        [Parameter(Mandatory)][string]$Commit,
        [string]$Tree = '',
        [string]$Suites = '',
        [switch]$DispatchOnly,
        [object[]]$Runs = $null
    )
    if ($null -eq $Runs) {
        $short = if ($Commit.Length -ge 8) { $Commit.Substring(0, 8) } else { $Commit }
        $listArgs = @(
            'run', 'list', '--repo', $Repo, '--workflow', 'tests.yml',
            '--limit', '20',
            '--json', 'databaseId,event,headSha,status,conclusion,url,displayTitle,createdAt'
        )
        if (-not $Tree) { $listArgs += @('--commit', $Commit) }
        $res = Invoke-GitHubNative -Action "checking active runs for $short" -MaxAttempts 2 -Arguments $listArgs
        if ($res.ExitCode -ne 0) {
            if ($res.RateLimitMessage) { Write-Host $res.RateLimitMessage -ForegroundColor Yellow }
            else { Write-Host "Could not check for existing runs of $short : $($res.Stderr)" -ForegroundColor Yellow }
            return $null
        }
        $Runs = ($res.Output -join "`n") | ConvertFrom-Json
    }
    $treePrefix = Get-RunKeyPrefix -Tree $Tree -Suites $Suites
    $treeAnyPrefix = Get-RunKeyPrefix -Tree $Tree
    $treePattern = if ($treePrefix) { '^' + [regex]::Escape($treePrefix) + '\d{8}-' } else { '' }
    $active = @($Runs | Where-Object {
        if (-not $_ -or $_.status -eq 'completed') { return $false }
        if (-not $DispatchOnly -and $_.event -in 'pull_request', 'push' -and $_.headSha -ceq $Commit) { return $true }
        if ($_.event -eq 'workflow_dispatch') {
            $title = [string]$_.displayTitle
            if ($treePattern -and $title -cmatch $treePattern) { return $true }
            if (-not $Suites -and $treeAnyPrefix -and $title.StartsWith($treeAnyPrefix, [StringComparison]::Ordinal)) { return $true }
            if (-not $DispatchOnly -and $_.headSha -ceq $Commit -and (-not $Suites -or -not $title.StartsWith('tachyon-', [StringComparison]::Ordinal))) { return $true }
        }
        return $false
    } | Sort-Object @{ Expression = {
        if ($_.event -eq 'pull_request') { 0 }
        elseif ($_.event -eq 'push') { 1 }
        else { 2 }
    } }, @{ Expression = { $_.createdAt }; Descending = $true })
    if ($active.Count) { return $active[0] }
    return $null
}

function Show-MainBuildStatus {
    param(
        [Parameter(Mandatory)][string]$Repo,
        [object[]]$Runs = $null
    )
    if ($null -eq $Runs) {
        $res = Invoke-GitHubNative -Action 'checking the newest main build' -MaxAttempts 2 -Arguments @(
            'run', 'list', '--repo', $Repo, '--workflow', 'build.yml',
            '--event', 'push', '--branch', 'main', '--limit', '5',
            '--json', 'databaseId,status,conclusion,headSha,url'
        )
        if ($res.ExitCode -ne 0) {
            if ($res.RateLimitMessage) { Write-Host $res.RateLimitMessage -ForegroundColor Yellow }
            else { Write-Host "Could not check the latest main build: $($res.Stderr)" -ForegroundColor Yellow }
            return
        }
        $Runs = ($res.Output -join "`n") | ConvertFrom-Json
    }
    if (-not $Runs.Count) { return }
    $newest = $Runs[0]
    $done = @($Runs | Where-Object { $_ -and $_.status -eq 'completed' } | Select-Object -First 1)
    if ($done.Count) {
        $b = $done[0]
        $short = if ($b.headSha -and $b.headSha.Length -ge 8) { $b.headSha.Substring(0, 8) } else { "$($b.headSha)" }
        if ($b.conclusion -eq 'success') {
            Write-Host "Latest completed main build ($short): success"
        } else {
            Write-Host "WARNING: latest completed main build ($short) is $($b.conclusion): $($b.url)" -ForegroundColor Red
        }
        if ($newest.databaseId -ne $b.databaseId -and $newest.status -ne 'completed') {
            $nShort = if ($newest.headSha -and $newest.headSha.Length -ge 8) { $newest.headSha.Substring(0, 8) } else { "$($newest.headSha)" }
            Write-Host "  Newer main build ($nShort) is $($newest.status): $($newest.url)" -ForegroundColor Yellow
        }
    } elseif ($newest.status -ne 'completed') {
        $nShort = if ($newest.headSha -and $newest.headSha.Length -ge 8) { $newest.headSha.Substring(0, 8) } else { "$($newest.headSha)" }
        Write-Host "Latest main build ($nShort) is $($newest.status): $($newest.url)"
    }
}

$script:SnapshotCodeRoots = @('src', 'ui', 'assets', 'tools', '.github', 'Cargo.toml', 'Cargo.lock', 'build.rs', 'README.md', 'AGENTS.md')

function Get-CodeTreeHash {
    param(
        [Parameter(Mandatory)][string]$RepoRoot,
        [string]$Head = ''
    )
    if (-not $Head) {
        $Head = (& git -C $RepoRoot rev-parse HEAD).Trim()
        if ($LASTEXITCODE -ne 0 -or -not $Head) { throw 'git rev-parse HEAD failed.' }
    }
    $status = & git -C $RepoRoot status --porcelain
    if ($LASTEXITCODE -ne 0) { throw 'git status failed.' }
    if (-not $status) {
        $tree = (& git -C $RepoRoot rev-parse "${Head}^{tree}").Trim()
        if ($LASTEXITCODE -ne 0 -or -not $tree) { throw 'git rev-parse tree failed.' }
        return $tree
    }
    $tmpIndex = Join-Path ([IO.Path]::GetTempPath()) ('tachyon-idx-' + [Guid]::NewGuid().ToString('N'))
    $prevIndex = $env:GIT_INDEX_FILE
    try {
        $env:GIT_INDEX_FILE = $tmpIndex
        & git -C $RepoRoot read-tree $Head
        if ($LASTEXITCODE -ne 0) { throw 'git read-tree failed.' }
        & git -C $RepoRoot add -u
        if ($LASTEXITCODE -ne 0) { throw 'git add -u failed.' }
        foreach ($r in $script:SnapshotCodeRoots) {
            if (Test-Path -LiteralPath (Join-Path $RepoRoot $r)) {
                Invoke-Native git @('-C', $RepoRoot, 'add', '--', $r) | Out-Null
                if ($LASTEXITCODE -ne 0) { throw "git add failed for $r. $script:NativeStderr" }
            }
        }
        $tree = (& git -C $RepoRoot write-tree).Trim()
        if ($LASTEXITCODE -ne 0 -or -not $tree) { throw 'git write-tree failed.' }
        return $tree
    } finally {
        if ($null -eq $prevIndex) { Remove-Item Env:GIT_INDEX_FILE -ErrorAction SilentlyContinue }
        else { $env:GIT_INDEX_FILE = $prevIndex }
        if (Test-Path -LiteralPath $tmpIndex) { Remove-Item -LiteralPath $tmpIndex -Force -ErrorAction SilentlyContinue }
    }
}

function Get-RustCheckRecordPath {
    param([Parameter(Mandatory)][string]$RepoRoot)
    $common = "$(Invoke-Native git @('-C', $RepoRoot, 'rev-parse', '--path-format=absolute', '--git-common-dir'))".Trim()
    if ($LASTEXITCODE -ne 0 -or -not $common) { return $null }
    return Join-Path $common 'tachyon-rust-checks'
}

function Add-PassingRustCheck {
    param(
        [Parameter(Mandatory)][string]$RepoRoot,
        [Parameter(Mandatory)][string]$Tree
    )
    if ($Tree -cnotmatch '^[0-9a-f]{40}$') { return }
    try {
        $path = Get-RustCheckRecordPath $RepoRoot
        if (-not $path) { return }
        $existing = @(if (Test-Path -LiteralPath $path -PathType Leaf) {
            [IO.File]::ReadAllLines($path) | Where-Object { $_ -and $_ -cne $Tree }
        })
        $items = @($existing) + $Tree
        if ($items.Count -gt 100) { $items = $items[($items.Count - 100)..($items.Count - 1)] }
        [IO.File]::WriteAllLines($path, [string[]]$items, [Text.UTF8Encoding]::new($false))
    } catch {
        Write-Host "Could not record passing local Rust check: $_" -ForegroundColor Yellow
    }
}

function Test-PassingRustCheck {
    param(
        [Parameter(Mandatory)][string]$RepoRoot,
        [Parameter(Mandatory)][string]$Tree
    )
    if ($Tree -cnotmatch '^[0-9a-f]{40}$') { return $false }
    $path = Get-RustCheckRecordPath $RepoRoot
    if (-not $path -or -not (Test-Path -LiteralPath $path -PathType Leaf)) { return $false }
    $lines = [IO.File]::ReadAllLines($path)
    return ($lines -ccontains $Tree)
}

function Test-HasRustChanges {
    param(
        [Parameter(Mandatory)][string]$RepoRoot,
        [Parameter(Mandatory)][string]$Commit
    )
    $base = "$(Invoke-Native git @('-C', $RepoRoot, 'merge-base', $Commit, 'origin/main'))".Trim()
    if ($LASTEXITCODE -ne 0 -or -not $base) { return $false }
    $changed = @(Invoke-Native git @('-C', $RepoRoot, 'diff', '--name-only', $base, $Commit))
    if ($LASTEXITCODE -ne 0) { return $false }
    foreach ($file in $changed) {
        if ($file -match '\.rs$|(^|/)Cargo\.(toml|lock)$|^ui/') { return $true }
    }
    return $false
}

function Show-MissingRustCheckWarning {
    param(
        [Parameter(Mandatory)][string]$RepoRoot,
        [Parameter(Mandatory)][string]$Commit,
        [Parameter(Mandatory)][string]$Tree
    )
    if (-not (Test-HasRustChanges -RepoRoot $RepoRoot -Commit $Commit)) { return }
    if (Test-PassingRustCheck -RepoRoot $RepoRoot -Tree $Tree) { return }
    $short = if ($Tree.Length -ge 8) { $Tree.Substring(0, 8) } else { $Tree }
    Write-Host "Note: no passing local check-rust.ps1 run recorded on this PC for tree $short." -ForegroundColor Yellow
}

function Get-CloudPollInterval {
    param(
        [object[]]$Jobs = @(),
        [double]$ElapsedMinutes = 0,
        [int]$BaseSeconds = 30,
        [double]$JitterFraction = 0.2,
        [switch]$NoJitter
    )
    if ($BaseSeconds -le 0) { return 0 }
    $active = @($Jobs | Where-Object { $_ -and $_.status -eq 'in_progress' })
    $queued = @($Jobs | Where-Object { $_ -and $_.status -notin 'completed', 'in_progress' })
    if ($queued.Count -gt 0 -and $active.Count -eq 0) {
        if ($ElapsedMinutes -ge 20) { $seconds = [Math]::Max($BaseSeconds, 120) }
        elseif ($ElapsedMinutes -ge 10) { $seconds = [Math]::Max($BaseSeconds, 90) }
        else { $seconds = [Math]::Max($BaseSeconds, 60) }
    } elseif ($ElapsedMinutes -ge 7) {
        $seconds = [Math]::Max($BaseSeconds, 60)
    } elseif ($ElapsedMinutes -ge 3) {
        $seconds = [Math]::Max($BaseSeconds, 45)
    } else {
        $seconds = $BaseSeconds
    }
    if ($NoJitter -or $JitterFraction -le 0) { return [int]$seconds }
    $factor = 1.0 + ((Get-Random -Minimum -1000 -Maximum 1001) / 1000.0) * $JitterFraction
    return [int][Math]::Max(5, [Math]::Round($seconds * $factor))
}

function Invoke-CloudQuery {
    param([string[]]$Arguments)
    $script:LastCloudRateLimit = $false
    $script:LastCloudError = ''
    $json = Invoke-Native gh $Arguments
    if ($LASTEXITCODE -ne 0 -or -not $json) {
        $script:LastCloudError = $script:NativeStderr
        $script:LastCloudRateLimit = Test-GitHubRateLimit $script:LastCloudError
        return
    }
    ($json -join "`n") | ConvertFrom-Json
}

function Get-CloudRunState {
    param([string]$Repo, [string]$RunId, [switch]$Retry)
    $arguments = @('run', 'view', $RunId, '--repo', $Repo, '--json',
        'status,conclusion,jobs,url,attempt,headBranch,headSha,number,workflowName')
    if (!$Retry) { return Invoke-CloudQuery $arguments }

    # One-off result lookups have no outer polling loop to retry transient errors.
    $result = Invoke-GitHubNative -Action "reading run $RunId" -Arguments $arguments
    if ($result.ExitCode -ne 0 -or !$result.Output) {
        if ($result.RateLimitMessage) { throw $result.RateLimitMessage }
        throw "Could not query run $RunId : $($result.Stderr)"
    }
    ($result.Output -join "`n") | ConvertFrom-Json
}

function Get-CloudRun {
    param([string]$Repo, [string]$RunId)
    Invoke-CloudQuery @('api', "repos/$Repo/actions/runs/$RunId")
}

# The REST jobs response includes the creation timestamps used for queue ages.
# Paginates across all pages so runs with more than 100 jobs are not truncated silently.
function Get-CloudJobs {
    param([string]$Repo, [string]$RunId)
    $all = [System.Collections.Generic.List[object]]::new()
    $page = 1
    while ($true) {
        $path = if ($page -eq 1) {
            "repos/$Repo/actions/runs/$RunId/jobs?per_page=100"
        } else {
            "repos/$Repo/actions/runs/$RunId/jobs?per_page=100&page=$page"
        }
        $resp = Invoke-CloudQuery @('api', $path)
        if (-not $resp) {
            if ($script:LastCloudRateLimit) {
                if ($page -gt 1) {
                    Write-Warning "Rate limited reading jobs for run $RunId on page $page after $($all.Count) job(s)."
                }
                return @()
            }
            if ($page -gt 1 -and $script:LastCloudError) {
                Write-Warning "Could not read all jobs for run $RunId (stopped on page $page after $($all.Count) job(s)). $script:LastCloudError"
            }
            break
        }
        $pageJobs = @($resp.jobs | Where-Object { $_ })
        foreach ($job in $pageJobs) { $all.Add($job) }
        $total = if ($null -ne $resp.PSObject.Properties['total_count'] -and $null -ne $resp.total_count) { [int]$resp.total_count } else { -1 }
        if ($total -ge 0 -and $all.Count -ge $total) { break }
        if ($pageJobs.Count -eq 0) {
            if ($total -gt $all.Count) {
                $script:LastCloudError = "Incomplete pagination reading jobs for run ${RunId}: received $($all.Count) of $total jobs."
                Write-Warning $script:LastCloudError
            }
            break
        }
        if ($total -lt 0 -and $pageJobs.Count -lt 100) { break }
        $page++
    }
    return $all.ToArray()
}

function Wait-CloudRateLimit {
    param(
        [string]$Action, [int]$Attempt, [int]$MaxWaitSeconds,
        [switch]$NoSleep, [switch]$NoWait
    )
    $info = Get-GitHubRateLimitStatus -Stderr $script:LastCloudError -LocalOnly:$NoWait
    if ($NoWait) {
        $msg = Format-RateLimitMessage -Info $info -Action $Action
        if ($info.RetryAfterSeconds) { $msg += " (retry after $(Format-Duration $info.RetryAfterSeconds))" }
        Write-Host $msg -ForegroundColor Yellow
        return
    }
    $wait = Get-RateLimitWaitSeconds -Info $info -Attempt $Attempt -MaxWaitSeconds $MaxWaitSeconds -NoJitter:$NoSleep
    if ($null -eq $wait) { throw (Format-RateLimitMessage -Info $info -Action $Action) }
    Write-Host (Format-RateLimitMessage -Info $info -Action $Action -WaitSeconds $wait) -ForegroundColor Yellow
    if (-not $NoSleep) { Start-Sleep -Seconds $wait }
}

function Test-PermanentCloudError {
    # GitHub sometimes returns no data and no diagnostic. Poll again in that case.
    return $script:LastCloudError -and -not $script:LastCloudRateLimit -and -not (Test-TransientGitHubError $script:LastCloudError)
}

function Format-JobState {
    param(
        [object[]]$Jobs,
        [datetimeoffset]$Now = [datetimeoffset]::UtcNow
    )
    $groups = [ordered]@{ 'done' = @(); 'running' = @(); 'waiting for a runner' = @() }
    foreach ($job in $Jobs) {
        if (!$job) { continue }
        if ($job.status -eq 'completed') { $groups['done'] += "$($job.name) $($job.conclusion)" }
        elseif ($job.status -eq 'in_progress') {
            $step = $job.steps | Where-Object { $_.status -eq 'in_progress' } | Select-Object -First 1
            $groups['running'] += if ($step) { "$($job.name): $($step.name)" } else { $job.name }
        } else {
            $label = $job.name
            $created = [datetimeoffset]::MinValue
            $ts = if ($job.created_at) { [string]$job.created_at } else { '' }
            if ($ts -and [datetimeoffset]::TryParse($ts, [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::RoundtripKind, [ref]$created) -and $created.Year -ge 2000) {
                $elapsed = [Math]::Max(0, ($Now - $created).TotalSeconds)
                $mins = [int][Math]::Floor($elapsed / 60)
                if ($mins -ge 1) { $label = "$label (${mins}m)" }
                else { $label = "$label ($([int][Math]::Floor($elapsed))s)" }
            }
            $groups['waiting for a runner'] += $label
        }
    }
    @($groups.Keys | Where-Object { $groups[$_].Count } | ForEach-Object { "${_}: $($groups[$_] -join ', ')" }) -join '; '
}

# Manual cancellation while queued looks identical until GitHub confirms the reason.
function Test-NoRunnerCandidate($Job) {
    return $Job -and $Job.conclusion -in 'cancelled','failure' -and -not $Job.runner_name -and -not @($Job.steps).Count
}

function Get-JobDiagnostics {
    param([string]$Repo, [object[]]$Jobs, [switch]$CandidatesOnly)
    $limited = $false
    $failed = @(foreach ($job in $Jobs) {
        if (!$job -or $job.conclusion -in 'success','skipped','neutral') { continue }
        $candidate = Test-NoRunnerCandidate $job
        $checkId = if ($job.check_run_url -match '/check-runs/(\d+)$') { $Matches[1] } else { $job.databaseId }
        $notes = @()
        if (!$limited -and "$checkId" -match '^\d+$' -and ($candidate -or !$CandidatesOnly)) {
            $noteList = [System.Collections.Generic.List[object]]::new()
            $annPage = 1
            try {
                while ($true) {
                    $json = Invoke-Native gh @('api', "repos/$Repo/check-runs/$checkId/annotations?per_page=100&page=$annPage")
                    if ($LASTEXITCODE -ne 0) {
                        $limited = Test-GitHubRateLimit $script:NativeStderr
                        throw $script:NativeStderr
                    }
                    $parsed = if ($json) { ($json -join "`n") | ConvertFrom-Json } else { $null }
                    # Iterate directly so PowerShell 5.1 does not nest a root JSON array inside @().
                    $pageCount = 0
                    foreach ($note in $parsed) {
                        if ($null -ne $note) {
                            $noteList.Add($note)
                            $pageCount++
                        }
                    }
                    if ($pageCount -lt 100) { break }
                    $annPage++
                }
            } catch {
                if ($annPage -gt 1) {
                    Write-Warning "Could not read annotations page $annPage for $($job.name) (kept $($noteList.Count)): $_"
                } else {
                    Write-Warning "Could not read annotations for $($job.name): $_"
                }
            }
            $notes = $noteList.ToArray()
        }
        $step = $job.steps | Where-Object { $_.conclusion -in 'failure','cancelled' } | Select-Object -First 1
        [pscustomobject]@{
            Name = $job.name
            Conclusion = $job.conclusion
            Url = if ($job.html_url) { $job.html_url } else { $job.url }
            Step = $step.name
            Notes = $notes
            NoRunner = $candidate -and [bool]($notes.message -match 'not acquired by Runner')
        }
    })
    $missed = @($failed | Where-Object { $_.NoRunner })
    # The summary job only repeats the others.
    $broken = @($failed | Where-Object { !$_.NoRunner -and $_.Name -ne 'summary' })
    [pscustomobject]@{
        Failed = $failed
        Missed = $missed
        Incomplete = $missed.Count -gt 0 -and !$broken.Count
    }
}

function Show-FailedJobs($Diagnostics) {
    foreach ($job in $Diagnostics.Failed) {
        $where = if ($job.Step) { " in step '$($job.Step)'" } elseif ($job.NoRunner) { ', no runner acquired' } else { '' }
        Write-Host "$($job.Name) $($job.Conclusion)$where $($job.Url)" -ForegroundColor Yellow
        foreach ($note in ($job.Notes | Select-Object -First 5)) {
            $message = ("$($note.message)" -replace '[\x00-\x1f]+', ' ').Trim()
            if ($message.Length -gt 400) { $message = $message.Substring(0, 400) + '...' }
            Write-Host "  $($note.annotation_level) $message"
        }
    }
}

# Waits for attempt $Attempt of the run, printing each job as it finishes and once a minute what
# the rest is doing. Uses gh run view, adaptive backoff (30s->45s->60s,
# or 60s->90s->120s when only queued jobs remain), and waits on rate limits.
function Wait-CloudRun {
    param(
        [string]$Repo, [string]$RunId, [int]$Attempt = 1,
        [hashtable]$Seen = @{}, [int]$PollSeconds = 30,
        [int]$InitialWaitSeconds = 0,
        [switch]$ShowQueueAge,
        [int]$MaxRateLimitWaitSeconds = 3600
    )
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $lastMinute = -1
    $errors = 0
    $rateLimitHits = 0
    if ($InitialWaitSeconds -gt 0 -and $PollSeconds -gt 0) {
        Start-Sleep -Seconds $InitialWaitSeconds
    }
    while ($true) {
        $run = Get-CloudRunState $Repo $RunId
        if (!$run) {
            if ($script:LastCloudRateLimit) {
                $rateLimitHits++
                Wait-CloudRateLimit "polling run $RunId" $rateLimitHits $MaxRateLimitWaitSeconds -NoSleep:($PollSeconds -le 0)
                continue
            }
            $errText = $script:LastCloudError
            if (Test-PermanentCloudError) { throw "Could not query run $RunId : $errText" }
            $errors++
            if ($errors -eq 1 -or $errors % 4 -eq 0) { Write-Host "  Still cannot query run $RunId : $errText" -ForegroundColor Yellow }
            if ($PollSeconds -gt 0) {
                $sleep = Get-CloudPollInterval -ElapsedMinutes $watch.Elapsed.TotalMinutes -BaseSeconds ([Math]::Min(60, [Math]::Max($PollSeconds, $PollSeconds * [Math]::Pow(2, [Math]::Min(2, $errors - 1)))))
                Start-Sleep -Seconds $sleep
            }
            continue
        }
        $errors = 0
        $rateLimitHits = 0
        # Right after a rerun GitHub can still answer with the finished first attempt.
        $current = $Attempt -eq 1 -or [int]$run.attempt -ge $Attempt
        if ($current) {
            $jobs = @($run.jobs)
            foreach ($job in $jobs) {
                if (!$job -or $job.status -ne 'completed') { continue }
                $key = "$($job.name)|$($job.completedAt)"
                if ($Seen.ContainsKey($key)) { continue }
                $Seen[$key] = $true
                Write-Host "  $($job.name) $($job.conclusion)"
            }
            if ($run.status -eq 'completed') { return $run }
            $minute = [int][Math]::Floor($watch.Elapsed.TotalMinutes)
            $report = $minute -gt $lastMinute
            if ($report) { $lastMinute = $minute }
            if ($report -and $ShowQueueAge -and ($jobs | Where-Object { $_.status -eq 'queued' })) {
                $details = @(Get-CloudJobs $Repo $RunId)
                if ($details.Count) { $jobs = $details }
                elseif ($script:LastCloudRateLimit) {
                    Wait-CloudRateLimit "reading jobs for run $RunId" 1 $MaxRateLimitWaitSeconds -NoSleep:($PollSeconds -le 0)
                    continue
                } elseif ($script:LastCloudError) {
                    Write-Warning "Could not read queue ages for run $RunId. $script:LastCloudError"
                }
            }
            $sleep = Get-CloudPollInterval -Jobs $jobs -ElapsedMinutes $watch.Elapsed.TotalMinutes -BaseSeconds $PollSeconds
            if ($report) {
                $state = Format-JobState $jobs
                # The job list can fail to load for a moment while the run itself answers.
                if (!$state) { $state = "status=$($run.status)" }
                $nextNote = if ($sleep -ge 45) { ", next check in ${sleep}s" } else { '' }
                Write-Host ("  [{0}m] {1}{2} ({3})" -f $minute, $state, $nextNote, $run.url)
            }
            if ($PollSeconds -gt 0) { Start-Sleep -Seconds $sleep }
            continue
        }
        if ($PollSeconds -gt 0) {
            Start-Sleep -Seconds (Get-CloudPollInterval -ElapsedMinutes $watch.Elapsed.TotalMinutes -BaseSeconds $PollSeconds)
        }
    }
}

function Format-RunTable {
    param([Parameter(Mandatory)][object[]]$Rows)
    $idWidth = 12
    $stateWidth = 12
    foreach ($row in $Rows) {
        if ("$($row.Id)".Length -gt $idWidth) { $idWidth = "$($row.Id)".Length }
        if ("$($row.State)".Length -gt $stateWidth) { $stateWidth = "$($row.State)".Length }
    }
    "{0}  {1}  {2}" -f 'Run'.PadRight($idWidth), 'State'.PadRight($stateWidth), 'Jobs'
    foreach ($row in $Rows) {
        $jobsText = if ($row.JobsText) { $row.JobsText } else { '-' }
        "{0}  {1}  {2}" -f "$($row.Id)".PadRight($idWidth), "$($row.State)".PadRight($stateWidth), $jobsText
    }
}

function Watch-CloudRuns {
    param(
        [Parameter(Mandatory)][string]$Repo,
        [Parameter(Mandatory)][string[]]$RunIds,
        [switch]$NoWait,
        [int]$PollSeconds = 30,
        [int]$MaxRateLimitWaitSeconds = 3600,
        [scriptblock]$OnCompletedBranch = $null
    )
    $state = [ordered]@{}
    foreach ($id in $RunIds) {
        $state[$id] = [pscustomobject]@{
            Id = $id
            State = 'pending'
            JobsText = ''
            HeadBranch = ''
            Completed = $false
            Conclusion = ''
            Incomplete = $false
            NoRunnerUnchecked = $false
            Url = ''
        }
    }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $lastPrintMinute = -1
    $rateLimitHits = 0
    $first = $true
    while ($true) {
        $changed = $false
        $hitRateLimit = $false
        $pendingJobs = New-Object Collections.Generic.List[object]
        foreach ($id in $RunIds) {
            $entry = $state[$id]
            if ($entry.Completed) { continue }
            $run = Get-CloudRunState $Repo $id
            if (!$run) {
                if ($script:LastCloudRateLimit) {
                    $hitRateLimit = $true
                    break
                }
                $entry.State = 'error'
                if (Test-PermanentCloudError) {
                    $entry.Completed = $true
                    $entry.Conclusion = 'query failed'
                }
                $entry.JobsText = "could not query: $script:LastCloudError"
                $changed = $true
                continue
            }
            $jobs = @($run.jobs)
            $entry.Url = $run.url
            if ($run.headBranch) { $entry.HeadBranch = "$($run.headBranch)" }
            $entry.JobsText = Format-JobState $jobs
            if ($run.status -eq 'completed') {
                $entry.Completed = $true
                $entry.Conclusion = "$($run.conclusion)"
                if ($run.conclusion -eq 'success') {
                    $entry.State = 'success'
                } elseif ($NoWait) {
                    $entry.NoRunnerUnchecked = [bool]($jobs | Where-Object { Test-NoRunnerCandidate $_ })
                    $entry.State = "$($run.conclusion)"
                } else {
                    $diagnostics = Get-JobDiagnostics -Repo $Repo -Jobs $jobs -CandidatesOnly
                    $entry.Incomplete = $diagnostics.Incomplete
                    $entry.State = if ($entry.Incomplete) { 'no-runner' } else { "$($run.conclusion)" }
                }
                $changed = $true
            } else {
                $entry.State = "$($run.status)"
                foreach ($j in $jobs) { $pendingJobs.Add($j) }
            }
        }
        if ($hitRateLimit) {
            $rateLimitHits++
            Wait-CloudRateLimit 'watching runs' $rateLimitHits $MaxRateLimitWaitSeconds -NoWait:$NoWait -NoSleep:($PollSeconds -le 0)
            if ($NoWait) { break }
            continue
        }
        $rateLimitHits = 0
        $remaining = @($state.Values | Where-Object { -not $_.Completed }).Count
        $minute = [int][Math]::Floor($watch.Elapsed.TotalMinutes)
        if ($first -or $changed -or $remaining -eq 0 -or $NoWait -or $minute -gt $lastPrintMinute) {
            $first = $false
            $lastPrintMinute = $minute
            Write-Host ("[{0}m] {1}/{2} finished" -f $minute, ($RunIds.Count - $remaining), $RunIds.Count)
            foreach ($line in (Format-RunTable @($state.Values))) { Write-Host $line }
        }
        if ($remaining -eq 0 -or $NoWait) { break }
        if ($PollSeconds -gt 0) {
            $sleep = Get-CloudPollInterval -Jobs @($pendingJobs.ToArray()) -ElapsedMinutes $watch.Elapsed.TotalMinutes -BaseSeconds $PollSeconds
            Start-Sleep -Seconds $sleep
        }
    }
    $incompleteRuns = @($state.Values | Where-Object { $_.Completed -and $_.Incomplete })
    $failedRuns = @($state.Values | Where-Object { $_.Completed -and $_.Conclusion -ne 'success' -and -not $_.Incomplete })
    $openRuns = @($state.Values | Where-Object { -not $_.Completed })
    foreach ($entry in ($failedRuns + $incompleteRuns)) {
        if ($entry.Incomplete) {
            Write-Host "No runner for $($entry.Id) ($($entry.Url)). Rerun with: tools\test.ps1 -CheckRun $($entry.Id) -Rerun" -ForegroundColor Yellow
        } elseif ($entry.NoRunnerUnchecked) {
            Write-Host "Failed run $($entry.Id) ($($entry.Url)) (no-runner annotations not checked with -NoWait). Inspect with: tools\test.ps1 -CheckRun $($entry.Id)" -ForegroundColor Red
        } else {
            Write-Host "Failed run $($entry.Id) ($($entry.Url)). Inspect with: tools\test.ps1 -CheckRun $($entry.Id)" -ForegroundColor Red
        }
    }
    if ($OnCompletedBranch) {
        foreach ($entry in @($state.Values | Where-Object { $_.Completed -and $_.HeadBranch -and $_.HeadBranch.StartsWith('test-run/') })) {
            & $OnCompletedBranch $entry.HeadBranch
        }
    }
    if ($openRuns.Count -gt 0) { return 2 }
    if ($failedRuns.Count -gt 0) { return 1 }
    if ($incompleteRuns.Count -gt 0) { return 3 }
    return 0
}

# Reruns the failed and cancelled jobs of a finished run. Jobs that passed are kept.
function Start-CloudRerun {
    param([string]$Repo, [string]$RunId)
    $res = Invoke-GitHubNative -Action "rerunning run $RunId" -MaxAttempts 3 -Arguments @('run', 'rerun', $RunId, '--repo', $Repo, '--failed')
    if ($res.ExitCode -ne 0) {
        if ($res.RateLimitMessage) { Write-Host $res.RateLimitMessage -ForegroundColor Yellow }
        else { Write-Host "Could not rerun run $RunId : $($res.Stderr)" -ForegroundColor Yellow }
        return $false
    }
    return $true
}

# Waits for a run to end. When all that went wrong is that GitHub gave a job no runner, reruns it
# once. A run that is already on a later attempt is not rerun again.
function Complete-CloudRun {
    param(
        [string]$Repo, [string]$RunId, [switch]$NoRetry,
        [int]$PollSeconds = 30, [int]$InitialWaitSeconds = 0
    )
    $seen = @{}
    $run = Wait-CloudRun -Repo $Repo -RunId $RunId -Seen $seen -PollSeconds $PollSeconds -InitialWaitSeconds $InitialWaitSeconds
    if ($NoRetry -or $run.attempt -ne 1 -or $run.conclusion -eq 'success') { return $run }
    $diagnostics = Get-JobDiagnostics -Repo $Repo -Jobs $run.jobs
    if ($diagnostics.Incomplete) {
        $names = $diagnostics.Missed.Name -join ', '
        Write-Host "GitHub gave no runner to $names. Rerunning once. Jobs that passed are kept." -ForegroundColor Yellow
        if (Start-CloudRerun $Repo $RunId) {
            return Wait-CloudRun -Repo $Repo -RunId $RunId -Attempt 2 -Seen $seen -PollSeconds $PollSeconds
        }
    }
    $run | Add-Member -NotePropertyName Diagnostics -NotePropertyValue $diagnostics
    return $run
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

# Finds a completed run for $Tree that still has an unexpired result-test artifact.
# Paginates successful runs (stopping at $MaxAgeDays, or searching all history when 0) and
# paginates each candidate's artifacts so nothing past the first page is missed silently.
function Find-ShotsRunForTree {
    param(
        [Parameter(Mandatory)][string]$Repo,
        [Parameter(Mandatory)][string]$Commit,
        [Parameter(Mandatory)][string]$Tree,
        [object[]]$Runs = $null,
        [int]$MaxAgeDays = 7
    )
    if ($MaxAgeDays -lt 0) {
        throw "MaxAgeDays must be 0 (search all history) or positive, got $MaxAgeDays."
    }
    if ($Tree -cnotmatch '^[0-9a-f]{40}$') { return $null }
    $treeAnyPrefix = Get-RunKeyPrefix -Tree $Tree
    $cutoff = if ($MaxAgeDays -gt 0) { [datetimeoffset]::UtcNow.AddDays(-$MaxAgeDays) } else { $null }
    $seenRuns = 0
    $stoppedByAge = $false
    $runListError = ''
    $failedArtifacts = [System.Collections.Generic.List[string]]::new()

    function Test-ShotCandidates([object[]]$Batch) {
        $candidates = @($Batch | Where-Object {
            if (-not $_ -or $_.status -ne 'completed' -or $_.conclusion -ne 'success') { return $false }
            if ($null -ne $cutoff -and $_.created_at) {
                $created = [datetimeoffset]::MinValue
                if ([datetimeoffset]::TryParse([string]$_.created_at, [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::RoundtripKind, [ref]$created) -and $created -lt $cutoff) {
                    return $false
                }
            }
            $sha = if ($null -ne $_.headSha) { [string]$_.headSha } else { [string]$_.head_sha }
            $title = if ($null -ne $_.displayTitle) { [string]$_.displayTitle } else { [string]$_.display_title }
            if ($sha -ceq $Commit) { return $true }
            if ($treeAnyPrefix -and $title -and $title.StartsWith($treeAnyPrefix, [StringComparison]::Ordinal)) { return $true }
            return $false
        })
        foreach ($run in $candidates) {
            $id = if ($null -ne $run.databaseId) { [string]$run.databaseId } else { [string]$run.id }
            # REST runs carry both, and there url is the API address.
            $url = if ($null -ne $run.html_url) { [string]$run.html_url } else { [string]$run.url }
            if ($id -notmatch '^\d+$') { continue }
            $hasShots = $false
            $artPage = 1
            $seenArts = 0
            $artComplete = $true
            while ($true) {
                $artRaw = Invoke-Native gh @('api', "repos/$Repo/actions/runs/$id/artifacts?per_page=100&page=$artPage")
                if ($LASTEXITCODE -ne 0 -or -not $artRaw) {
                    $artComplete = $false
                    break
                }
                try {
                    $arts = ($artRaw -join "`n") | ConvertFrom-Json
                } catch {
                    $artComplete = $false
                    break
                }
                if ($null -eq $arts -or $null -eq $arts.PSObject.Properties['artifacts'] -or $null -eq $arts.artifacts) {
                    $artComplete = $false
                    break
                }
                $pageArts = @($arts.artifacts | Where-Object { $null -ne $_ })
                $seenArts += $pageArts.Count
                if (@($pageArts | Where-Object { $_ -and $_.name -ceq 'result-test' -and -not $_.expired }).Count -gt 0) {
                    $hasShots = $true
                    break
                }
                $totalArts = if ($null -ne $arts.PSObject.Properties['total_count'] -and $null -ne $arts.total_count) { [int]$arts.total_count } else { -1 }
                if ($totalArts -ge 0 -and $seenArts -ge $totalArts) { break }
                if ($pageArts.Count -eq 0) {
                    if ($totalArts -gt $seenArts) { $artComplete = $false }
                    break
                }
                if ($totalArts -lt 0 -and $pageArts.Count -lt 100) { break }
                $artPage++
            }
            if (-not $hasShots) {
                if (-not $artComplete) { $failedArtifacts.Add($id) }
                continue
            }
            $dir = Join-Path ([IO.Path]::GetTempPath()) ('tachyon-shots-src-' + [guid]::NewGuid().ToString('N'))
            try {
                Invoke-Native gh @('run', 'download', $id, '--repo', $Repo, '--name', 'test-report', '--dir', $dir) | Out-Null
                $srcPath = Join-Path $dir 'source.json'
                if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $srcPath -PathType Leaf)) { continue }
                $src = [IO.File]::ReadAllText($srcPath) | ConvertFrom-Json
                if ($src.tree -ceq $Tree) {
                    return [pscustomobject]@{ RunId = $id; Url = $url }
                }
            } finally {
                if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
            }
        }
        return $null
    }

    if ($null -ne $Runs) {
        $seenRuns = @($Runs).Count
        $hit = Test-ShotCandidates $Runs
        if ($hit) { return $hit }
    } else {
        $page = 1
        while ($true) {
            $res = Invoke-GitHubNative -Action 'looking for a completed run with screenshots' -MaxAttempts 2 -Arguments @(
                'api', "repos/$Repo/actions/workflows/tests.yml/runs?status=success&per_page=100&page=$page"
            )
            if ($res.ExitCode -ne 0 -or -not $res.Output) {
                $runListError = if ($res.RateLimitMessage) { $res.RateLimitMessage } elseif ($res.Stderr) { $res.Stderr } else { "empty response reading page $page" }
                break
            }
            try {
                $data = ($res.Output -join "`n") | ConvertFrom-Json
            } catch {
                $runListError = "invalid JSON reading page $page ($($_.Exception.Message))"
                break
            }
            if ($null -eq $data -or $null -eq $data.PSObject.Properties['workflow_runs'] -or $null -eq $data.workflow_runs) {
                $runListError = "unexpected response reading page $page (missing workflow_runs)"
                break
            }
            $pageRuns = @($data.workflow_runs | Where-Object { $null -ne $_ })
            $seenRuns += $pageRuns.Count
            $totalRuns = if ($null -ne $data.PSObject.Properties['total_count'] -and $null -ne $data.total_count) { [int]$data.total_count } else { -1 }
            if ($pageRuns.Count -gt 0) {
                $hit = Test-ShotCandidates $pageRuns
                if ($hit) { return $hit }
                if ($null -ne $cutoff) {
                    $lastRun = $pageRuns[-1]
                    $lastCreated = [datetimeoffset]::MinValue
                    if ($lastRun.created_at -and [datetimeoffset]::TryParse([string]$lastRun.created_at, [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::RoundtripKind, [ref]$lastCreated) -and $lastCreated -lt $cutoff) {
                        $stoppedByAge = $true
                        break
                    }
                }
            }
            if ($totalRuns -ge 0 -and $seenRuns -ge $totalRuns) { break }
            if ($pageRuns.Count -eq 0) {
                if ($totalRuns -gt $seenRuns) {
                    $runListError = "incomplete run history (read $seenRuns of $totalRuns runs)"
                }
                break
            }
            if ($totalRuns -lt 0 -and $pageRuns.Count -lt 100) { break }
            $page++
        }
    }

    if ($runListError) {
        Write-Host "Screenshot reuse search stopped early after checking $seenRuns run(s): $runListError. Pass -CheckRun <id> -DownloadShots <dir> for a known run." -ForegroundColor Yellow
    }
    if ($failedArtifacts.Count -gt 0) {
        Write-Host "Could not fully inspect artifacts for candidate run(s): $($failedArtifacts -join ', '). Pass -CheckRun <id> -DownloadShots <dir> for a known run." -ForegroundColor Yellow
    }
    if ($stoppedByAge) {
        Write-Host "No reusable screenshots found in $seenRuns successful run(s) from the last $MaxAgeDays day(s) (result-test retention is 7 days). Older runs were not checked; pass -ShotsMaxAgeDays 0 to search all history, or -CheckRun <id> -DownloadShots <dir> for a known run." -ForegroundColor Yellow
    }
    return $null
}

# Checks all workflow runs on $Branch across pages before a branch can be deleted.
# Returns Status = 'active' (do not delete), 'unknown' (incomplete/unreadable, do not delete), or 'none'.
function Test-BranchHasActiveRun {
    param(
        [Parameter(Mandatory)][string]$Repo,
        [Parameter(Mandatory)][string]$Branch
    )
    $encoded = [uri]::EscapeDataString($Branch)
    $page = 1
    $checked = 0
    while ($true) {
        $raw = Invoke-Native gh @('api', "repos/$Repo/actions/runs?branch=$encoded&per_page=100&page=$page")
        if ($LASTEXITCODE -ne 0 -or -not $raw) {
            $reason = if ($script:NativeStderr) { $script:NativeStderr } else { "empty response on page $page" }
            return [pscustomobject]@{ Status = 'unknown'; Reason = "API error reading page $page ($reason)"; CheckedRuns = $checked }
        }
        try {
            $data = ($raw -join "`n") | ConvertFrom-Json
        } catch {
            return [pscustomobject]@{ Status = 'unknown'; Reason = "invalid JSON on page $page ($($_.Exception.Message))"; CheckedRuns = $checked }
        }
        $runs = @($data.workflow_runs)
        $checked += $runs.Count
        foreach ($run in $runs) {
            if ($run -and $run.status -ne 'completed') {
                $runId = if ($null -ne $run.id) { [string]$run.id } else { [string]$run.databaseId }
                return [pscustomobject]@{ Status = 'active'; RunId = $runId; RunStatus = [string]$run.status; CheckedRuns = $checked }
            }
        }
        $total = if ($null -ne $data.PSObject.Properties['total_count'] -and $null -ne $data.total_count) { [int]$data.total_count } else { -1 }
        if ($total -ge 0 -and $checked -ge $total) { break }
        if ($runs.Count -eq 0) {
            if ($total -gt $checked) {
                return [pscustomobject]@{ Status = 'unknown'; Reason = "incomplete run history (read $checked of $total runs)"; CheckedRuns = $checked }
            }
            break
        }
        if ($total -lt 0 -and $runs.Count -lt 100) { break }
        $page++
    }
    return [pscustomobject]@{ Status = 'none'; CheckedRuns = $checked }
}

# Parses the UTC timestamp encoded in a test-run/* branch name, or returns $null.
function Get-TestRunBranchTime {
    param([string]$Branch)
    if ($Branch -match '^test-run/.*(\d{8})-(\d{6})-[0-9a-f]{6}$') {
        $raw = $Matches[1] + $Matches[2]
        $parsed = [datetimeoffset]::MinValue
        if ([datetimeoffset]::TryParseExact($raw, 'yyyyMMddHHmmss', [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::AssumeUniversal, [ref]$parsed)) {
            return $parsed
        }
    }
    return $null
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
    Invoke-Native git @('-C', $RepoRoot, 'fetch', '--quiet', '--no-tags', 'origin', 'main') | Out-Null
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
