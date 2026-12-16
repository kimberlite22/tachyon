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

function Test-CefSdk {
    param([string]$Arch, [string[]]$Roots, [string]$LibraryPath)
    # A developer shell can point at a custom SDK outside the registered KitsRoot.
    $user = $false
    $runtime = $false
    foreach ($dir in ($LibraryPath -split ';')) {
        if (-not $dir) { continue }
        if (Test-Path -LiteralPath (Join-Path $dir 'kernel32.lib') -PathType Leaf) { $user = $true }
        if (Test-Path -LiteralPath (Join-Path $dir 'ucrt.lib') -PathType Leaf) { $runtime = $true }
    }
    if ($user -and $runtime) { return $true }
    foreach ($root in ($Roots | Where-Object { $_ } | Select-Object -Unique)) {
        $lib = Join-Path $root 'Lib'
        if (-not (Test-Path -LiteralPath $lib -PathType Container)) { continue }
        foreach ($version in (Get-ChildItem -LiteralPath $lib -Directory)) {
            if ((Test-Path -LiteralPath (Join-Path $version.FullName "um\$Arch\kernel32.lib") -PathType Leaf) -and
                (Test-Path -LiteralPath (Join-Path $version.FullName "ucrt\$Arch\ucrt.lib") -PathType Leaf)) {
                return $true
            }
        }
    }
    return $false
}
