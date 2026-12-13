# Open BCM20702A1 firmware – status and notes

## Controller facts (measured on USB\VID_0A5C&PID_6417, BCM94352Z)

| | ROM only | Broadcom patch 1780 | ours (build 3001) |
|---|---|---|---|
| HCI / LMP version | 6 (BT 4.0) | 7 | 6 |
| HCI revision | 0x1000 | 0x16F4 | 0x1BB9 |
| FC79 build | 0 | 1780 | 3001 |
| LMP subversion | 0x220E | 0x220E | 0x220E |

* HCI revision = `0x1000 | build`; the build (config tag `0x69`) is 12 bits → keep builds < 4096.
* ROM `0x00000–0x5FFFF` (code ends ~0x5FE73, header "Copyright (c) Broadcom Corp. 2004 BCM2045 …").
  Reading `0x60000` faults → watchdog reset → pristine ROM (`bcmtool rom-reset`, driver `PatchRamRomReset=1`).
* CPU: ARM7/9 class (ARM-mode vector table at 0, Thumb-1 code, ~14.6k `BL` pairs, no Thumb-2).
  Patch code must be Thumb (ARMv4T/v5T) → Rust target `thumbv4t-none-eabi` / `armv5te` (nightly, build-std).
* Patchram also overlays `Read_RAM`; slots survive Download_Minidriver/Launch_RAM and warm reboots
  (Windows "Shut down" with Fast Startup keeps the chip powered).

## Image format (see crates/bcm-fwimage)

Config TLVs at `0x90000`: `[tag:u8][len:u16][data]`, end tag `0xFE`. Tag `0x08` = ROM patch
`[slot][rom_addr:u32][insn:4][code_len:u16][code_addr:u32][code]` (insn is normally `BL code_addr`).
Tag `0x0B` = init hook (pointer into code). `0x41` device name, `0x69` build. Everything else is
hardware/RF configuration and is taken from the user's Broadcom file at build time (`bcmfw build --hw`).

## Behavioural diff (bcmtool probe, 31 read-only HCI queries)

Run from clean ROM each time (cmtool rom-reset, upload, probe). Differences only:

| Query | ROM only | Broadcom 1780 | ours 3001 |
|---|---|---|---|
| Read_Local_Version: HCI/LMP version | 6 | **7 (BT 4.1)** | 6 |
| Read_Local_Version: HCI revision | 0x1000 | 0x16F4 | 0x1BB9 |
| Supported_Commands octet 22 | 0x00 | **0x04** | 0x00 |
| Read_Local_Name | BCM20702A | Broadcom Bluetooth Device | bcbtums-rs open firmware |
| LE_Read_Adv_Channel_TX_Power | 4 dBm | 9 dBm | 9 dBm |
| FC79 build | 0 | 1780 | 3001 |

Everything else is identical: LMP features/extended features, buffer sizes, BD_ADDR, voice setting,
LE features (encryption only), LE buffer 27x15, white list 32, LE supported states FF FF FF 1F.

* Octet 22 mask 0x04 = Set_Event_Mask_Page_2. **Broadcom 1780 advertises it but answers 0x0C63
  with status 0x01 (Unknown Command)** - same as ROM. A false claim, not a feature to copy.
* So the visible delta of Broadcom's patch is the 4.1 version claim; the 118 patches are otherwise
  internal fixes (not observable with read-only queries) -> need targeted RE + functional tests.
* The RF/config tables (taken from the user's file) are what change TX power etc. vs. plain ROM.
* Windows' BTHUSB event 34 (missing LE peripheral state) appears with both firmwares - not a regression.

## Milestones

- [x] **Baseline (2026-12-13):** ROM + our config only (no patches/hooks/code) – pairing with
  Bose QC Ultra and A2DP music work under Windows with bcbtums_rs.
- [ ] Rust `no_std` Thumb patch toolchain + first own patches
- [ ] Re-implement Broadcom's 14 direct instruction patches (no code)
- [ ] Feature parity items: HCI version 7 / BT 4.1 features, LE Secure Connections, … (see re/patch_catalog.md)

## Dev loop

* Driver mode (Bluetooth on): set `PatchRamFileOverride=<file>` + `PatchRamRomReset=1` under the
  device's `Device Parameters`, copy the `.hex` to `System32\drivers`, restart the device
  (`pnputil /restart-device`) → clean ROM + that firmware within ~5 s.
* WinUSB mode (Bluetooth off): `scripts\dev-winusb.ps1`, then `bcmtool` (`version`, `read`, `dump`,
  `upload`, `hci`, `rom-reset`). Back with `scripts\dev-driver.ps1`.
