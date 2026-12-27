# Builds the player as one exe to hand out and puts it in releases\
# as music.nikgob-<version>.exe, the version taken from Cargo.toml.
#
# The C runtime is linked in (crt-static), so the exe needs nothing but
# Windows itself. It is built in target\dist so the dev builds keep their
# own artifacts.
#
#   .\scripts\release.ps1          builds the pure release exe
#   .\scripts\release.ps1 -Force   rebuilds over an existing exe
#   .\scripts\release.ps1 -Dev     includes developer & demo tools (--features dev)
#   .\scripts\release.ps1 -TargetDir target  overrides Cargo target-dir (used by CI cache)

param(
    [switch]$Force,
    [switch]$Dev,
    [string]$TargetDir = 'target\dist'
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw 'no version in Cargo.toml' }
$suffix = if ($Dev) { "$version-dev" } else { $version }
$out = Join-Path $root "releases\music.nikgob-$suffix.exe"
if ((Test-Path $out) -and -not $Force) {
    throw "$out is already there: raise the version in Cargo.toml, or pass -Force"
}

$target = 'x86_64-pc-windows-msvc'
# The paths of this machine stay out of the exe (panic places, backtraces):
# the repo reads as nikgob\, the registry as cargo\, the toolchain as rustup\.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
$prevRustflags = $env:RUSTFLAGS
$prevLinker = $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER

$env:RUSTFLAGS = "-C target-feature=+crt-static --remap-path-prefix=$root=nikgob --remap-path-prefix=$cargoHome=cargo --remap-path-prefix=$rustupHome=rustup"
if (-not $prevLinker) {
    $lldCmd = Get-Command lld-link.exe -ErrorAction SilentlyContinue
    if ($lldCmd) {
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = $lldCmd.Source
    } elseif (Test-Path 'C:\Program Files\LLVM\bin\lld-link.exe') {
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = 'C:\Program Files\LLVM\bin\lld-link.exe'
    }
}

$extra = if ($Dev) { @('--features', 'dev') } else { @() }
try {
    cargo build --release --locked -p nikgob --target $target --target-dir $TargetDir @extra
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
} finally {
    if ($null -ne $prevRustflags) {
        $env:RUSTFLAGS = $prevRustflags
    } else {
        Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    }
    if ($null -ne $prevLinker) {
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = $prevLinker
    } else {
        Remove-Item Env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER -ErrorAction SilentlyContinue
    }
}

New-Item -ItemType Directory -Force releases | Out-Null
Copy-Item (Join-Path $TargetDir "$target\release\nikgob.exe") $out -Force
$mb = [math]::Round((Get-Item $out).Length / 1MB, 1)
Write-Host "releases\music.nikgob-$suffix.exe ($mb MB)"
