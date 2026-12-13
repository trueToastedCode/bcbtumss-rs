# bcbtums.sys 12.0.1.1012 – reverse-engineering notes

Target: `bcbtums.sys` (x64, 178 976 bytes,
SHA-256 `dd1c91b882de70975030e330960db4bbf048f24caf5c970a1de82cdadea35d67`),
from Broadcom's `BT_12.0.1.1012` package (`DriverVer=11/21/2016`).
Tooling: REA (Ghidra 12.2 backend). Addresses are Ghidra VAs (image base 0x140000000).

## Role in the device stack

```
BTHUSB (Microsoft, function driver, from bth.inf)
  bcbtums (Broadcom, LowerFilters)   <-- replaced by bcbtums_rs
USB hub PDO  (USB\VID_0A5C&PID_6417)
```

The INF section `[RAMUSB6417]` installs `bth.inf`'s `BthUsb.NT`, sets
`LowerFilters=bcbtums` and writes two hardware-key values:

| Value              | Data                                     |
|--------------------|------------------------------------------|
| `RAMPatchFileName` | `BCM20702A1_001.002.014.1502.1780.hex`   |
| `VsMsftOpCode`     | `0xfd78` (consumed by BTHUSB, not bcbtums) |

Imports: `ntoskrnl`, `USBD.SYS` (`USBD_ParseConfigurationDescriptorEx`,
`USBD_ParseDescriptors`), `HIDPARSE.SYS`, `WDFLDR.SYS` (bound but the
download path is plain WDM: `IoAttachDeviceToDeviceStack`, IRPs, URBs).

## Functions

| Address        | Meaning |
|----------------|---------|
| `0x140001000`  | AddDevice. Creates filter DO (ext size 0x8828), attaches, reads service-key values `BroadcomOnly`, `EnableRadio`, `AccessControl`, `InquiryBDAddr`; device-key values `RAMPatchFileName`, `UseCM3Workaround`, `AuthStartup`, `UheFstBoot`, `LEScanParametersFix`; creates control device `\Device\BCMBTUDN` / `\DosDevices\BCMBTUDN`. |
| `0x14000df44`  | Loads `\SystemRoot\system32\drivers\<RAMPatchFileName>` (`ZwCreateFile`/`ZwReadFile`, pool tag `BcmB`). Derives the expected build from the file name: digits between the last two dots (`...1502.1780.hex` → 1780). |
| `0x14000c8d8`  | Intel-HEX parser. Per record: count @1, address @3, type @7, data @9, checksum verified. Type 00 → queued `Write_RAM`; type 04 → upper 16 address bits; type 01 → end; anything else → error. |
| `0x14000d1dc`  | Download state machine, driven by each received HCI event (see below). |
| `0x140011204`  | Send HCI command over EP0: `URB_FUNCTION_CLASS_DEVICE` (0x1A), 5 s timer. |
| `0x1400114cc`  | Send HCI command over **bulk OUT**: `URB_FUNCTION_BULK_OR_INTERRUPT_TRANSFER` (0x09), 30 s timer. Used only for the patch `Write_RAM` records. |
| `0x140011d08`  | (Re)arm the interrupt-IN read (0x110 bytes, `USBD_TRANSFER_DIRECTION_IN|SHORT_OK`). |

### Write_RAM command built per data record (`0x14000c8d8`)

```
4C FC  <n+4>  <addr0> <addr1> <ext0> <ext1>  <n data bytes>
opcode len    \_____ LE32: (ext << 16) | record address ____/
```

## Download state machine (`0x14000d1dc`, state at ext+0x75FC)

| State | Waits for | Then |
|------:|-----------|------|
| 0 | CC `FC79` (Read_Verbose_Config) | `build == expected` → 7 (done). Else if `UseCM3Workaround` → send CM3-1, state 10; else send `2E FC 00`, state 1 |
| 10 | CC `FC4C` | send CM3-2 (`FC4F`), state 8 |
| 8 | CC `FC4F` | send CM3-3, state 9 |
| 9 | CC `FC4C` | send `2E FC 00`, state 1 |
| 1 | CC `FC2E` | arm 100 ms timer (`KeSetTimer -0xF4240`), state 2 |
| 2 | timer | send first queued Write_RAM (bulk), state 3 |
| 3 | CC `FC4C` | next Write_RAM (bulk); after last: send `4E FC 04 FF FF FF FF`, state 4 |
| 4 | CC `FC4E` | state 5 |
| 5 | vendor event `FF 02 1E 00` | send `79 FC 00`, state 6 |
| 6 | CC `FC79` | store build (logs if ≠ expected), state 7 |

Fixed command buffers (stack initialisers):

```
FC79         79 FC 00
FC2E         2E FC 00
Launch_RAM   4E FC 04 FF FF FF FF
CM3-1        4C FC 08 70 04 20 00 00 00 00 00                 Write_RAM 0x00200470 = 0
CM3-2        4F FC 0E 01 00 D4 7E 02 00 8E F0 84 BA 00 00 00 00
CM3-3        4C FC 18 E0 63 0B 00 04 20 C5 F8 84 03 0F B4 4A F7 44 F8 0F BC 71 F7 74 BD 00 00
                                                               Write_RAM 0x000B63E0, 20 bytes Thumb code
```

Read_Verbose_Config CC layout used: build = LE16 at event byte 10.

## Not re-implemented (yet)

* `\Device\BCMBTUDN` control device + its IOCTLs (only used by Broadcom's own
  WIDCOMM/"Broadcom Bluetooth" user-mode stack).
* Service-key options `BroadcomOnly`, `EnableRadio`, `AccessControl`,
  `InquiryBDAddr`; device-key `AuthStartup`, `UheFstBoot`, `LEScanParametersFix`.
* WPP tracing, event-log messages, power-setting callbacks.

## Differences in bcbtums_rs

* Runs the download synchronously while holding `IRP_MN_START_DEVICE`
  (after the lower stack started), selecting the configuration itself, so
  BTHUSB only ever sees the patched controller. bcbtums instead piggybacks on
  BTHUSB's own I/O.
* If `FF 02 1E 00` never arrives it still re-reads the version instead of
  stalling.
* Writes `PatchRamResult` / `PatchRamBuild` to the device key for diagnostics.
