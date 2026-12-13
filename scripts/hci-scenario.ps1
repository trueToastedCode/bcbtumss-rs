# Record the HCI traffic of a fixed usage scenario for one firmware (admin).
#   scripts\hci-scenario.ps1 -Hex <firmware.hex> -Out <log.txt>
# Loads the firmware (clean ROM), records all HCI commands/events through the
# driver tap while the headset reconnects, streams A2DP (silence), opens the
# HFP microphone (eSCO) and idles. Run once per firmware and diff the logs.
#Requires -RunAsAdministrator
param([Parameter(Mandatory)][string]$Hex, [Parameter(Mandatory)][string]$Out, [int]$Seconds = 80)
$ErrorActionPreference = 'Continue'
$root = Split-Path $PSScriptRoot -Parent
$tool = Join-Path $root 'target\release\bcmtool.exe'
$outPath = if ([IO.Path]::IsPathRooted($Out)) { $Out } else { Join-Path $root $Out }
& (Join-Path $PSScriptRoot 'fw-deploy.ps1') -Hex $Hex | Select-Object -First 3
$rec = Start-Job -ArgumentList $tool, $outPath, $Seconds { param($t, $o, $s) & $t live record $o $s }
Start-Sleep 25
"A2DP render"; & $tool audio-test render "QC Ultra Stereo" 6 | Select-Object -Last 1
Start-Sleep 3
"HFP capture"; & $tool audio-test capture "Hands-Free" 6 | Select-Object -Last 2
Receive-Job $rec -Wait
