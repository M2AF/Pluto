# Builds target\dist\Pluto.exe for publishing, without this PC's folder names in it.
#   pwsh tools/release.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Push-Location $root
try {
    $cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$HOME\.cargo" }
    # Later rules win, so the narrowest comes last. 0x1f separates arguments.
    $env:CARGO_ENCODED_RUSTFLAGS = @("--remap-path-prefix=$HOME=home", "--remap-path-prefix=$cargo=cargo", "--remap-path-prefix=$root=pluto") -join [char]0x1f
    $version = (cargo pkgid -p pluto) -replace '.*[#@]'
    if ((Get-Content app.rc -Raw) -notmatch [regex]::Escape("`"FileVersion`", `"$version`"")) { throw "app.rc is not at version $version" }
    # Its own folder: other flags would otherwise rebuild everything each time.
    cargo build --release --locked --target-dir target\publish
    if ($LASTEXITCODE) { throw 'the build failed' }
    $built = 'target\publish\release\pluto.exe'
    $bytes = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes("$root\$built"))
    # As a folder only: the blocking lists hold domains that may contain the name.
    $user = [regex]::Escape($env:USERNAME)
    if ($bytes -match '(?i)[a-z]:[\\/]users[\\/]' -or $bytes -match "(?i)[\\/]$user[\\/]") { throw "$built names a folder or user on this PC" }
    $null = New-Item -ItemType Directory -Force target\dist
    Copy-Item $built target\dist\Pluto.exe
    Copy-Item LICENSE, THIRD-PARTY-LICENSES.txt target\dist
    "Pluto $version"
    Get-FileHash target\dist\Pluto.exe -Algorithm SHA256 | Format-List
} finally {
    Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction Ignore
    Pop-Location
}
