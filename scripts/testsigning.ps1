# Turn Windows test-signing mode on/off (admin; reboot required afterwards).
# Test signing is ignored while Secure Boot is enabled - disable it in UEFI first.
#Requires -RunAsAdministrator
param([Parameter(Mandatory)][ValidateSet('on', 'off')][string]$State)
bcdedit /set testsigning $State
if ($LASTEXITCODE -eq 0) { Write-Host "testsigning $State - reboot to apply." -ForegroundColor Yellow }
