# Switch the BCM20702 to WinUSB for firmware work (Bluetooth goes OFF). Admin.
#Requires -RunAsAdministrator
param([string]$HardwareId = 'USB\VID_0A5C&PID_6417')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$inf  = Join-Path $root 'out\winusb\bcm20702_winusb.inf'
if (-not (Test-Path $inf)) { throw "run scripts\build-devtools.ps1 first" }
. (Join-Path $PSScriptRoot 'newdev.ps1')
$reboot = $false
if (-not [NewDev]::UpdateDriverForPlugAndPlayDevices([IntPtr]::Zero, $HardwareId, $inf, 1, [ref]$reboot)) {
    throw "UpdateDriverForPlugAndPlayDevices failed: Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())"
}
Write-Host "BCM20702 -> WinUSB (reboot needed: $reboot)" -ForegroundColor Yellow
