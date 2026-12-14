//! Fixes of ROM bugs, re-implemented by us from our own analysis of the ROM.
//!
//! Each fix documents what the ROM does, what the Bluetooth Core
//! specification requires, and what we change. Simple fixes replace a
//! single ROM word (two Thumb instructions) through a patch slot without any
//! code ("word patches"); `bcmfw build --rom` checks the original word.
//! Fixes that need code hook a ROM word with a `BL` to a naked stub here
//! (table in main.rs) and re-implement the ROM function in Rust.

use core::arch::naked_asm;
use core::mem::transmute;

fn rd8(a: u32) -> u8 {
    unsafe { (a as *const u8).read_volatile() }
}
fn rd32(a: u32) -> u32 {
    unsafe { (a as *const u32).read_volatile() }
}
fn wr32(a: u32, v: u32) {
    unsafe { (a as *mut u32).write_volatile(v) }
}
/// Call a ROM function (Thumb address) with up to three arguments.
fn rom3(f: u32, a: u32, b: u32, c: u32) -> u32 {
    unsafe {
        let f: extern "C" fn(u32, u32, u32) -> u32 = transmute((f | 1) as usize);
        f(a, b, c)
    }
}

/// Thumb-1 `push {lr}` / `pop {r4, r5, pc}` / `subs r3, r0, #1`.
const PUSH_LR: [u8; 2] = [0x00, 0xB5];
const POP_R4_R5_PC: [u8; 2] = [0x30, 0xBD];
const SUBS_R3_R0_1: [u8; 2] = [0x43, 0x1E];

/// One direct ROM word replacement.
#[repr(C)]
pub struct Word {
    pub rom_addr: u32,
    /// the ROM's bytes at rom_addr (memory order), verified at build time
    pub original: [u8; 4],
    /// replacement bytes (memory order)
    pub value: [u8; 4],
}

/// Thumb-1 `movs rd, #imm8` (format 3, op 00).
const fn movs(rd: u8, imm: u8) -> [u8; 2] {
    [imm, 0x20 | rd]
}

/// Thumb-1 `adds rd, #imm8` (format 3, op 10).
const fn adds(rd: u8, imm: u8) -> [u8; 2] {
    [imm, 0x30 | rd]
}

/// Thumb-1 `cmp rn, #imm8` (format 3, op 01).
const fn cmp(rn: u8, imm: u8) -> [u8; 2] {
    [imm, 0x28 | rn]
}

/// Thumb-1 `lsrs rd, rm, #imm5` (format 1, op 01).
const fn lsrs(rd: u8, rm: u8, imm: u8) -> [u8; 2] {
    let v: u16 = 0x0800 | ((imm as u16 & 0x1F) << 6) | ((rm as u16) << 3) | rd as u16;
    [v as u8, (v >> 8) as u8]
}

const fn pair(a: [u8; 2], b: [u8; 2]) -> [u8; 4] {
    [a[0], a[1], b[0], b[1]]
}

#[used]
#[unsafe(link_section = ".bcbtums.words")]
static WORDS: [Word; 3] = [
    // ---------------------------------------------------------------------
    // LE connection parameters: Peripheral (slave) latency upper bound.
    //
    // ROM 0x4638C `le_conn_params_valid(int_min, int_max, latency, timeout,
    // ce_min, ce_max)` is used by HCI_LE_Create_Connection (via 0x4647E)
    // and HCI_LE_Connection_Update (via 0x46772); a false result gives
    // status 0x12 (Invalid HCI Command Parameters). Its latency check is
    //     movs r3, #0xFF ; adds r3, #0xF5   -> r3 = 0x1F4 (500)
    //     cmp  r6, r3    ; bhi invalid
    // i.e. latency 500 is accepted. Core spec v4.0 Vol 2 Part E 7.8.12:
    // Conn_Latency range 0x0000-0x01F3 (499). Building the limit as
    // 0xFE + 0xF5 = 0x1F3 rejects 500 as the specification requires.
    // ---------------------------------------------------------------------
    Word {
        rom_addr: 0x0004_63A4,
        original: pair(movs(3, 0xFF), adds(3, 0xF5)),
        value: pair(movs(3, 0xFE), adds(3, 0xF5)),
    },
    // ---------------------------------------------------------------------
    // Baseband scheduler: lead time before a scheduled activity.
    //
    // ROM 0x7F36 works out how far away (in half-slots, 312.5 us: the
    // target clock is shifted left by one) the next activity of a link is,
    // and when it is too close to be programmed into the radio it marks it
    // as "due now" (*out = 1, return 1) instead of arming a timer:
    //     ldr  r3, [sp,#0x34]   ; distance in half-slots
    //     lsrs r0, r3, #1       ; -> slots
    //     cmp  r0, #1 ; bhi later   => "due now" only for distance <= 3
    // A distance of exactly 4 half-slots (1.25 ms) is then still armed,
    // which leaves the hardware one half-slot less than in all other cases.
    // We compare the half-slot count itself against 4 (r0 keeps the slot
    // value the code uses afterwards), so 4 is treated as "due now" too.
    // Broadcom's slot 13 makes the same one-instruction change; no other
    // Broadcom patch code references this function.
    // ---------------------------------------------------------------------
    Word {
        rom_addr: 0x0000_8098,
        original: pair(lsrs(0, 3, 1), cmp(0, 1)),
        value: pair(lsrs(0, 3, 1), cmp(3, 4)),
    },
    // Entry of ROM 0xE086 (`radio_e8ae0`, see below): the word at 0xE084
    // holds the previous function's last instruction and 0xE086's first.
    // Its first instruction becomes `push {lr}` so the hook at 0xE088 can
    // BL to us and return with `pop {pc}`.
    Word {
        rom_addr: 0x0000_E084,
        original: pair(POP_R4_R5_PC, SUBS_R3_R0_1),
        value: pair(POP_R4_R5_PC, PUSH_LR),
    },
];

