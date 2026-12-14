# bcbtums-rs

Open-source replacement, written in Rust, for **both halves** of Broadcom's
Windows Bluetooth stack for the BCM20702A1 controller (tested on a BCM94352Z
combo card, `USB\VID_0A5C&PID_6417`):

1. **Driver**: a WDM lower filter below Microsoft's `BTHUSB` that replaces
   `bcbtums.sys`. On device start it uploads a patchram firmware into the
   chip, then hands the chip to Windows.
2. **Chip firmware**: our own patch firmware for the chip, in place of
   Broadcom's `BCM20702A1_*.hex`. It is written from scratch in `no_std` Rust
   for the chip's ARM (Thumb) CPU and patches the chip's mask ROM.

Status: in daily use with Windows' own Bluetooth stack (A2DP music, HFP, LE).
Firmware build **3019**, driver **0.1.9**.

## Layout

```
driver/               WDM lower filter (windows-drivers-rs) + bcbtums_rs.inx
chipfw/               the chip firmware (thumbv4t-none-eabi, no_std)
  src/main.rs           patch table, HCI hook, vendor commands FCF0-FCF2
  src/fixes.rs          ROM bug fixes ported from Broadcom's patches
  src/msft.rs, advmon.rs  Microsoft HCI extension (RSSI, advertisement monitors)
crates/bcm-patchram   no_std core shared by driver and tests: Intel-HEX ->
                      Write_RAM commands, download state machine
crates/bcm-fwimage    `bcmfw`: links the chipfw ELF into a patchram .hex
tools/bcmtool         dev tool: talk HCI to the chip (WinUSB or via the driver)
tools/patchram-cli    inspect / simulate .hex files
tools/ghidra          headless Ghidra scripts used for reverse engineering
scripts/              build, install, firmware deploy, rollback, test signing
docs/FIRMWARE.md      firmware design, ROM services, ported fixes, measurements
docs/REVERSE_ENGINEERING.md   what bcbtums.sys does
```

Not in git: `firmware/` (Broadcom's .hex), `fw-out/` (built firmware),
`dumps/` (ROM dumps), `re/` (decompiled Broadcom patches), `certs/`.

## The chip firmware

The BCM20702A1 runs from mask ROM. A patchram image adds code in RAM plus a set of
"patch slots", each of which replaces one 4-byte word of ROM, usually
with a branch into the RAM code. Our firmware uses this to:

* hook the HCI command dispatcher (vendor commands, Microsoft extension `0xFD78`);
* fix ROM bugs. Broadcom's image carries about 118 small fixes. We decompiled
  them, worked out what each changes at the instruction level, and
  re-implemented the ones that matter in our own code
  (see the table in `docs/FIRMWARE.md`);
* report a firmware name and build (`FC79`, `Read_Local_Name`).

The RF and hardware configuration (calibration tables, PCM/I²S settings) is
not ours: `bcmfw` copies it out of your Broadcom `.hex` at build time.

```powershell
powershell -ExecutionPolicy Bypass -File chipfw\build.ps1
# -> fw-out\BCM20702A1_bcbtums-rs.0000.<BUILD>.hex
scripts\fw-deploy.ps1 -Hex fw-out\BCM20702A1_bcbtums-rs.0000.3019.hex   # elevated
```

`fw-deploy` points the driver at the file (`PatchRamFileOverride`), resets
the chip to ROM and lets the driver upload the new image. No reboot or
driver reinstall is needed.

## The driver

On `IRP_MN_START_DEVICE` the filter lets the USB stack start the device, then:

1. loads the firmware named by `PatchRamFileOverride` / `RAMPatchFileName`;
2. `FC79` → compares the running build with the one in the file name and
   stops if they match;
3. `FC2E` Download_Minidriver, one `FC4C` Write_RAM per HEX record,
   `FC4E` Launch_RAM, waits for the chip to come back, then checks `FC79` again;
4. writes `PatchRamResult` / `PatchRamBuild` to the device key, then
   completes the start IRP, so BTHUSB starts on the patched chip.

**After sleep, hibernate or Fast Startup** the chip loses its RAM, but Windows
does not restart the device. The driver therefore holds the first D0 power
IRP after a system sleep. It checks the build and, if the chip is back on
ROM, uploads the firmware again before BTHUSB continues. The result is in
`PatchRamResume*`.

For development the driver also exposes `\\.\bcbtums_rs` (admin only). Through
it, `bcmtool live …` can send HCI commands, log HCI traffic and read the
firmware's fix counters while Windows keeps using the adapter.

## Building

Needs VS 2022 Build Tools (MSVC, Windows SDK 10.0.26100), WDK 10.0.26100,
LLVM 17.0.6 (bindgen), Rust stable, and Rust nightly with `build-std` for
chipfw.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build.ps1   # tests + driver -> out\package (test-signed)
```

## Installing (test signing, Secure Boot off)

```powershell
# elevated
scripts\testsigning.ps1 on     # reboot
scripts\install.ps1            # bcbtums_rs onto USB\VID_0A5C&PID_6417
scripts\verify.ps1             # INF in use, PatchRamResult/Build
scripts\rollback.ps1           # back to Broadcom's driver
scripts\testsigning.ps1 off    # reboot (only after rollback)
```

`scripts\dev-winusb.ps1` / `dev-driver.ps1` switch the chip between WinUSB
(raw access for `bcmtool`) and our driver.

## Licensing

Code: MIT OR Apache-2.0. No Broadcom material is in this repository: their
`.hex`, ROM dumps and decompiled patches stay local. The firmware build reads
the RF configuration from your own copy of Broadcom's driver package.
