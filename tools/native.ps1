<#
.SYNOPSIS
Runs git or gh from the tools scripts without Windows PowerShell's stderr trap. Dot-source it.

.DESCRIPTION
Windows PowerShell 5.1 turns each line a native command writes to a redirected stderr into an
error record, and under $ErrorActionPreference = 'Stop' the first one ends the script even when
the command worked: git push always writes "To <remote>" there, and gh writes its update notice
and network retries there.
#>

# Runs $Exe with $Arguments and returns what it writes to stdout. What it writes to stderr is kept
# in $script:NativeStderr, and $LASTEXITCODE says whether it worked.
function Invoke-Native {
    param(
        [Parameter(Mandatory)][string]$Exe,
        [string[]]$Arguments = @()
    )
    $ErrorActionPreference = 'Continue'
    $stderr = [Collections.Generic.List[string]]::new()
    & $Exe @Arguments 2>&1 | ForEach-Object {
        if ($_ -is [Management.Automation.ErrorRecord]) { $stderr.Add("$_") } else { $_ }
    }
    $script:NativeStderr = ($stderr -join [Environment]::NewLine).Trim()
}
