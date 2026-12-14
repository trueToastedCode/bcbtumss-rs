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

mod advmon;
mod aes;
mod fixes;
mod hci;
mod msft;
mod rom;
mod stack;

use core::arch::naked_asm;

use hci::{Cmd, Handler, Resp};

/// Firmware build number reported by FC79 / HCI revision (12 bits!).
/// chipfw/build.ps1 reads it from here and passes it to bcmfw.
pub const BUILD: u16 = 3019;

/// One hook: replace the ROM word at `rom_addr` with `BL target`.
#[repr(C)]
pub struct Hook {
    pub rom_addr: u32,
    pub target: unsafe extern "C" fn(),
}

#[used]
#[unsafe(link_section = ".bcbtums.hooks")]
static HOOKS: [Hook; 18] = [
    // HCI command dispatcher (ROM 0x2A948..): `bl 0x2A914` = handler lookup.
    Hook { rom_addr: 0x0002_A9D0, target: hci_lookup_hook },
    // LE advertising-report batch flushes (`bl 0x46E80` with r0 = batch):
    // run the MSFT advertisement monitors/filter first.
    Hook { rom_addr: 0x0004_7B48, target: adv_flush_hook },
    Hook { rom_addr: 0x0004_7DC8, target: adv_flush_hook },
    // The third flush (`adds r0,r5,#0; bl 0x46E80` at 0x47BC8) is not
    // word-aligned; hook the preceding `cmp r0,#0; beq 0x47BCE` instead.
    Hook { rom_addr: 0x0004_7BC4, target: adv_flush_cond_hook },
    // ROM bug fixes with code (see fixes.rs)
    Hook { rom_addr: 0x0000_E088, target: fixes::radio_e8ae0_hook },
    Hook { rom_addr: 0x0002_6AC0, target: fixes::hci_queues_reset_hook },
    Hook { rom_addr: 0x0000_F53C, target: fixes::sco_cleanup_hook },
    Hook { rom_addr: 0x0002_7C48, target: fixes::lmp_txq_remove_hook },
    Hook { rom_addr: 0x0003_1B98, target: fixes::hw_seq_hook },
    Hook { rom_addr: 0x0001_6A2C, target: fixes::activity_reset_hook },
    Hook { rom_addr: 0x0004_0C68, target: fixes::radio_calibrate_hook },
    Hook { rom_addr: 0x0000_666C, target: fixes::activity_end_cond_hook },
    Hook { rom_addr: 0x0000_84C8, target: fixes::link_state12_cond_hook },
    Hook { rom_addr: 0x0000_5224, target: fixes::link_urgency_hook },
    Hook { rom_addr: 0x0002_AE98, target: fixes::name_request_complete_hook },
    Hook { rom_addr: 0x0001_130C, target: fixes::name_request_handover_hook },
    Hook { rom_addr: 0x0002_BEFC, target: fixes::name_request_start_hook },
    Hook { rom_addr: 0x0001_6AB8, target: fixes::activity_link_hook },
];

/// Replaces `bl 0x46E80`: filter the batch, then let the ROM send it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adv_flush_hook_impl(batch: *mut u8) {
    msft::filter_adv_batch(batch);
    rom::adv_batch_flush(batch);
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adv_flush_hook() {
    naked_asm!("ldr r3, ={f}", "bx r3", ".ltorg", f = sym adv_flush_hook_impl);
}

/// Replaces `cmp r0,#0; beq 0x47BCE` at 0x47BC4 (r0 = result of the ROM's
/// flush check, r5 = batch). Does what 0x47BC4..0x47BCD did (flush when
/// r0 != 0, through our filter) and continues at 0x47BCE. r0-r3 are dead
/// there (0x47BCE reloads r0; the path from the beq comes from a call).
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adv_flush_cond_hook() {
    naked_asm!(
        "cmp r0, #0",
        "beq 1f",
        "adds r0, r5, #0",
        "bl {f}",
        "1:",
        "ldr r1, ={ret}",
        "bx r1",
        ".ltorg",
        f = sym adv_flush_hook_impl,
        ret = const 0x0004_7BCE | 1,
    );
}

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
/// Vendor command "bcbtums-rs Read Advertisement Monitor Stats".
pub const OP_ADV_STATS: u16 = 0xFCF1;
/// Vendor command "bcbtums-rs Read Fix Counters": u16 LE per code fix, in
/// the order of fixes::FIX_NAMES.
pub const OP_FIX_HITS: u16 = 0xFCF2;

/// Our command table: opcode -> handler, or None to use the ROM's.
#[unsafe(no_mangle)]
pub extern "C" fn lookup(opcode: u32) -> Option<Handler> {
    match opcode as u16 {
        OP_FW_INFO => Some(cmd_fw_info),
        OP_ADV_STATS => Some(cmd_adv_stats),
        OP_FIX_HITS => Some(cmd_fix_hits),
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

/// 0xFCF1 -> see msft::adv_stats.
unsafe extern "C" fn cmd_adv_stats(resp: *mut u8, _cmd: *const u8) {
    let mut resp = unsafe { Resp::new(resp) };
    resp.complete(0, &msft::adv_stats());
}

/// 0xFCF2 -> fixes::hits(), u16 LE each (saturating). A 28-byte answer
/// was never delivered, 26 bytes (0xFCF0) are; keep answers small.
unsafe extern "C" fn cmd_fix_hits(resp: *mut u8, _cmd: *const u8) {
    let mut resp = unsafe { Resp::new(resp) };
    let mut r = [0u8; 18];
    for (i, h) in fixes::hits().iter().enumerate() {
        r[i * 2..i * 2 + 2].copy_from_slice(&((*h).min(0xFFFF) as u16).to_le_bytes());
    }
    resp.complete(0, &r);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
