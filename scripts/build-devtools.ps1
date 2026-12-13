# Build the firmware dev tools: tools\bcmtool (release) and the test-signed
# WinUSB package in out\winusb. Run scripts\build.ps1 once before (creates the
# test certificate).
$ErrorActionPreference = 'Stop'
$src   = Split-Path $PSScriptRoot -Parent
$kit   = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0'
$pfx   = Join-Path $src 'certs\bcbtums_rs_test.pfx'
$pfxPw = 'bcbtums-rs-test'
function Run($exe, [string[]]$a) { & $exe @a; if ($LASTEXITCODE -ne 0) { throw "$exe failed ($LASTEXITCODE)" } }

Push-Location $src
Run cargo @('build', '--release', '-p', 'bcmtool')
Pop-Location
if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $src 'target' }
Copy-Item (Join-Path $env:CARGO_TARGET_DIR 'release\bcmtool.exe') (Join-Path $src 'bcmtool.exe') -Force

$out = Join-Path $src 'out\winusb'
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
New-Item -ItemType Directory $out | Out-Null
$inf = Join-Path $out 'bcm20702_winusb.inf'
Copy-Item (Join-Path $src 'driver\winusb\bcm20702_winusb.inx') $inf
Run "$kit\x64\stampinf.exe" @('-f', $inf, '-d', '*', '-a', 'amd64', '-v', '1.0.0.0')
Run "$kit\x86\Inf2Cat.exe" @("/driver:$out", '/os:10_X64,10_VB_X64')
Run "$kit\x64\signtool.exe" @('sign', '/fd', 'SHA256', '/f', $pfx, '/p', $pfxPw, (Join-Path $out 'bcm20702_winusb.cat'))
Write-Host "bcmtool.exe + $out ready" -ForegroundColor Green
