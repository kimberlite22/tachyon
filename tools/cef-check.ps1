function Set-CefCheckEnvironment {
    param($Variables, [string]$Target, [int]$Jobs)
    if (-not $Variables['CEF_PATH']) {
        $Variables['CEF_PATH'] = Join-Path $Target 'cef-cache'
    }
    if (-not $Variables['CMAKE_BUILD_PARALLEL_LEVEL']) {
        $Variables['CMAKE_BUILD_PARALLEL_LEVEL'] = "$Jobs"
    }
    # Existing terminal sessions can still have the PATH from before CMake was installed.
    if (-not $Variables['CMAKE'] -and -not (Get-Command cmake.exe -ErrorAction SilentlyContinue)) {
        $cmake = Join-Path $env:ProgramFiles 'CMake\bin\cmake.exe'
        if (Test-Path -LiteralPath $cmake -PathType Leaf) { $Variables['CMAKE'] = $cmake }
    }
}

# Keep the compiler choice inside the Cargo child process. Other projects may depend on GNU.
function Get-CefRustToolchain {
    param([string]$Active, [string[]]$Installed)
    if ($Active -match '-windows-msvc$') { return '' }
    if ($Active -notmatch '^(?:.*-)?(x86_64|aarch64)-pc-windows-gnu(?:llvm)?$') {
        throw "Cannot select a Windows MSVC toolchain for $Active."
    }
    $target = "stable-$($Matches[1])-pc-windows-msvc"
    if ($target -notin $Installed) {
        throw "CEF requires MSVC. $target is not installed."
    }
    return $target
}

function Find-CefSdkLibPaths {
    param([string]$Arch, [string[]]$Roots, [string]$LibraryPath)
    # A developer shell can point at a custom SDK outside the registered KitsRoot.
    $kernel32 = ''
    $ucrt = ''
    foreach ($dir in ($LibraryPath -split ';')) {
        if (-not $dir) { continue }
        $k = Join-Path $dir 'kernel32.lib'
        $u = Join-Path $dir 'ucrt.lib'
        if (-not $kernel32 -and (Test-Path -LiteralPath $k -PathType Leaf)) { $kernel32 = $k }
        if (-not $ucrt -and (Test-Path -LiteralPath $u -PathType Leaf)) { $ucrt = $u }
    }
    if ($kernel32 -and $ucrt) {
        return [pscustomobject]@{ Kernel32 = $kernel32; Ucrt = $ucrt }
    }
    foreach ($root in ($Roots | Where-Object { $_ } | Select-Object -Unique)) {
        $lib = Join-Path $root 'Lib'
        if (-not (Test-Path -LiteralPath $lib -PathType Container)) { continue }
        foreach ($version in (Get-ChildItem -LiteralPath $lib -Directory)) {
            $k = Join-Path $version.FullName "um\$Arch\kernel32.lib"
            $u = Join-Path $version.FullName "ucrt\$Arch\ucrt.lib"
            if ((Test-Path -LiteralPath $k -PathType Leaf) -and (Test-Path -LiteralPath $u -PathType Leaf)) {
                return [pscustomobject]@{ Kernel32 = $k; Ucrt = $u }
            }
        }
    }
    return $null
}
