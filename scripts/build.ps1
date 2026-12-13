# Native build: tests the core, builds the WDM driver and creates a
# test-signed driver package in out\package.
#   powershell -ExecutionPolicy Bypass -File scripts\build.ps1
# Needs: VS 2022 Build Tools (MSVC), WDK 10.0.26100, LLVM (libclang), Rust (msvc).
$ErrorActionPreference = 'Stop'
$src   = Split-Path $PSScriptRoot -Parent
$out   = Join-Path $src 'out\package'
$certs = Join-Path $src 'certs'
$kit   = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0'
$hex   = 'BCM20702A1_001.002.014.1502.1780.hex'
$pfxPw = 'bcbtums-rs-test'      # test certificate only, never used for release signing

function Step($m) { Write-Host "`n=== $m ===" -ForegroundColor Cyan }
function Run($exe, [string[]]$a) {
    & $exe @a
    if ($LASTEXITCODE -ne 0) { throw "$exe failed with exit code $LASTEXITCODE" }
}

if (-not $env:LIBCLANG_PATH) { $env:LIBCLANG_PATH = 'C:\Program Files\LLVM\bin' }
if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $src 'target' }
foreach ($t in "$kit\x64\stampinf.exe", "$kit\x86\Inf2Cat.exe", "$kit\x64\signtool.exe", "$env:LIBCLANG_PATH\libclang.dll") {
    if (-not (Test-Path $t)) { throw "missing $t - install the WDK 10.0.26100 / LLVM first" }
}
$fwDir = Join-Path $src 'firmware'
New-Item -ItemType Directory $fwDir -Force | Out-Null
if (-not (Test-Path (Join-Path $fwDir $hex))) {
    $cands = @("$env:USERPROFILE\Downloads\BCM94352Z\BT_12.0.1.1012\$hex", "$env:SystemRoot\System32\drivers\$hex")
    $c = $cands | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $c) { throw "put $hex into $fwDir" }
    Copy-Item $c $fwDir
}

Step 'Host tests of the portable core (bcm-patchram)'
Push-Location $src
$fw = Join-Path $src "firmware\$hex"
if (Test-Path $fw) { $env:BCM_HEX = $fw }
Run cargo @('test', '--quiet')
Pop-Location

Step 'Build kernel driver (release)'
$drvTarget = Join-Path $env:CARGO_TARGET_DIR 'driver'   # separate dir: different RUSTFLAGS
Push-Location (Join-Path $src 'driver')
Run cargo @('build', '-p', 'bcbtums_rs', '--release', '--target-dir', $drvTarget)
Pop-Location
$bin = Join-Path $drvTarget 'release\bcbtums_rs.dll'
if (-not (Test-Path $bin)) { $bin = Join-Path $drvTarget 'release\bcbtums_rs.sys' }
if (-not (Test-Path $bin)) { throw "driver binary not found in $drvTarget\release" }

Step 'Assemble package'
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
New-Item -ItemType Directory $out | Out-Null
Copy-Item $bin (Join-Path $out 'bcbtums_rs.sys')
$pdb = [IO.Path]::ChangeExtension($bin, 'pdb')
if (Test-Path $pdb) { Copy-Item $pdb (Join-Path $out 'bcbtums_rs.pdb') }
Copy-Item $fw $out
$ver = (Select-String -Path (Join-Path $src 'driver\Cargo.toml') -Pattern '^version\s*=\s*"(.+)"').Matches[0].Groups[1].Value
Copy-Item (Join-Path $src 'driver\bcbtums_rs.inx') (Join-Path $out 'bcbtums_rs.inf')
Run "$kit\x64\stampinf.exe" @('-f', (Join-Path $out 'bcbtums_rs.inf'), '-d', ((Get-Date).ToUniversalTime().ToString('MM/dd/yyyy', [Globalization.CultureInfo]::InvariantCulture)), '-a', 'amd64', '-v', "$ver.0")

Step 'InfVerif (informational)'
$iv = Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10' -Recurse -Filter infverif.exe -ErrorAction SilentlyContinue | Where-Object FullName -like '*x64*' | Select-Object -First 1
if ($iv) { & $iv.FullName /v /w (Join-Path $out 'bcbtums_rs.inf') } else { Write-Warning 'infverif.exe not found, skipping' }

Step 'Catalog'
Run "$kit\x86\Inf2Cat.exe" @("/driver:$out", '/os:10_X64,10_VB_X64')

Step 'Test-sign'
New-Item -ItemType Directory $certs -Force | Out-Null
$pfx = Join-Path $certs 'bcbtums_rs_test.pfx'
$cer = Join-Path $certs 'bcbtums_rs_test.cer'
$pw  = ConvertTo-SecureString $pfxPw -AsPlainText -Force
if (-not (Test-Path $pfx)) {
    $c = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=bcbtums-rs Test Signing' `
         -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddYears(5) -HashAlgorithm SHA256
    Export-PfxCertificate -Cert $c -FilePath $pfx -Password $pw | Out-Null
    Export-Certificate -Cert $c -FilePath $cer | Out-Null
}
foreach ($f in 'bcbtums_rs.sys', 'bcbtums_rs.cat') {
    Run "$kit\x64\signtool.exe" @('sign', '/fd', 'SHA256', '/f', $pfx, '/p', $pfxPw, (Join-Path $out $f))
}
Copy-Item $cer $out

Step 'Done'
Get-ChildItem $out | Format-Table Name, Length
