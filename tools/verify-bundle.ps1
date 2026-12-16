# Verify every file that can be installed, including the Chromium engine.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Directory)
$ErrorActionPreference = 'Stop'
$files = Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\assets\windows-runtime.txt')
$hashes = @{}
foreach ($line in Get-Content -LiteralPath (Join-Path $Directory 'SHA256SUMS.txt')) {
    if ($line -notmatch '^([a-f0-9]{64})  (.+)$') { throw 'Malformed SHA256SUMS.txt' }
    $file = $Matches[2].Replace('\', '/')
    if ($file -notin $files -or $hashes.ContainsKey($file)) { throw "Unexpected bundle entry: $file" }
    $hashes[$file] = $Matches[1]
}
foreach ($file in $files) {
    $path = Join-Path $Directory $file
    if (-not $hashes.ContainsKey($file)) { throw "Missing SHA-256 for $file" }
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $hashes[$file]) {
        throw "SHA-256 mismatch for $file"
    }
}
Write-Host "Verified $($files.Count) files in $Directory"
