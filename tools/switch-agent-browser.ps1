<#
.SYNOPSIS
Switches the user's global agent browser bridge (~/.browser-bridge/config.json) between Tachyon and Vivaldi.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\switch-agent-browser.ps1 -Browser tachyon
powershell -ExecutionPolicy Bypass -File tools\switch-agent-browser.ps1 -Browser vivaldi
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('tachyon', 'vivaldi')]
    [string]$Browser
)

$ErrorActionPreference = 'Stop'
$cfgPath = Join-Path $env:USERPROFILE '.browser-bridge\config.json'
if (-not (Test-Path -LiteralPath $cfgPath)) {
    throw "Bridge config not found at $cfgPath"
}

$cfg = [IO.File]::ReadAllText($cfgPath) | ConvertFrom-Json
if ($cfg.PSObject.Properties['mode']) {
    $cfg.mode = $Browser
} else {
    $cfg | Add-Member -NotePropertyName 'mode' -NotePropertyValue $Browser
}

$tachyonBridge = Join-Path $PSScriptRoot 'tachyon-mcp-bridge.mjs'
if ($cfg.PSObject.Properties['tachyonBridge']) {
    $cfg.tachyonBridge = $tachyonBridge
} else {
    $cfg | Add-Member -NotePropertyName 'tachyonBridge' -NotePropertyValue $tachyonBridge
}

$json = ($cfg | ConvertTo-Json -Depth 6) + "`n"
[IO.File]::WriteAllText($cfgPath, $json, [Text.UTF8Encoding]::new($false))
Write-Host "Agent browser mode set to: $Browser" -ForegroundColor Green
Write-Host 'Restart MCP clients (or new sessions) for the change to take effect.'
