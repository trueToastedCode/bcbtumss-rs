# Switch the BCM20702 back from WinUSB to the bcbtums_rs Bluetooth driver. Admin.
#Requires -RunAsAdministrator
param([string]$HardwareId = 'USB\VID_0A5C&PID_6417')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$inf  = Join-Path $root 'out\package\bcbtums_rs.inf'
. (Join-Path $PSScriptRoot 'newdev.ps1')
$reboot = $false
if (-not [NewDev]::UpdateDriverForPlugAndPlayDevices([IntPtr]::Zero, $HardwareId, $inf, 1, [ref]$reboot)) {
    throw "UpdateDriverForPlugAndPlayDevices failed: Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())"
}
Write-Host "BCM20702 -> bcbtums_rs (reboot needed: $reboot)" -ForegroundColor Green
