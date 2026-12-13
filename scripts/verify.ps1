# Show which driver/filter the BCM20702 uses and what bcbtums_rs reported.
param([string]$HardwareId = 'USB\VID_0A5C&PID_6417')
$dev = Get-PnpDevice -PresentOnly | Where-Object { $_.InstanceId -like "$HardwareId*" } | Select-Object -First 1
if (-not $dev) { throw "device $HardwareId not present" }
$key = "HKLM:\SYSTEM\CurrentControlSet\Enum\$($dev.InstanceId)"
$p   = Get-ItemProperty $key
$dp  = Get-ItemProperty "$key\Device Parameters"
$res = switch ($dp.PatchRamResult) { 0 {'patched'} 1 {'already current'} 256 {'cannot read hex'} 257 {'bad hex'} 258 {'select config failed'} 512 {'ROM reset issued (old build shown)'} 511 {'download failed'} default {"n/a"} }
[pscustomobject]@{
    Device         = $dev.FriendlyName
    Status         = $dev.Status
    Inf            = (Get-PnpDeviceProperty -InstanceId $dev.InstanceId -KeyName DEVPKEY_Device_DriverInfPath).Data
    Provider       = (Get-PnpDeviceProperty -InstanceId $dev.InstanceId -KeyName DEVPKEY_Device_DriverProvider).Data
    LowerFilters   = ($p.LowerFilters -join ',')
    PatchFile      = $dp.RAMPatchFileName
    PatchRamResult = "$($dp.PatchRamResult) ($res)"
    PatchRamBuild  = $dp.PatchRamBuild
    FilterService  = (Get-Service bcbtums_rs -ErrorAction SilentlyContinue).Status
} | Format-List
