# Build the chip firmware and package it as a patchram .hex.
#   powershell -ExecutionPolicy Bypass -File chipfw\build.ps1
# Output: fw-out\BCM20702A1_bcbtums-rs.0000.<BUILD>.hex  (BUILD from chipfw/src/main.rs)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$build = [int]((Select-String -Path "$PSScriptRoot\src\main.rs" -Pattern 'pub const BUILD: u16 = (\d+);').Matches[0].Groups[1].Value)
Push-Location $PSScriptRoot
cargo build --release
if ($LASTEXITCODE -ne 0) { Pop-Location; throw 'chipfw build failed' }
Pop-Location
$elf = Join-Path $PSScriptRoot 'target\thumbv4t-none-eabi\release\chipfw'
$hw  = Join-Path $root 'firmware\BCM20702A1_001.002.014.1502.1780.hex'
$out = Join-Path $root "fw-out\BCM20702A1_bcbtums-rs.0000.$build.hex"
New-Item -ItemType Directory (Join-Path $root 'fw-out') -Force | Out-Null
# verify word patches against the pristine ROM dump when we have one (not in git)
$rom = Join-Path $root 'dumps\rom_BCM20702A1_220e_pristine.bin'
$romArgs = if (Test-Path $rom) { @('--rom', $rom) } else { @() }
Push-Location $root
cargo run -q --release -p bcm-fwimage --bin bcmfw -- build --hw $hw --build $build --name 'bcbtums-rs open firmware' --elf $elf @romArgs -o $out
if ($LASTEXITCODE -ne 0) { Pop-Location; throw 'bcmfw failed' }
Pop-Location
Write-Host "firmware: $out" -ForegroundColor Green
