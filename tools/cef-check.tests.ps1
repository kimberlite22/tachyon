$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'cef-check.ps1')
$vars = [Diagnostics.ProcessStartInfo]::new().EnvironmentVariables
$vars.Remove('CEF_PATH')
$vars.Remove('CMAKE_BUILD_PARALLEL_LEVEL')
Set-CefCheckEnvironment $vars 'C:\fixture' 2
if ($vars['CEF_PATH'] -ne 'C:\fixture\cef-cache' -or $vars['CMAKE_BUILD_PARALLEL_LEVEL'] -ne '2') { throw 'Missing CEF defaults' }
$vars['CEF_PATH'] = 'C:\custom'
$vars['CMAKE'] = 'custom-cmake.exe'
Set-CefCheckEnvironment $vars 'C:\fixture' 4
if ($vars['CEF_PATH'] -ne 'C:\custom' -or $vars['CMAKE'] -ne 'custom-cmake.exe' -or $vars['CMAKE_BUILD_PARALLEL_LEVEL'] -ne '2') { throw 'Overrode a caller setting' }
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
    if (Find-CefSdkLibPaths x64 @($dir) '') { throw 'Missing UCRT went unnoticed' }
    New-Item -ItemType File -Path (Join-Path $crt 'ucrt.lib') | Out-Null
    $libs = Find-CefSdkLibPaths x64 @($dir) ''
    if ($libs.Kernel32 -ne (Join-Path $um 'kernel32.lib') -or $libs.Ucrt -ne (Join-Path $crt 'ucrt.lib')) { throw 'Complete SDK was missed' }
    if (Find-CefSdkLibPaths arm64 @($dir) '') { throw 'Wrong architecture matched' }
    $libs = Find-CefSdkLibPaths x64 @() "$um;$crt"
    if ($libs.Kernel32 -ne (Join-Path $um 'kernel32.lib') -or $libs.Ucrt -ne (Join-Path $crt 'ucrt.lib')) { throw 'Developer shell SDK was missed' }
} finally {
    Remove-Item -LiteralPath $dir -Recurse -Force
}
