# P/Invoke for newdev.dll!UpdateDriverForPlugAndPlayDevicesW (INSTALLFLAG_FORCE = 1).
if (-not ('NewDev' -as [type])) {
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NewDev {
    [DllImport("newdev.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern bool UpdateDriverForPlugAndPlayDevices(
        IntPtr hwndParent, string HardwareId, string FullInfPath, uint InstallFlags, out bool bRebootRequired);
}
'@
}
