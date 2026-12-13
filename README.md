# bcbtums-rs

Open-source Rust re-implementation of Broadcom's `bcbtums.sys` – the Windows
lower filter that uploads the patchram firmware (`BCM20702A1_*.hex`) into
BCM20702 Bluetooth controllers (here: BCM94352Z, `USB\VID_0A5C&PID_6417`)
before Microsoft's `BTHUSB` driver takes over.

> **Status:** the portable core is unit-tested against the real
> `BCM20702A1_001.002.014.1502.1780.hex`. The kernel driver has **not yet been
> compiled or run on hardware** – see "Next steps".

## Layout

```
crates/bcm-patchram   no_std core: Intel-HEX -> HCI Write_RAM, download state machine
tools/patchram-cli    host tool: info / dump / .hcd export / simulate
driver/               WDM lower filter (windows-drivers-rs) + bcbtums_rs.inx
scripts/              build / install / verify / rollback / testsigning
docs/REVERSE_ENGINEERING.md   what bcbtums.sys does, with addresses
firmware/             (git-ignored) Broadcom .hex, copied by scripts\build.ps1
```

## How it works

On `IRP_MN_START_DEVICE` the filter lets the USB stack start the device, then:

1. reads `RAMPatchFileName` from the device key and loads that file from the
   driver's own DriverStore folder (fallback `%SystemRoot%\System32\drivers`);
2. selects the USB configuration, finds the interrupt-IN and bulk-OUT pipes;
3. `FC79` → compare the controller's build with the one in the file name
   (`…1502.1780.hex` → 1780) and stop if equal;
4. optional CM3 workaround, `FC2E` Download_Minidriver, wait 100 ms;
5. one `FC4C` Write_RAM per HEX record over **bulk OUT** (367 for build 1780);
6. `FC4E` Launch_RAM(0xFFFFFFFF), wait for `FF 02 1E 00`, `FC79` again;
7. writes `PatchRamResult` / `PatchRamBuild` to the device key, completes the
   start IRP → BTHUSB starts on the patched controller.

The protocol is identical to bcbtums (see the RE notes); the state machine is
shared between driver and tests.

## Host-side checks (any OS with Rust)

```powershell
cargo test --workspace
$env:BCM_HEX="firmware\BCM20702A1_001.002.014.1502.1780.hex"; cargo test --workspace
cargo run -p patchram-cli -- info     firmware\BCM20702A1_001.002.014.1502.1780.hex
cargo run -p patchram-cli -- simulate firmware\BCM20702A1_001.002.014.1502.1780.hex
cargo run -p patchram-cli -- hcd      firmware\BCM20702A1_001.002.014.1502.1780.hex out\BCM20702A1-0a5c-6417.hcd
```

## Building the driver (native)

Requirements (all installed on the dev machine):

* Visual Studio 2022 Build Tools – MSVC x64 + Spectre libs + Windows SDK 10.0.26100
* WDK 10.0.26100 (`winget install Microsoft.WindowsWDK.10.0.26100`)
* LLVM 17.0.6 for bindgen (`winget install LLVM.LLVM --version 17.0.6`)
* Rust stable, `x86_64-pc-windows-msvc`

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build.ps1
```

Runs the core tests, builds `driver\` (release), stamps the INF, creates the
catalog and test-signs `.sys` + `.cat`. Output: `out\package\`
(`bcbtums_rs.sys/.inf/.cat`, test certificate `.cer`, firmware). The
self-signed test certificate is created once in `certs\` (git-ignored).

## Installing for testing

Needs test-signing mode, which only works with **Secure Boot disabled**:

```powershell
# elevated
scripts\testsigning.ps1 on     # then reboot
scripts\install.ps1            # forces bcbtums_rs onto USB\VID_0A5C&PID_6417
scripts\verify.ps1             # shows INF in use, LowerFilters, PatchRamResult/Build
scripts\rollback.ps1           # back to Broadcom's oem*.inf, removes bcbtums_rs
scripts\testsigning.ps1 off    # then reboot
```

Debug output goes to `DbgPrint` (view with DebugView / WinDbg, prefix
`bcbtums_rs:`).

## Next steps

- [x] First native build (wdk-sys 0.5.2, WDK 10.0.26100, LLVM 17.0.6).
- [x] INF uses DIRID 13; firmware is loaded from the driver's DriverStore folder
      (fallback: System32\drivers like bcbtums).
- [ ] Hardware test; confirm `PatchRamBuild = 1780`.
- [ ] Remove-lock / surprise-removal handling.
- [ ] Optional: BCMBTUDN control device, remaining registry options.

## Licensing

Code: MIT OR Apache-2.0. The `.hex` firmware is Broadcom's and is **not**
included; the build copies it from your own driver package.
