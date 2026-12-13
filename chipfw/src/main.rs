//! Open patchram firmware for the BCM20702A1 (LMP subversion 0x220E).
//!
//! The image is plain code/data placed in patch RAM plus a list of *hooks*
//! (`.bcbtums.hooks`): each hook replaces one 4-byte-aligned ROM word with a
//! Thumb `BL <target>`. `bcmfw build --elf` turns this ELF into a patchram
//! `.hex` together with the hardware/RF tables from the user's Broadcom file.
//!
//! Everything here is written from our own analysis of the ROM's behaviour
//! (see docs/FIRMWARE.md); no Broadcom patch code is used.

#![no_std]
#![no_main]

use core::arch::naked_asm;

/// Firmware build number reported by FC79 / HCI revision (12 bits!).
/// Keep in sync with the `--build` passed to bcmfw (chipfw/build.ps1 does).
pub const BUILD: u16 = 3002;

/// One hook: replace the ROM word at `rom_addr` with `BL target`.
#[repr(C)]
pub struct Hook {
    pub rom_addr: u32,
    pub target: unsafe extern "C" fn(),
}

#[used]
#[unsafe(link_section = ".bcbtums.hooks")]
static HOOKS: [Hook; 1] = [
    // HCI command dispatcher (ROM 0x2A9C0..): `bl 0x2A914` = handler lookup.
    Hook { rom_addr: 0x0002_A9D0, target: hci_lookup_hook },
];

// ---------------------------------------------------------------------------
// HCI command lookup hook
//
// ROM 0x2A914 `lookup(opcode) -> handler`: per-OGF tables in ROM, vendor group
// (OGF 0x3F) has 225 entries; unknown/out-of-range opcodes return the default
// handler 0x2B831 (status 0x01 Unknown HCI Command).
// Handlers are called as `handler(r0 = response, r1 = command)`:
//   command : [opcode lo, opcode hi, param_len, params...]
//   response: +0 status, +3 return-parameter length, +0x0E return parameters
// ---------------------------------------------------------------------------

const ROM_HCI_LOOKUP: u32 = 0x0002_A914 | 1;

/// Vendor command 0xFCF0 "bcbtums-rs Read Firmware Info" (OCF 0xF0 is beyond
/// the ROM's vendor table, so it is free).
pub const OP_FW_INFO: u32 = 0xFCF0;

/// Replaces `bl 0x2A914` at 0x2A9D0. r0 = opcode, lr = return into the
/// dispatcher. Our opcodes -> our handlers, everything else -> ROM lookup
/// (tail call, lr untouched).
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.hci_lookup_hook")]
pub unsafe extern "C" fn hci_lookup_hook() {
    naked_asm!(
        "ldr r1, ={op_info}",
        "cmp r0, r1",
        "bne 1f",
        "ldr r0, ={h_info}",
        "bx lr",
        "1:",
        "ldr r1, ={rom}",
        "bx r1",
        ".ltorg",
        op_info = const OP_FW_INFO,
        h_info = sym cmd_fw_info,
        rom = const ROM_HCI_LOOKUP,
    );
}

/// 0xFCF0 -> "bcbtums-rs\0" + build (LE16) + number of hooks.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cmd_fw_info(resp: *mut u8, _cmd: *const u8) {
    let mut info = [0u8; 14];
    info[..10].copy_from_slice(b"bcbtums-rs");
    info[11..13].copy_from_slice(&BUILD.to_le_bytes());
    info[13] = HOOKS.len() as u8;
    unsafe {
        for (i, b) in info.iter().enumerate() {
            resp.add(0x0E + i).write_volatile(*b);
        }
        resp.add(3).write_volatile(info.len() as u8);
        resp.write_volatile(0);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
