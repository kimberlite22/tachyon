#Requires -RunAsAdministrator
[CmdletBinding(DefaultParameterSetName='Full')]
param(
    [Parameter(Mandatory)][string]$Source,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$CompanionHash,
    [Parameter(Mandatory,ParameterSetName='Full')][ValidatePattern('^[0-9a-f]{64}$')][string]$LinkHash,
    [Parameter(Mandatory,ParameterSetName='Companion')][switch]$CompanionOnly,
    [Parameter(ParameterSetName='Full')]
    [ValidateRange(1,4)][int]$Desktops = 2,
    [Parameter(ParameterSetName='Full')][switch]$ReplaceHelper
)
$ErrorActionPreference = 'Stop'
$root = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'TachyonDesk'
$current = Join-Path $root 'current'
$operator = [Security.Principal.WindowsIdentity]::GetCurrent().User
$files = @{'TachyonDesk.exe'=$CompanionHash}
if (!$CompanionOnly) { $files['tachyon-desk-link.exe'] = $LinkHash }
foreach ($name in $files.Keys) {
    $sourceFile = Join-Path $Source $name
    if ((Get-FileHash -LiteralPath $sourceFile).Hash -ne $files[$name]) { throw "Unexpected hash for $name" }
}
function Set-DeskFolder([string]$Path) {
    if (!(Test-Path -LiteralPath $Path)) { New-Item -ItemType Directory -Path $Path | Out-Null }
    $folder = Get-Item -LiteralPath $Path -Force
    if (!$folder.PSIsContainer -or ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Desk requires a normal directory under Program Files.'
    }
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetAccessRuleProtection($true, $false)
    $admin = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
    $acl.SetOwner($admin)
    foreach ($principal in @($admin,[Security.Principal.SecurityIdentifier]::new('S-1-5-18'),$operator)) {
        $rights = if ($principal -eq $operator) { 'ReadAndExecute' } else { 'FullControl' }
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $principal,$rights,'ContainerInherit, ObjectInherit','None','Allow'))
    }
    Set-Acl -LiteralPath $Path -AclObject $acl
}
if ($CompanionOnly -and !(Test-Path -LiteralPath $root)) { throw 'No existing Desk installation.' }
if (!(Test-Path -LiteralPath $root)) { Set-DeskFolder $root }
if ((Get-Item -Force -LiteralPath $root).Attributes -band [IO.FileAttributes]::ReparsePoint) {
    throw 'The installation folder cannot be a link.'
}
$pairings = @{}
foreach ($slot in 1..4) {
    $file = if ($slot -eq 1) { 'pair.json' } else { "pair$slot.json" }
    $target = Join-Path $root $file
    if (Test-Path -LiteralPath $target) {
        if ((Get-Item -Force -LiteralPath $target).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'The pairing cannot be a link.'
        }
        $previous = Get-Content -Raw -LiteralPath $target | ConvertFrom-Json
        if ($previous.operatorSid -ne $operator.Value) { throw 'Another Windows account owns this setup.' }
        if ($CompanionOnly) {
            $pairings[$target] = $previous
            continue
        }
        if ($slot -gt $Desktops) { throw 'There are more desktops already configured. Keep those slots when upgrading.' }
        if ($previous.workerSid -ne $operator.Value) {
            if (!$ReplaceHelper -or $slot -ne 1) { throw 'Disconnect the previous helper first and explicitly choose -ReplaceHelper.' }
            [IO.File]::Copy($target,(Join-Path $root 'previous-helper.json'),$false)
        } else {
            if ($previous.slot -ne $slot -or !$previous.client) { throw 'Unexpected desktop pairing.' }
            $previous.linkHash = $LinkHash
            $pairings[$target] = $previous
            continue
        }
    }
    if (!$CompanionOnly -and $slot -le $Desktops) {
        $pairings[$target] = @{
            operatorSid=$operator.Value; workerSid=$operator.Value; slot=$slot; linkHash=$LinkHash
            pipe=[guid]::NewGuid().ToString('N'); client="Desk$slot-" + [guid]::NewGuid().ToString('N').Substring(0,8)
        }
    }
}
if ($CompanionOnly) {
    if (!$pairings.Count) { throw 'No existing Desk pairing.' }
    $folder = Get-Item -LiteralPath $current -Force
    if (!$folder.PSIsContainer -or ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Desk requires a normal installation directory.'
    }
    $exe = Get-Item -LiteralPath (Join-Path $current 'TachyonDesk.exe') -Force
    if ($exe.PSIsContainer -or ($exe.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Desk requires an existing companion file.'
    }
} else { Set-DeskFolder $current }
foreach ($name in $files.Keys) {
    $path = Join-Path $current $name
    if ((Test-Path -LiteralPath $path) -and (Get-FileHash -LiteralPath $path).Hash -eq $files[$name]) { continue }
    $stage = Join-Path $current ([guid]::NewGuid().ToString('N'))
    [IO.File]::Copy((Join-Path $Source $name),$stage,$false)
    if ((Get-FileHash -LiteralPath $stage).Hash -ne $files[$name]) { throw "Copy failed for $name" }
    if ($CompanionOnly) {
        $rollback = Join-Path $current ("TachyonDesk.previous-" + [guid]::NewGuid().ToString('N') + ".exe")
        [IO.File]::Replace($stage,$path,$rollback)
        Write-Output "Companion replaced. Rollback copy at $rollback. Running processes still use their loaded builds."
        return
    }
    if (Test-Path -LiteralPath $path) { [IO.File]::Replace($stage,$path,[NullString]::Value) }
    else { [IO.File]::Move($stage,$path) }
}
if ($CompanionOnly) { Write-Output 'The installed companion already matches.'; return }
foreach ($target in $pairings.Keys) {
    $stage = Join-Path $current ([guid]::NewGuid().ToString('N'))
    [IO.File]::WriteAllText($stage,($pairings[$target] | ConvertTo-Json -Compress))
    if (Test-Path -LiteralPath $target) { [IO.File]::Replace($stage,$target,[NullString]::Value) }
    else { [IO.File]::Move($stage,$target) }
}
Write-Output "Configured $Desktops desktops for this Windows account. No Windows accounts or RDP settings were changed."
