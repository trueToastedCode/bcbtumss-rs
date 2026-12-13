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

## ROM services used by chipfw (from our disassembly of the pristine ROM)

| Address | What | Notes |
|---|---|---|
| `0x2A948` | HCI command dispatcher loop | `bl 0x2A914` at `0x2A9D0` is hooked (our opcode lookup first) |
| `0x2A914` | `lookup(opcode) -> handler` | per-OGF tables `0x5D2D0`, counts `0x5D2F0`, default `0x2B831` (0x01 Unknown) |
| handler ABI | `handler(resp, cmd)` | cmd `[op lo, op hi, len, params]`; resp `+0` status, `+3` ret len, `+0x0E` ret params (≤ ~30 B) |
| `0xEBD6` | `conn_by_handle(handle, kinds)` | bit0 ACL table `0x83888` (11 × 0x110), bit1 SCO `0x81C94` (3 × 0x140); word 0 = link id |
| `0xE00A` | `link_rssi(link_id, *i8) -> bool` | absolute dBm; HCI_Read_RSSI (`0x2D24E`) makes it golden-range relative |
| `0x2ABC6` / `0x2AADC` | `evt_alloc(code, n)` / `evt_send(buf)` | `[0]` code `[1]` n-2; 0x0E/0x0F/0x13/0xEF/0xFF bypass the event mask |
| `0x4D424` / `0x4D43A` / `0x4D462` | `timer_init(t, cb, arg, reload)` / `timer_start(t, ticks)` / `timer_stop(t)` | delta list at `0x8CD2C`, ThreadX "System Timer Thread"; **1 tick = 12.5 ms** (measured: 10 × 100 ms samples per second) |
| `0x4D778` / `0x4D78C` | IRQ disable / restore | Thumb→ARM veneers, nest |

## Microsoft HCI extension (opcode 0xFD78, event prefix "bR" = 62 52)

| Subcommand | Status |
|---|---|
| 0x00 Read_Supported_Features | ✓ (features 0x01 from build 3006) |
| 0x01 Monitor_Rssi / 0x02 Cancel_Monitor_Rssi | ✓ BR/EDR, 4 monitors, 100 ms sampling, high/low/periodic `RSSI_Event` |
| 0x06 Read_Absolute_RSSI | ✓ (127 + 0x02 for unknown handle) |
| LE RSSI / advertisement monitoring (0x02/0x04/0x08) | todo |

Broadcom 1780 reports features 0x0F with a 1-byte prefix 0x6B.

Verified on hardware with QC Ultra connected (handle 0x00C): absolute RSSI −55 dBm, periodic events
every 1.0 s for period 10, one high event at hi=−60, one low event after 2 s at lo=−40, errors 0x02 / 0x12.

## Milestones

- [x] **Baseline (2026-12-13):** ROM + our config only (no patches/hooks/code) – pairing with
  Bose QC Ultra and A2DP music work under Windows with bcbtums_rs.
- [x] Rust `no_std` Thumb patch toolchain + first own patches (FCF0 firmware info, build 3002)
- [x] Microsoft HCI extension: Read_Supported_Features (3003), BR/EDR RSSI feature 0x01 (3004–3006)
- [ ] Microsoft HCI extension: LE RSSI + advertisement monitoring (0x02/0x04/0x08)
- [ ] Re-implement Broadcom's 14 direct instruction patches (no code)
- [ ] Feature parity items: HCI version 7 / BT 4.1 features, LE Secure Connections, … (see re/patch_catalog.md)

## Dev loop

* Driver mode (Bluetooth on): set `PatchRamFileOverride=<file>` + `PatchRamRomReset=1` under the
  device's `Device Parameters`, copy the `.hex` to `System32\drivers`, restart the device
  (`pnputil /restart-device`) → clean ROM + that firmware within ~5 s.
  `scripts\fw-deploy.ps1 -Hex <file> [-Probe "F0 FC 00; ..."]` does all of that and prints the results.
* Live, with Windows Bluetooth running (driver ≥ 0.1.6, elevated): `bcmtool live <hex>` sends one
  HCI command through the driver's tap (answer hidden from BTHUSB), `live conns`, `live rssi`,
  `live monitor <h> <hi> <lo> <low_s> <period> [secs]`, `live events`. If the adapter is idle
  (selective suspend, D2) prefix with `wake` (runs an inquiry to keep it in D0).
* WinUSB mode (Bluetooth off): `scripts\dev-winusb.ps1`, then `bcmtool` (`version`, `read`, `dump`,
  `upload`, `hci`, `rom-reset`). Back with `scripts\dev-driver.ps1`.
