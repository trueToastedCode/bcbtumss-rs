# Deploy a firmware .hex for testing under Windows Bluetooth (admin).
#   scripts\fw-deploy.ps1 -Hex fw-out\BCM20702A1_bcbtums-rs.0000.3002.hex [-Probe "F0 FC 00; 01 10 00"]
# Copies the file to System32\drivers, points the driver at it (PatchRamFileOverride),
# enables the ROM reset, resets the controller (driver tap) and prints
# what the driver reported (PatchRamResult/Build, PatchRamProbeResult).
#Requires -RunAsAdministrator
param([Parameter(Mandatory)][string]$Hex, [string]$Probe = '', [string]$HardwareId = 'USB\VID_0A5C&PID_6417')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$hexPath = (Resolve-Path (Join-Path $root $Hex) -ErrorAction SilentlyContinue)
if (-not $hexPath) { $hexPath = Resolve-Path $Hex }
$name = Split-Path $hexPath -Leaf
Copy-Item $hexPath "$env:SystemRoot\System32\drivers\$name" -Force
$dev = Get-PnpDevice | Where-Object InstanceId -like "$HardwareId*" | Select-Object -First 1
$dp  = "HKLM:\SYSTEM\CurrentControlSet\Enum\$($dev.InstanceId)\Device Parameters"
Set-ItemProperty $dp PatchRamFileOverride $name
Set-ItemProperty $dp PatchRamRomReset 1 -Type DWord
if ($Probe) { Set-ItemProperty $dp PatchRamProbe $Probe } else { Remove-ItemProperty $dp PatchRamProbe -ErrorAction SilentlyContinue }
Remove-ItemProperty $dp PatchRamResult, PatchRamBuild, PatchRamProbeResult -ErrorAction SilentlyContinue
# Reload without touching PnP: crash the controller through the driver tap
# (Read_RAM 0x60000 bus-faults -> watchdog reset -> pristine ROM, USB
# re-enumeration); the driver then downloads PatchRamFileOverride. This is a
# surprise removal, so nothing (e.g. an open Bluetooth audio endpoint) can
# veto it, unlike a driver reinstall or pnputil /restart-device, which then
# leave the device waiting for a system restart.
$tool = Join-Path $root 'target\release\bcmtool.exe'
$ErrorActionPreference = 'Continue'   # the crash makes the command time out (stderr)
& $tool live wake "4D FC 05 00 00 06 00 04" 2>&1 | Out-Null
$ErrorActionPreference = 'Stop'
for ($i = 0; $i -lt 10 -and $null -eq (Get-ItemProperty $dp -Name PatchRamResult -ErrorAction SilentlyContinue); $i++) { Start-Sleep 2 }
if ($null -eq (Get-ItemProperty $dp -Name PatchRamResult -ErrorAction SilentlyContinue)) {
    # driver tap not available (driver not installed yet / WinUSB): reinstall the driver
    & (Join-Path $PSScriptRoot 'dev-driver.ps1') -HardwareId $HardwareId | Out-Null
}
$want = [int]($name -replace '.*\.(\d+)\.hex$', '$1')
for ($i = 0; $i -lt 20; $i++) {
    Start-Sleep 2
    $r = Get-ItemProperty $dp -ErrorAction SilentlyContinue
    if ($r.PatchRamResult -eq 0 -and $r.PatchRamBuild -eq $want -and (-not $Probe -or $r.PatchRamProbeResult)) { break }
}
$r = Get-ItemProperty $dp
"firmware      : $name"
"PatchRamResult: $($r.PatchRamResult)   PatchRamBuild: $($r.PatchRamBuild)"
if ($r.PatchRamProbeResult) { "probe results :"; $r.PatchRamProbeResult -split "`n" | Where-Object { $_ } | ForEach-Object { "  $_" } }
$d = Get-PnpDevice -PresentOnly | Where-Object InstanceId -like "$HardwareId*" | Select-Object -First 1
"device status : $($d.Status)"
