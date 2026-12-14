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
| `0x4D370` | creates the "System Timer Thread" | stack only **300 bytes** at `0x8CD30` → our timer callback switches to its own stack (`chipfw/src/stack.rs`) |
| `0x45DC0` | `le_conn_by_handle(handle)` | 15 × 0xC0 at `0x89028`; `+0xBE` = link-layer index; LE handles 0x40..0x5F |
| `0x49258` | `ll_rssi(index) -> i8` | LE RSSI as returned by HCI_Read_RSSI (`0x46BC2`) |
| `0x46E80` | advertising-report batch → HCI LE Advertising Report | batch at `0x8C35D`: `[0]` count, `[3..7]` ptr to 41-byte records `[type, addr_type, addr6, len, data31, rssi]`; called from `0x47B48`, `0x47BCA`, `0x47DC8` (all hooked) |
| `0x46E3C` | send LE meta event (checks LE meta mask) | |

## Microsoft HCI extension (opcode 0xFD78, event prefix "bR" = 62 52)

| Subcommand | Status |
|---|---|
| 0x00 Read_Supported_Features | ✓ (features 0x01 from build 3006) |
| 0x01 Monitor_Rssi / 0x02 Cancel_Monitor_Rssi | ✓ BR/EDR, 4 monitors, 100 ms sampling, high/low/periodic `RSSI_Event` |
| 0x06 Read_Absolute_RSSI | ✓ (127 + 0x02 for unknown handle) |
| RSSI monitoring of LE connections (0x02) | ✓ code path (ROM LE RSSI); not yet tried with an LE connection |
| 0x03 LE_Monitor_Advertisement v1 / 0x04 Cancel / 0x05 Set_Advertisement_Filter_Enable (0x04/0x08) | ✓ 30 monitors, 30 tracked devices, conditions pattern / UUID / IRK (software AES-128, `ah` test vector) / BD_ADDR, RSSI high/low/interval, sampling 0x00 / 1..0xFE (averaged reports) / 0xFF; `LE_Monitor_Device_Event` |

What Windows does with it (captured with `bcmtool live events`, build 3009): at start
Read_Supported_Features, then **Set_Advertisement_Filter_Enable(1) with no monitors** (background: no
advertising reports wanted). An app's unfiltered `BluetoothLEAdvertisementWatcher` makes Windows send
Enable(0) for the duration of the scan and Enable(1) afterwards; `bcmtool le-watch` sees the nearby
advertisers normally. Logic unit-tested on the host: `chipfw/host-tests/advmon_host.rs`.

Broadcom 1780 reports features 0x0F with a 1-byte prefix 0x6B.

Verified on hardware with QC Ultra connected (handle 0x00C): absolute RSSI −55 dBm, periodic events
every 1.0 s for period 10, one high event at hi=−60, one low event after 2 s at lo=−40, errors 0x02 / 0x12.

## Real-use comparison with Broadcom 1780 (2026-12-14)

