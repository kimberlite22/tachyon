$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'cef-check.ps1')
$gnu = 'x86_64-pc-windows-gnu'
$msvc = 'stable-x86_64-pc-windows-msvc'
if ((Get-CefRustToolchain $gnu @($gnu, $msvc)) -ne $msvc) { throw 'GNU was not redirected' }
if (Get-CefRustToolchain 'x86_64-pc-windows-msvc' @()) { throw 'Changed a working toolchain' }
$missing = $false
try { Get-CefRustToolchain $gnu @($gnu) } catch { $missing = "$_" -like '*not installed*' }
if (-not $missing) { throw 'Missing MSVC not reported' }
$dir = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
try {
    $um = Join-Path $dir 'Lib\10.0.1\um\x64'
    $crt = Join-Path $dir 'Lib\10.0.1\ucrt\x64'
    New-Item -ItemType Directory -Force -Path $um,$crt | Out-Null
    New-Item -ItemType File -Path (Join-Path $um 'kernel32.lib') | Out-Null
    if (Test-CefSdk x64 @($dir) '') { throw 'Missing UCRT went unnoticed' }
    New-Item -ItemType File -Path (Join-Path $crt 'ucrt.lib') | Out-Null
    if (-not (Test-CefSdk x64 @($dir) '')) { throw 'Complete SDK was missed' }
    if (Test-CefSdk arm64 @($dir) '') { throw 'Wrong architecture matched' }
    if (-not (Test-CefSdk x64 @() "$um;$crt")) { throw 'Developer shell SDK was missed' }
} finally {
    Remove-Item -LiteralPath $dir -Recurse -Force
}
