# Install the test-signed bcbtums_rs package on the BCM20702 (VID_0A5C&PID_6417).
# Requires: admin, test signing ON (scripts\testsigning.ps1 on + reboot).
# Undo with scripts\rollback.ps1.
#Requires -RunAsAdministrator
param([string]$HardwareId = 'USB\VID_0A5C&PID_6417')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$pkg  = Join-Path $root 'out\package'
$inf  = Join-Path $pkg 'bcbtums_rs.inf'
if (-not (Test-Path $inf)) { throw "no package at $pkg - run scripts\build.ps1 first" }

if (-not ((bcdedit /enum '{current}') -match 'testsigning\s+Yes')) {
    throw 'Test signing is OFF. Run scripts\testsigning.ps1 on, disable Secure Boot, reboot.'
}

Import-Certificate -FilePath (Join-Path $pkg 'bcbtums_rs_test.cer') -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
Import-Certificate -FilePath (Join-Path $pkg 'bcbtums_rs_test.cer') -CertStoreLocation Cert:\LocalMachine\TrustedPublisher | Out-Null

. (Join-Path $PSScriptRoot 'newdev.ps1')
# Broadcom's WHQL package outranks a test-signed one, so force our INF onto the device.
$reboot = $false
if (-not [NewDev]::UpdateDriverForPlugAndPlayDevices([IntPtr]::Zero, $HardwareId, $inf, 1, [ref]$reboot)) {
    throw "UpdateDriverForPlugAndPlayDevices failed: Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())"
}
Write-Host "Installed bcbtums_rs (reboot needed: $reboot)" -ForegroundColor Green
& (Join-Path $PSScriptRoot 'verify.ps1') -HardwareId $HardwareId
