# Run Ghidra headless on the combined ROM+patch image and regenerate re\patch_catalog.md.
#   powershell -ExecutionPolicy Bypass -File tools\ghidra\run.ps1 [-Reimport]
# Uses a private Ghidra settings dir (C:\Scripts\gh) - the default one under
# %APPDATA% trips a Felix/OSGi "data file must be inside the data dir" error here.
param([switch]$Reimport, [string]$Ghidra = "$env:LOCALAPPDATA\Programs\ghidra_12.2_PUBLIC", [string]$Work = 'C:\Scripts\gh')
$ErrorActionPreference = 'Stop'
$src = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
New-Item -ItemType Directory "$Work\settings", "$Work\home", "$Work\tmp", "$Work\proj" -Force | Out-Null
$env:_JAVA_OPTIONS = "-Dapplication.settingsdir=$Work\settings -Duser.home=$Work\home -Djava.io.tmpdir=$Work\tmp"
$h = Join-Path $Ghidra 'support\analyzeHeadless.bat'
$script = @('-scriptPath', "$src\tools\ghidra", '-postScript', 'PatchCatalog.java', "$src\dumps\patch_sites.csv", "$src\re\patch_catalog.md")
New-Item -ItemType Directory "$src\re" -Force | Out-Null
$ErrorActionPreference = 'Continue'   # java writes notes to stderr
if ($Reimport -or -not (Test-Path "$Work\proj\bcm20702.rep")) {
    & $h "$Work\proj" bcm20702 -import "$src\dumps\combined_rom_patch1780.bin" -overwrite -processor ARM:LE:32:v5t `
        -loader BinaryLoader -loader-baseAddr 0x0 @script *>&1 | Out-File -Encoding utf8 "$src\re\ghidra.log"
} else {
    & $h "$Work\proj" bcm20702 -process combined_rom_patch1780.bin -noanalysis @script *>&1 | Out-File -Encoding utf8 "$src\re\ghidra.log"
}
Get-Content "$src\re\ghidra.log" | Select-String 'seeded|wrote|SCRIPT ERROR|thumbFunc' | Select-Object -First 20 | ForEach-Object { $_.Line }
