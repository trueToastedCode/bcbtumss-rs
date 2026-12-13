# Put Broadcom's original bcbtums driver back and remove bcbtums_rs.
#Requires -RunAsAdministrator
param([string]$HardwareId = 'USB\VID_0A5C&PID_6417')
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'newdev.ps1')
$drivers = Get-WindowsDriver -Online
$orig = $drivers | Where-Object { $_.OriginalFileName -like '*\bcbtums.inf' } | Select-Object -First 1
$ours = $drivers | Where-Object { $_.OriginalFileName -like '*\bcbtums_rs.inf' }
if ($orig) {
    $reboot = $false
    $inf = Join-Path $env:SystemRoot "INF\$($orig.Driver)"
    if (-not [NewDev]::UpdateDriverForPlugAndPlayDevices([IntPtr]::Zero, $HardwareId, $inf, 1, [ref]$reboot)) {
        Write-Warning "restoring $inf failed: Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())"
    } else { Write-Host "Restored Broadcom driver ($($orig.Driver))" -ForegroundColor Green }
} else {
    Write-Warning 'Original bcbtums.inf not in the driver store; reinstall it from the Broadcom package.'
}
foreach ($d in $ours) { pnputil /delete-driver $d.Driver /uninstall /force }