// -------------------------------------------------------------------------
// Radio register 0xE8AE0 and the parameter set for mode 3.
//
// ROM 0xE086 `radio_e8ae0(n)` is `*(u32*)0xE8AE0 = n - 1` (all ROM callers
// pass 2: the link state handlers' "event 2" paths, ACL/SCO/page/inquiry
// alike). ROM 0x55308 `radio_profile(mode)` loads one of two 4-register
// sets (0xEFD54..0xEFD60) from the table at 0x8BF0A when the mode changes
// (cached in 0x81704). In the ROM it is only called from a vendor command
// and one other place; when the global radio mode byte at 0x80838 is 3,
// nothing re-applies the set after the register write above.
// Our replacement does the write and, in mode 3, re-applies the register
// set for the same mode value. Equivalent to Broadcom's slots 3/4.
// (Low-level port: the meaning of mode 3 is not identified yet.)
// -------------------------------------------------------------------------

const RADIO_REG_E8AE0: u32 = 0x000E_8AE0;
const RADIO_MODE: u32 = 0x0008_0838;
const ROM_RADIO_PROFILE: u32 = 0x0005_5308;

extern "C" fn radio_e8ae0(n: u32) {
    wr32(RADIO_REG_E8AE0, n.wrapping_sub(1));
    if rd8(RADIO_MODE) == 3 {
        rom3(ROM_RADIO_PROFILE, n, 0, 0);
    }
}

/// BL from 0xE088 (0xE086 pushed the caller's lr): r0 = n. Callers are
/// Thumb, so `pop {pc}` (no interworking on ARMv4T) returns correctly.
#[unsafe(naked)]
pub unsafe extern "C" fn radio_e8ae0_hook() {
    naked_asm!("bl {f}", "pop {{pc}}", f = sym radio_e8ae0);
}

// -------------------------------------------------------------------------
// HCI_Reset: buffers held by the two records at 0x85980 are leaked.
//
// ROM 0x26ABC (called from the HCI dispatcher at 0x2AA54 on reset) flushes
// the 13 queues at 0x8297C (0x20 bytes each: 0x26AF0(q, 0, 0), then
// 0x26ADC(q) frees every queued element), then calls 0x26A70, which
// re-initialises state and clears the two 0x30-byte records at 0x85980.
// A record in state 2 (+0x2C) still owns a pool buffer (+0x24); clearing
// it loses the buffer, so every reset in that state shrinks the pool
// (ROM 0x315CC is the matching free). We free it before 0x26A70 runs.
// Same effect as Broadcom's slot 26.
// -------------------------------------------------------------------------

const QUEUES: u32 = 0x0008_297C;
const ROM_QUEUE_RESET: u32 = 0x0002_6AF0;
const ROM_QUEUE_FLUSH: u32 = 0x0002_6ADC;
const RECORDS: u32 = 0x0008_5980;
const ROM_BUF_FREE: u32 = 0x0003_15CC;
const ROM_RESET_STATE: u32 = 0x0002_6A70;

extern "C" fn hci_queues_reset() {
    for i in 0..13 {
        let q = QUEUES + i * 0x20;
        rom3(ROM_QUEUE_RESET, q, 0, 0);
        rom3(ROM_QUEUE_FLUSH, q, 0, 0);
    }
    for i in 0..2 {
        let r = RECORDS + i * 0x30;
        let buf = rd32(r + 0x24);
        if rd8(r + 0x2C) == 2 && buf != 0 {
            rom3(ROM_BUF_FREE, buf, 0, 0);
        }
    }
    rom3(ROM_RESET_STATE, 0, 0, 0);
}

/// BL from 0x26AC0, inside 0x26ABC after its `push {r4, r5, lr}`: do the
/// whole function, then return from it with its own frame.
#[unsafe(naked)]
pub unsafe extern "C" fn hci_queues_reset_hook() {
    naked_asm!("bl {f}", "pop {{r4, r5, pc}}", f = sym hci_queues_reset);
}
