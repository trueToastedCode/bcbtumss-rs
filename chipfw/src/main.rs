//! Open patchram firmware for the BCM20702A1 (LMP subversion 0x220E).
//!
//! The image is plain code/data placed in patch RAM plus a list of *hooks*
//! (`.bcbtums.hooks`): each hook replaces one 4-byte-aligned ROM word with a
//! Thumb `BL <target>`. `bcmfw build --elf` turns this ELF into a patchram
//! `.hex` together with the hardware/RF tables from the user's Broadcom file.
//!
//! Everything here is written from our own analysis of the ROM's behaviour
//! and public specifications (see docs/FIRMWARE.md); no Broadcom patch code.

#![no_std]
#![no_main]

mod hci;
mod msft;
mod rom;

use core::arch::naked_asm;

use hci::{Cmd, Handler, Resp};

/// Firmware build number reported by FC79 / HCI revision (12 bits!).
/// chipfw/build.ps1 reads it from here and passes it to bcmfw.
pub const BUILD: u16 = 3006;

/// One hook: replace the ROM word at `rom_addr` with `BL target`.
#[repr(C)]
pub struct Hook {
    pub rom_addr: u32,
    pub target: unsafe extern "C" fn(),
}

#[used]
#[unsafe(link_section = ".bcbtums.hooks")]
static HOOKS: [Hook; 1] = [
    // HCI command dispatcher (ROM 0x2A948..): `bl 0x2A914` = handler lookup.
    Hook { rom_addr: 0x0002_A9D0, target: hci_lookup_hook },
];

// ---------------------------------------------------------------------------
// HCI command lookup
//
// ROM 0x2A914 `lookup(opcode) -> handler`: per-OGF tables in ROM (vendor group
// OGF 0x3F has 225 entries); unknown/out-of-range opcodes get the default
// handler 0x2B831 (status 0x01 Unknown HCI Command).
// ---------------------------------------------------------------------------

const ROM_HCI_LOOKUP: u32 = 0x0002_A914 | 1;

/// Vendor command "bcbtums-rs Read Firmware Info" (OCF 0xF0 is past the ROM table).
pub const OP_FW_INFO: u16 = 0xFCF0;

/// Our command table: opcode -> handler, or None to use the ROM's.
#[unsafe(no_mangle)]
pub extern "C" fn lookup(opcode: u32) -> Option<Handler> {
    match opcode as u16 {
        OP_FW_INFO => Some(cmd_fw_info),
        msft::OPCODE => Some(msft::handle),
        _ => None,
    }
}

/// Replaces `bl 0x2A914` at 0x2A9D0: r0 = opcode, lr = return into the
/// dispatcher. Asks `lookup`; falls back to the ROM lookup (tail call with
/// the original lr) when it returns 0.
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.hci_lookup_hook")]
pub unsafe extern "C" fn hci_lookup_hook() {
    naked_asm!(
        "push {{r0, lr}}",
        "bl {lookup}",
        "cmp r0, #0",
        "beq 1f",
        "pop {{r1, r2}}",
        "bx r2",
        "1:",
        "pop {{r0, r1}}",
        "mov lr, r1",
        "ldr r1, ={rom}",
        "bx r1",
        ".ltorg",
        lookup = sym lookup,
        rom = const ROM_HCI_LOOKUP,
    );
}

/// 0xFCF0 -> "bcbtums-rs\0" + build (LE16) + number of hooks + MSFT features (LE64)
/// + RSSI monitor samples taken (LE32, 100 ms timer ticks).
unsafe extern "C" fn cmd_fw_info(resp: *mut u8, cmd: *const u8) {
    let (mut resp, _cmd) = unsafe { (Resp::new(resp), Cmd::new(cmd)) };
    let mut info = [0u8; 26];
    info[..10].copy_from_slice(b"bcbtums-rs");
    info[11..13].copy_from_slice(&BUILD.to_le_bytes());
    info[13] = HOOKS.len() as u8;
    info[14..22].copy_from_slice(&msft::FEATURES.to_le_bytes());
    info[22..26].copy_from_slice(&msft::samples().to_le_bytes());
    resp.complete(0, &info);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
