$ErrorActionPreference = 'Stop'
# Redirect the installer to a disposable fixture without adding a destination
# override to the elevated installation command.
$root = Join-Path $env:RUNNER_TEMP ([guid]::NewGuid().ToString('N'))
$current = Join-Path $root 'current'
New-Item -ItemType Directory -Path $current | Out-Null
$installer = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'install.ps1')
$assignment = '$root = Join-Path ([Environment]::GetFolderPath(''ProgramFiles'')) ''TachyonDesk'''
if (!$installer.Contains($assignment)) { throw 'Unexpected installation root.' }
$install = [scriptblock]::Create($installer.Replace($assignment, '$root = $fixture'))
$fixture = $root
$pair = Join-Path $root 'pair.json'
$source = Join-Path $root 'TachyonDesk.exe'
$exe = Join-Path $current 'TachyonDesk.exe'
$link = Join-Path $current 'tachyon-desk-link.exe'
$record = @{operatorSid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value} | ConvertTo-Json
[IO.File]::WriteAllText($pair,$record)
[IO.File]::WriteAllText($source,'new')
[IO.File]::WriteAllText($exe,'old')
[IO.File]::WriteAllText($link,'busy')
$hash = (Get-FileHash -LiteralPath $source).Hash
$lock = [IO.File]::Open($link,'Open','Read','None')
try {
    try {
        & $install -Source $root -CompanionOnly -CompanionHash ('0' * 64)
        throw 'Bad digest accepted.'
    } catch { if ($_ -notmatch 'Unexpected hash') { throw } }
    & $install -Source $root -CompanionOnly -CompanionHash $hash.ToLowerInvariant()
    & $install -Source $root -CompanionOnly -CompanionHash $hash.ToUpperInvariant()
} finally { $lock.Dispose() }
$backup = @(Get-ChildItem -LiteralPath $current -Filter 'TachyonDesk.previous-*.exe')
if ($backup.Count -ne 1 -or [IO.File]::ReadAllText($backup[0].FullName) -ne 'old' -or
    [IO.File]::ReadAllText($exe) -ne 'new' -or [IO.File]::ReadAllText($pair) -cne $record -or
    [IO.File]::ReadAllText($link) -ne 'busy' -or (Test-Path -LiteralPath (Join-Path $root 'pair2.json'))) {
    throw 'Companion replacement did not preserve the installation.'
}
