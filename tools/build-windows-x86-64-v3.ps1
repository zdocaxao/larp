# Builds larp.exe and larp-diag.exe for x86-64-v3-capable x64 CPUs.
# Use this when the build machine has AVX-512 (Ryzen 7000 and newer, Intel 11th
# gen desktop) but the game must also start on an AVX2-only CPU (Intel 4th to
# 10th gen, AMD Zen 3 and older). A build made with host-native codegen stops on
# those CPUs with 0xC000001D (invalid instruction) before it writes a log.
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools\build-windows-x86-64-v3.ps1
#
# Needs Rust stable, the Visual Studio 2022 C++ Build Tools and dxc.exe from
# the Windows 10/11 SDK, the same as a normal build.
#
# Note: Cargo gives CARGO_ENCODED_RUSTFLAGS, then RUSTFLAGS, precedence over
# build.rustflags from config files, so while this script has one of them set,
# config-file rustflags (linker arguments, --cfg, ...) do not apply to its
# builds. Flags supplied through the variables themselves are preserved (the
# baseline is appended) and both variables are restored in `finally`; move a
# config-file flag into RUSTFLAGS if a script build needs it. Target overrides
# supplied that way do not combine cleanly with the appended baseline — a
# feature enabled above x86-64-v3 survives it, a negation drops a baseline
# feature, and a caller target-cpu is replaced — so remove them when the
# artifact must run on every v3 CPU (README: Building for a CPU without
# AVX-512).

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'target\x86-64-v3'

# Find the artifacts where Cargo writes them instead of assuming
# target\release: CARGO_TARGET_DIR moves the target directory, and
# CARGO_BUILD_TARGET inserts the target triple.
$targetRoot = Join-Path $root 'target'
if ($env:CARGO_TARGET_DIR) {
    $targetRoot = $env:CARGO_TARGET_DIR
    if (-not [System.IO.Path]::IsPathRooted($targetRoot)) {
        $targetRoot = Join-Path $root $targetRoot
    }
}
$releaseDir = Join-Path $targetRoot 'release'
if ($env:CARGO_BUILD_TARGET) {
    $releaseDir = Join-Path (Join-Path $targetRoot $env:CARGO_BUILD_TARGET) 'release'
}
$target = Join-Path $releaseDir 'larp.exe'

$previousRustflags = $env:RUSTFLAGS
$previousEncodedRustflags = $env:CARGO_ENCODED_RUSTFLAGS
# Cargo prefers CARGO_ENCODED_RUSTFLAGS over RUSTFLAGS, so the baseline has to
# go where Cargo actually reads it. Cargo's encoded form separates arguments
# with the unit separator, 0x1f, instead of spaces.
$encodedSeparator = [string][char]0x1f
Push-Location $root
try {
    # Cargo hands each encoded argument to rustc as its own argument, so `-C`
    # and its value are two arguments in the encoded form.
    $baseline = "-C${encodedSeparator}target-cpu=x86-64-v3"
    if (-not [string]::IsNullOrEmpty($previousEncodedRustflags)) {
        # The caller uses the encoded form: append to it, so what they set
        # still reaches rustc.
        $env:CARGO_ENCODED_RUSTFLAGS = "$previousEncodedRustflags$encodedSeparator$baseline"
    } else {
        # No encoded flags: RUSTFLAGS is what Cargo reads, so the baseline is
        # appended there and the encoded variable stays unset - setting it
        # would make Cargo ignore the caller's RUSTFLAGS for both builds.
        if ([string]::IsNullOrEmpty($previousRustflags)) {
            $env:RUSTFLAGS = '-C target-cpu=x86-64-v3'
        } else {
            $env:RUSTFLAGS = "$previousRustflags -C target-cpu=x86-64-v3"
        }
        Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
    }

    New-Item -ItemType Directory -Force -Path $out | Out-Null

    Write-Host 'Building larp.exe for x86-64-v3...'
    cargo build --release -p larp
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Copy-Item -LiteralPath $target -Destination (Join-Path $out 'larp.exe') -Force

    Write-Host 'Building larp-diag.exe for x86-64-v3 (diagnostics)...'
    cargo build --release -p larp --features diagnostics
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Copy-Item -LiteralPath $target -Destination (Join-Path $out 'larp-diag.exe') -Force

    Write-Host ''
    Write-Host "Done. Copy both files into the Larp\bin folder: $out"
    Get-ChildItem -LiteralPath $out -Filter '*.exe' |
        ForEach-Object { '{0}  {1:N0} bytes  {2}' -f $_.Name, $_.Length, (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash }
}
finally {
    if ([string]::IsNullOrEmpty($previousEncodedRustflags)) {
        Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
    } else {
        $env:CARGO_ENCODED_RUSTFLAGS = $previousEncodedRustflags
    }
    if ([string]::IsNullOrEmpty($previousRustflags)) {
        Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    } else {
        $env:RUSTFLAGS = $previousRustflags
    }
    Pop-Location
}