`scripts\hci-scenario.ps1` loads a firmware from clean ROM and records every HCI command/event
(driver tap, `bcmtool live record`) while the QC Ultra is connected, A2DP streams (silence,
`bcmtool audio-test render`) and the HFP microphone is opened (`audio-test capture`). Logs in
`fw-out\hci\` (not committed).

| | Broadcom 1780 | ours 3009 |
|---|---|---|
| HCI sequence (sniff/unsniff, link policy, eSCO setup, disconnect) | — | identical commands, parameters and events |
| eSCO (HFP, mSBC) | air mode 3, Tesco 12, window 4, 60/60 bytes | same |
| HFP capture, 6 s | 84.9 % frames, 55 discontinuities | 84.9 % frames, 55 discontinuities |
| HFP capture, 8 s (repeated) | 70–74 discontinuities | 74–81 discontinuities |
| A2DP render | no discontinuities | no discontinuities |

The discontinuities are a property of the mSBC path in Windows, not of the firmware. In this usage the
two firmwares are indistinguishable at the HCI level; Broadcom's remaining 118 ROM patches are not
visible here (this PC uses Ethernet, so WiFi/BT coexistence is not exercised).

Decision: **no HCI/LMP 4.1 version claim**. Broadcom's 4.1 claim comes with no 4.1 features (LE states,
LE features and supported commands are those of the 4.0 ROM, octet 22 even claims a command it
rejects), and nothing in Windows' behaviour above depends on it.

## ROM fixes (chipfw/src/fixes.rs)

Re-implemented from our own analysis; one-word fixes use a patch slot holding the replacement
instructions directly (`.bcbtums.words`, checked against the ROM dump by `bcmfw build --rom`).

| Slot | ROM | What | Verified |
|---|---|---|---|
| word | `0x463A4` in `le_conn_params_valid` (`0x4638C`) | LE peripheral latency limit 500 → 499 (Core 4.0 Vol 2 Part E 7.8.12: 0x0000–0x01F3). Broadcom's slot 81 makes the same change. | build 3010: LE_Create_Connection with latency 0x1F4 → status 0x12 (3009/ROM: accepted); 0x1F3 still accepted |
| word | `0x08098` in the baseband scheduler (`0x7F36`) | activity exactly 4 half-slots away is treated as "due now" instead of being armed (one half-slot more lead time). Broadcom's slot 13. | build 3011: regression scenario unchanged |
| word `0xE084` + hook `0xE088` | `radio_e8ae0` (`0xE086`) | after writing radio register `0xE8AE0`, re-apply the radio parameter set (`0x55308`) when the mode byte `0x80838` is 3 (meaning of mode 3 not identified). Broadcom's slots 3/4. | build 3012: words read back; scenario unchanged |
| hook `0x26AC0` | HCI_Reset queue flush (`0x26ABC`) | free the pool buffer still owned by a record at `0x85980` (state 2) before the reset clears it – a buffer leak per reset. Broadcom's slot 26. | build 3012: scenario unchanged (reset runs at every stack start) |
| hook `0xF53C` | SCO/eSCO link teardown (`0xF53A`) | always release the two buffers shared by voice links (`0x84444`/`0x8449C`); the ROM only did when its 3-bit link count read exactly 1. Broadcom's slot 21. | build 3013: 4 HFP sessions; pointers stay NULL in the mSBC path |
| hook `0x27C48` | LMP transmit-queue removal (`0x27C44`, used on LMP_accepted for sniff/unsniff requests) | don't unlink/free the queue head while it is being transmitted (+0x10 == 0, state 2); free with the pool free. Broadcom's slot 23. | build 3013: sniff/unsniff in the scenario |
| hook `0x31B98` | hardware register sequence (`0x31B94`) | bit 25 of `0xE801C` cleared during the sequence and restored after (function of the bit not identified). Broadcom's slot 70. | build 3013: scenario unchanged |
| hook `0x16A2C` | baseband activity state reset (`0x16A2A`) | also abort a still-running activity (`0x82FEC`, ROM `0xAC90`) and restore register `0xE8AEC` = 0x8B. Broadcom's slot 28. | build 3014: runs twice at start-up |
| hook `0x40C68` | radio calibration (`0x40C64`) | program radio register 0x43 from the calibration config (≤ 0x12, default 0x12) first; one extra measurement of the second setting after the initial settle, re-settling if it reads < 6. Search unchanged. Broadcom's slot 14. | build 3014: runs twice at start-up; RSSI/A2DP/HFP/LE scan normal |

| hook `0x666C` (condition) | end of baseband activity (`0x6656`, record `0x82C64`) | decide the call to `0x6194` on the record's word +0x14 (passed as argument) instead of a byte behind its +0x10 pointer, which is dereferenced without a NULL check. Broadcom's slot 6. | build 3017: scenario unchanged |
| hook `0x84C8` (condition) | link record type 3 / state 12 (`0x84BE`) | additionally require byte +0x25 == 0 before running `0x95F8` + `0x8F1A`; the rest of Broadcom's replacement is the ROM code with helpers inlined. Broadcom's slot 8. | build 3017: scenario unchanged |

| hook `0x5224` | link urgency level (`0x5220`) | re-implemented instruction by instruction; new rule at the end: when byte +0xAC is 1, levels 5 and 6 become 4 (what +0xAC marks is not identified). Broadcom's slot 18 (slot 16 is a second entry into the same code, not ported yet). | build 3018: runs ~8000× per scenario; 2-min A2DP stream 99.9 %, no gaps |

| hooks `0x2AE98`, `0x1130C`, `0x2BEFC` | remote name request (`0x2AE96` completion; request start / hand-over) | Remote Host Supported Features Notification (0x3D) keyed on a dedicated "name request" flag (bit 31 of conn+0xEC, set wherever the outstanding bit 22 is set, cleared with event 7) instead of bit 21, which a request handed over from paging (0x1130C) never sets. Broadcom's slots 29–31. | build 3019: Remote_Name_Request to the QC Ultra → event 7 "QC Ultra" from our code; counter 2 |
| hook `0x16AB8` | activity start (`0x16A9A`) | also store the link (+0x0C) in the activity state 0x82D2C, not only the object (+0x10). Broadcom's slot 37. | build 3019: scenario unchanged |

Condition fixes replace one load/compare pair with a `BL` to a naked stub that tests the new
condition and branches back to one of the ROM function's own continuation points, so nothing else
of the ROM function is duplicated.

Vendor command `0xFCF2` (`bcmtool live fixes`, build ≥ 3016) reports how often each code fix ran.
After start-up + A2DP + HFP + LE scan: radio_e8ae0 2342, hci_queues_reset 1, sco_cleanup 1,
activity_reset 2, radio_calibrate 2, lmp_txq_remove 0, hw_seq 0. Answers longer than 26 bytes
were not delivered (a 28-byte one timed out), so `hci::MAX_RET` is 26.

### Broadcom's 14 one-word patches, triaged

Checked by scanning Broadcom's patch code for calls/pointers to the ROM functions and data each
word patch touches. Only patches whose effect is complete on its own can be ported as a word.

| Broadcom slot | ROM | Low-level change | Standalone? |
|---|---|---|---|
| 81 | `0x463A4` | LE latency limit 500 → 499 | yes → ported (3010) |
| 13 | `0x08098` | scheduler lead-time threshold +1 half-slot | yes (nothing else references `0x7F36`) → ported (3011) |
| 3, 39, 91 | `0x0E084`, `0x0EA28`, `0x45F6C` | turn the first instruction of the next function into `push {lr}` | no: prologue for a code hook in the next slot (4, 40, 92) |
| 33 | `0x27B58` | `bl 0x26C00` → `bl` into Broadcom code | no: code patch |
| 10, 11 | `0x0B524`, `0x04FC4` | skip the "received DM1 → update link flow bit" block (`0x27AC2`) in two receive paths | no: Broadcom code calls `0x27AC2` itself (`0x952B8`) |
| 17 | `0x0DA80` | drop a call to `0x1C884` (hardware command + busy-wait) in link state 12 | no: Broadcom code issues it elsewhere (`0x941A2`) |
| 59 | `0x4B8D0` | LE: don't report a completed packet (`0x29550`) when a queued packet is dropped | no: Broadcom code reports it (`0x98740`) |
| 72 | `0x4731C` | LE: link-layer message 10 no longer sends LE Connection Complete (status 0x08) | no: Broadcom code sends it (`0x98AA2`, `0x98FE2`) |
| 77 | `0x4A30C` | LE: skip posting link-layer message 2 and `0x48644` after connection setup | no: Broadcom code posts it (`0x98358`…) |
| 80 | `0x4A9C4` | drop a store of 1 to flag `0x8CCFD` | no: Broadcom code handles the flag (`0x983E4`, `0x986DC`) |
| 96 | `0x2647C` | `*p |= v` → `*p = v` (`0x80AE4`) | no: Broadcom code reimplements it (`0x9A0CC`) |

The non-standalone ones move work from the ROM into Broadcom's replacement code. Porting just
the word would delete that work (e.g. lose a Number_Of_Completed_Packets credit or an LE
Connection Complete), so they are left for when the corresponding code patch is understood.

## Milestones

- [x] **Baseline (2026-12-13):** ROM + our config only (no patches/hooks/code) – pairing with
  Bose QC Ultra and A2DP music work under Windows with bcbtums_rs.
- [x] Rust `no_std` Thumb patch toolchain + first own patches (FCF0 firmware info, build 3002)
- [x] Microsoft HCI extension: Read_Supported_Features (3003), BR/EDR RSSI feature 0x01 (3004–3006)
- [x] Microsoft HCI extension: LE RSSI + advertisement monitoring (0x02/0x04/0x08) – features 0x0F like Broadcom (3007–3009)
- [ ] Re-implement Broadcom's 14 direct instruction patches (no code)
- [ ] Feature parity items: HCI version 7 / BT 4.1 features, LE Secure Connections, … (see re/patch_catalog.md)

## Dev loop

* Driver mode (Bluetooth on): set `PatchRamFileOverride=<file>` + `PatchRamRomReset=1` under the
  device's `Device Parameters`, copy the `.hex` to `System32\drivers`, restart the device
  (`pnputil /restart-device`) → clean ROM + that firmware within ~5 s.
  `scripts\fw-deploy.ps1 -Hex <file> [-Probe "F0 FC 00; ..."]` does all of that and prints the results.
* Live, with Windows Bluetooth running (driver ≥ 0.1.6, elevated): `bcmtool live <hex>` sends one
  HCI command through the driver's tap (answer hidden from BTHUSB), `live conns`, `live rssi`,
  `live monitor <h> <hi> <lo> <low_s> <period> [secs]`, `live events` (all MSFT commands from
  Windows, their answers and our vendor events), `live F1 FC 00` (advertisement monitor stats),
  `le-watch [secs]` (Windows LE advertisement watcher). If the adapter is idle
  (selective suspend, D2) prefix with `wake` (runs an inquiry to keep it in D0).
* WinUSB mode (Bluetooth off): `scripts\dev-winusb.ps1`, then `bcmtool` (`version`, `read`, `dump`,
  `upload`, `hci`, `rom-reset`). Back with `scripts\dev-driver.ps1`.
