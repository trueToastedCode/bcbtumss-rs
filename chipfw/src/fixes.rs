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

/// How often each code fix ran (read with vendor command 0xFCF2); plain
/// volatile counters, an occasional lost increment does not matter.
pub const FIX_NAMES: [&str; 9] = [
    "radio_e8ae0",
    "hci_queues_reset",
    "sco_cleanup",
    "lmp_txq_remove",
    "hw_seq",
    "activity_reset",
    "radio_calibrate",
    "link_urgency",
    "name_request_complete",
];
static mut HITS: [u32; 9] = [0; 9];

fn hit(i: usize) {
    unsafe {
        let p = core::ptr::addr_of_mut!(HITS) as *mut u32;
        p.add(i).write_volatile(p.add(i).read_volatile().wrapping_add(1));
    }
}

pub fn hits() -> [u32; 9] {
    unsafe { core::ptr::addr_of!(HITS).read_volatile() }
}

fn rd8(a: u32) -> u8 {
    unsafe { (a as *const u8).read_volatile() }
}
fn rd32(a: u32) -> u32 {
    unsafe { (a as *const u32).read_volatile() }
}
fn rd16(a: u32) -> u32 {
    unsafe { (a as *const u16).read_volatile() as u32 }
}
fn wr8(a: u32, v: u8) {
    unsafe { (a as *mut u8).write_volatile(v) }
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
    hit(0);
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
    hit(1);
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

// -------------------------------------------------------------------------
// SCO/eSCO link cleanup: shared voice buffers.
//
// ROM 0xF53A tears down a synchronous link (records of 0x140 bytes at
// 0x81C94): clears bit 20 of +0xE4, drops/frees the link's buffers (+0x5C,
// +0x04), and frees the two buffers shared by all synchronous links (at
// 0x84444 / 0x8449C, allocated on demand by 0xF88C/0x28460 only when they
// are NULL) - but only if the 3-bit link count in 0x80B4C bits 19..21
// (read by ROM 0xF4A4) is exactly 1. When the count no longer says 1 at that
// point the buffers stay allocated after the last voice link is gone.
// We always release them on teardown (they are re-allocated on demand).
// Same as Broadcom's slot 21. (Not exercised by the mSBC/transparent HFP
// path seen here: both pointers stay NULL.)
// -------------------------------------------------------------------------

const ROM_SCO_DROP_BUF: u32 = 0x0000_F958;
const SCO_SHARED_BUF_A: u32 = 0x0008_4444;
const SCO_SHARED_BUF_B: u32 = 0x0008_449C;

fn free_slot(p: u32) {
    let b = rd32(p);
    if b != 0 {
        rom3(ROM_BUF_FREE, b, 0, 0);
        wr32(p, 0);
    }
}

extern "C" fn sco_cleanup(link: u32) {
    hit(2);
    wr32(link + 0xE4, rd32(link + 0xE4) & !(1 << 20));
    if rom3(ROM_SCO_DROP_BUF, link, 0, 0) != 0 {
        wr32(link + 0x5C, 0);
    }
    free_slot(link + 0x5C);
    free_slot(link + 0x04);
    free_slot(SCO_SHARED_BUF_A);
    free_slot(SCO_SHARED_BUF_B);
}

/// BL from 0xF53C, after 0xF53A's `push {r4, r5, lr}`; r0 = link.
#[unsafe(naked)]
pub unsafe extern "C" fn sco_cleanup_hook() {
    naked_asm!("bl {f}", "pop {{r4, r5, pc}}", f = sym sco_cleanup);
}

// -------------------------------------------------------------------------
// LMP transmit queue: don't free the PDU that is being transmitted.
//
// ROM 0x27C44 `lmp_txq_remove(link, id)` searches the link's transmit queue
// (0x8297C + link_index * 0x20, list at +8) for a queued LMP PDU - by
// opcode (byte +0xC >> 1) or, with bit 7 of id set, by the extended/
// accepted opcode (+0xD) - and unlinks (0x3215E) and frees it. 0x27C9C
// uses it when LMP_accepted arrives for sniff/unsniff requests (+0xD 23/24)
// to drop the now-obsolete request. If that PDU is the queue head while the
// queue is in transmission (+0x10 == 0, state +0x1F == 2), the baseband is
// still working on the buffer that gets freed. We leave the head alone in
// that case; otherwise unlink and free it with the pool free (0x31540).
// Same as Broadcom's slot 23. Sniff/unsniff are used constantly with
// headsets (see the HCI scenario).
// -------------------------------------------------------------------------

const LMP_QUEUES: u32 = 0x0008_297C;
const ROM_LIST_UNLINK: u32 = 0x0003_215E;
const ROM_POOL_FREE: u32 = 0x0003_1540;

extern "C" fn lmp_txq_remove(link: u32, id: u32) {
    hit(3);
    let q = LMP_QUEUES + (rd32(link) << 5);
    let list = rd32(q + 8);
    if list == 0 {
        return;
    }
    let first = rd32(list);
    let key = (id & 0x7F) as u8;
    let mut e = first;
    loop {
        let hit = if id & 0x80 != 0 { rd8(e + 0xD) == key } else { rd8(e + 0xC) >> 1 == key };
        if hit {
            if e == first && rd8(q + 0x10) == 0 && rd8(q + 0x1F) == 2 {
                return;
            }
            rom3(ROM_LIST_UNLINK, e, q + 8, 0);
            rom3(ROM_POOL_FREE, e, 0, 0);
            return;
        }
        e = rd32(e);
        if e == first {
            return;
        }
    }
}

/// BL from 0x27C48, after 0x27C44's `push {r4-r6, lr}` (r1 copied to r2,
/// r0/r1 unchanged): r0 = link, r1 = id.
#[unsafe(naked)]
pub unsafe extern "C" fn lmp_txq_remove_hook() {
    naked_asm!("bl {f}", "pop {{r4, r5, r6, pc}}", f = sym lmp_txq_remove);
}

// -------------------------------------------------------------------------
// Hardware register-programming sequence: mask bit 25 of 0xE801C.
//
// ROM 0x31B94 `hw_seq(addr, data[2])` writes addr to 0xE8200 (with an extra
// step 0x3180E when data[0] bit 0 is set), clears control 0xE8080, waits
// twice (0x31E38), writes data to 0xE820C/0xE8208, sets 0xE8080 = 2, waits
// three times and clears the data registers. We do the same with bit 25
// of the neighbouring register 0xE801C cleared for the duration of the
// sequence and restored afterwards. Same as Broadcom's slot 70
// (hardware-level workaround; the function of bit 25 is not identified).
// -------------------------------------------------------------------------

const HW_ADDR: u32 = 0x000E_8200;
const HW_CTRL: u32 = 0x000E_8080;
const HW_E801C: u32 = 0x000E_801C;
const ROM_HW_SEQ_PRE: u32 = 0x0003_180E;
const ROM_HW_WAIT: u32 = 0x0003_1E38;

extern "C" fn hw_seq(addr: u32, data: u32) {
    hit(4);
    wr32(HW_ADDR, addr);
    if rd32(data) & 1 != 0 {
        rom3(ROM_HW_SEQ_PRE, addr, data, 0);
    }
    wr32(HW_CTRL, 0);
    let saved = rd32(HW_E801C);
    wr32(HW_E801C, saved & !(1 << 25));
    rom3(ROM_HW_WAIT, 0, 0, 0);
    rom3(ROM_HW_WAIT, 0, 0, 0);
    wr32(HW_ADDR + 0xC, rd32(data));
    wr32(HW_ADDR + 0x8, rd32(data + 4));
    wr32(HW_CTRL, 2);
    rom3(ROM_HW_WAIT, 0, 0, 0);
    rom3(ROM_HW_WAIT, 0, 0, 0);
    rom3(ROM_HW_WAIT, 0, 0, 0);
    wr32(HW_E801C, saved);
    wr32(HW_ADDR + 0xC, 0);
    wr32(HW_ADDR + 0x8, 0);
}

/// BL from 0x31B98, after 0x31B94's `push {r4, r5, lr}` (r1 copied to r5):
/// r0 = addr, r1 = data.
#[unsafe(naked)]
pub unsafe extern "C" fn hw_seq_hook() {
    naked_asm!("bl {f}", "pop {{r4, r5, pc}}", f = sym hw_seq);
}

// -------------------------------------------------------------------------
// Baseband activity state reset (0x82D2C).
//
// ROM 0x16A2A clears the 7-word activity state at 0x82D2C (0x54F2C) and
// stops its timer (0x8C520, ROM timer_stop 0x4D462). It leaves a running
// activity record at 0x82FEC alone and does not restore register 0xE8AEC,
// which the activity code at 0x17008 sets to 0x8B. We additionally abort
// that activity (ROM 0xAC90) when one is active (first word non-zero) and
// write 0x8B to 0xE8AEC. Same as Broadcom's slot 28.
// -------------------------------------------------------------------------

const ACT_STATE: u32 = 0x0008_2D2C;
const ROM_MEMCLR: u32 = 0x0005_4F2C;
const ACT_TIMER: u32 = 0x0008_C520;
const ROM_TIMER_STOP: u32 = 0x0004_D462;
const ACT_RECORD: u32 = 0x0008_2FEC;
const ROM_ACT_ABORT: u32 = 0x0000_AC90;
const REG_E8AEC: u32 = 0x000E_8AEC;

extern "C" fn activity_reset() {
    hit(5);
    rom3(ROM_MEMCLR, ACT_STATE, 7, 0);
    rom3(ROM_TIMER_STOP, ACT_TIMER, 0, 0);
    if rd32(ACT_RECORD) != 0 {
        rom3(ROM_ACT_ABORT, 0, 0, 0);
    }
    wr32(REG_E8AEC, 0x8B);
}

/// BL from 0x16A2C, after 0x16A2A's `push {lr}`.
#[unsafe(naked)]
pub unsafe extern "C" fn activity_reset_hook() {
    naked_asm!("bl {f}", "pop {{pc}}", f = sym activity_reset);
}

// -------------------------------------------------------------------------
// Radio calibration (ROM 0x40C64).
//
// The ROM searches two settings, starting at +0x3FF (+8) and -0x3FF
// (+0x10): apply a setting (0x40F9A converts it; written to *p[0], *p[1]
// cleared), measure (0x410A8(4)), compare the two results and move the
// worse end by 3*|delta|-2 (0x41154), at most 12 rounds until |delta| <= 4;
// result: span (+0x1C) and centre (+0x20). Before measuring it settles once
// (0x41078) with the first setting applied.
// We add, as Broadcom's slot 14 does: radio register 0x43 is programmed
// first (via 0x33248) with the byte at +0x55 of the calibration config
// (*0x8CCD4) when the feature bit 1 of 0x81B2C is set and the value is
// <= 0x12, else 0x12; and after the first settle the second setting is
// applied and measured once, with another settle if that reading is < 6.
// The search itself is unchanged (0x411E0 = apply + 0x410A8(4)).
// -------------------------------------------------------------------------

const ROM_RADIO_WRITE: u32 = 0x0003_3248;
const CAL_FEATURES: u32 = 0x0008_1B2C;
const CAL_CONFIG_PTR: u32 = 0x0008_CCD4;
const ROM_CAL_CONVERT: u32 = 0x0004_0F9A;
const ROM_CAL_SETTLE: u32 = 0x0004_1078;
const ROM_CAL_MEASURE: u32 = 0x0004_10A8;
const ROM_CAL_MAG: u32 = 0x0004_1154;

fn cal_apply(p: u32, setting: u32) {
    let v = rom3(ROM_CAL_CONVERT, setting, 0, 0);
    wr32(rd32(p), v);
    wr32(rd32(p + 4), 0);
}

fn cal_measure() -> i32 {
    rom3(ROM_CAL_MEASURE, 4, 0, 0) as i32
}

extern "C" fn radio_calibrate(p: u32) {
    hit(6);
    let mut reg43 = 0x12;
    if rd32(CAL_FEATURES) & 2 != 0 {
        let v = rd8(rd32(CAL_CONFIG_PTR) + 0x55) as u32;
        if v <= 0x12 {
            reg43 = v;
        }
    }
    rom3(ROM_RADIO_WRITE, 0x43, reg43, 0);

    wr32(p + 8, 0x3FF);
    wr32(p + 0x10, (-0x3FFi32) as u32);
    cal_apply(p, p + 8);
    rom3(ROM_CAL_SETTLE, 0, 0, 0);
    cal_apply(p, p + 0x10);
    let b = cal_measure();
    wr32(p + 0x14, b as u32);
    if b < 6 {
        rom3(ROM_CAL_SETTLE, 0, 0, 0);
    }
    let mut rounds = 0;
    loop {
        cal_apply(p, p + 8);
        let a = cal_measure();
        wr32(p + 0xC, a as u32);
        cal_apply(p, p + 0x10);
        let b = cal_measure();
        wr32(p + 0x14, b as u32);
        let d = b.wrapping_sub(a);
        let m = rom3(ROM_CAL_MAG, d as u32, 0, 0) as i32;
        if m <= 4 {
            break;
        }
        rounds += 1;
        if rounds == 12 {
            break;
        }
        if d > 4 {
            wr32(p + 0x10, (rd32(p + 0x10) as i32).wrapping_add(3 * m - 2) as u32);
        } else {
            wr32(p + 8, (rd32(p + 8) as i32).wrapping_sub(3 * m - 2) as u32);
        }
    }
    let hi = rd32(p + 8) as i32;
    let lo = rd32(p + 0x10) as i32;
    wr32(p + 0x1C, hi.wrapping_sub(lo) as u32);
    wr32(p + 0x20, (hi.wrapping_add(lo) / 2) as u32);
}

/// BL from 0x40C68, after 0x40C64's `push {r4-r6, lr}; movs r5, #0`; r0 = p.
#[unsafe(naked)]
pub unsafe extern "C" fn radio_calibrate_hook() {
    naked_asm!("bl {f}", "pop {{r4, r5, r6, pc}}", f = sym radio_calibrate);
}

// -------------------------------------------------------------------------
// Condition fixes: a naked stub replaces a load/compare inside a ROM
// function and branches back to one of the ROM's own continuation points,
// so the rest of the ROM function runs unchanged.
// -------------------------------------------------------------------------

// ROM 0x6656 (end of a baseband activity whose state record is 0x82C64,
// r5 = record): before finishing it calls 0x6194 when the byte at +0x16 of
// the object pointed to by +0x10 is set - dereferencing +0x10 without a
// NULL check (it is cleared at the end of this very function). We test the
// record's own word at +0x14 instead and pass it to 0x6194, as Broadcom's
// slot 6 does. Replaces `ldr r0,[r5,#0x10]; ldrb r3,[r0,#0x16]` at 0x666C;
// continues at the `bl 0x6194` (0x6674) or after it (0x6678).
#[unsafe(naked)]
pub unsafe extern "C" fn activity_end_cond_hook() {
    naked_asm!(
        "ldr r0, [r5, #0x14]",
        "cmp r0, #0",
        "beq 1f",
        "ldr r3, ={call}",
        "bx r3",
        "1:",
        "ldr r3, ={skip}",
        "bx r3",
        ".ltorg",
        call = const 0x0000_6674 | 1,
        skip = const 0x0000_6678 | 1,
    );
}

// ROM 0x84BE (r4 = r0 = link record): for a record of type 3 in state 12 it
// runs 0x95F8 + 0x8F1A (when it is not the current activity, or the timing
// check passes). Broadcom's slot 8 adds the condition that the byte at
// +0x25 is zero; everything else in their replacement is the ROM code with
// its helpers inlined. Replaces `ldrb r3,[r0,#0x14]; cmp r3,#0xC` at 0x84C8;
// continues at 0x84CE (the state-12 block) or 0x850C (after it).
#[unsafe(naked)]
pub unsafe extern "C" fn link_state12_cond_hook() {
    naked_asm!(
        "ldrb r3, [r4, #0x14]",
        "cmp r3, #12",
        "bne 1f",
        "movs r3, #0x25",
        "ldrb r3, [r4, r3]",
        "cmp r3, #0",
        "bne 1f",
        "ldr r3, ={cont}",
        "bx r3",
        "1:",
        "ldr r3, ={skip}",
        "bx r3",
        ".ltorg",
        cont = const 0x0000_84CE | 1,
        skip = const 0x0000_850C | 1,
    );
}

// -------------------------------------------------------------------------
// Link urgency level (ROM 0x5220).
//
// For the current link record (*0x821B4) the ROM computes how long the link
// has been without the relevant traffic (the largest of several ages
// against the link clock, 0x318DA/0x31810, 16-bit) and stores an urgency
// level 0..7 at +0xA5 (= +0x94+0x11) using the threshold tables at 0x80234
// and 0x802EC (levels 6/7 depend on the object from 0xB094 being of type
// 0x11). If the link's supervision limit (+0x96) is exceeded it instead
// starts the timeout handling (0x69CE, 0x11380) and stops.
// Broadcom's slot 18 keeps all of that and adds one rule at the end: when
// the byte at +0xAC (= +0x94+0x18) is 1, levels 5 and 6 are lowered to 4.
// Re-implemented here instruction by instruction, plus that rule.
// (Low-level port: what +0xAC marks is not identified yet.)
// -------------------------------------------------------------------------

const CUR_LINK: u32 = 0x0008_21B4;
const ROM_LINK_CLOCK: u32 = 0x0003_18DA;
const ROM_CLOCK_DIFF: u32 = 0x0003_1810;
const ROM_LINK_TIMEOUT: u32 = 0x0000_69CE;
const ROM_LINK_TIMEOUT_EVT: u32 = 0x0001_1380;
const ROM_LINK_OBJ: u32 = 0x0000_B094;
const URGENCY_T1: u32 = 0x0008_0234;
const URGENCY_T2: u32 = 0x0008_02EC;

extern "C" fn link_urgency() {
    hit(7);
    let rec = rd32(CUR_LINK);
    let now = rom3(ROM_LINK_CLOCK, rd8(rec + 0xE) as u32, 0, 0) >> 1;
    let mut age = rom3(ROM_CLOCK_DIFF, now, rd32(rec + 0x48), 0);
    let q = rec + 0x94;
    let limit = rd16(q + 2);
    if limit != 0 && age > limit {
        let st = rd8(rec + 0x14);
        if st != 0x0B && st != 0x0D {
            rom3(ROM_LINK_TIMEOUT, rec, q, limit);
            rom3(ROM_LINK_TIMEOUT_EVT, 1 << 12, rd8(rec + 0x64 + 0x1C) as u32, 0);
            return;
        }
    }
    let since = |off: u32| now.wrapping_sub(rd16(q + off)) & 0xFFFF;
    if rd8(q + 0x14) != 0 {
        age = age.max(since(6));
    }
    if rd32(rec + 0x7C) != 0 {
        age = age.max(since(8));
    }
    let t4 = since(4);
    age = age.max(t4);
    let r7 = rd16(q).wrapping_sub(4);
    if t4 >= r7 && rd8(q + 0x13) >= 2 {
        wr8(q + 0x13, 0);
    }
    let level: u8 = if age <= rd16(URGENCY_T1) {
        if t4 < r7 { 0 } else { 3 }
    } else if age <= rd16(URGENCY_T1 + 2) {
        4
    } else if age <= rd16(URGENCY_T1 + 4) {
        5
    } else {
        let o = rom3(ROM_LINK_OBJ, rd8(rec + 0x64 + 0x1C) as u32, 0, 0);
        if o != 0 && rd8(o + 0x10) == 0x11 {
            if age <= rd16(URGENCY_T2 + 2) {
                5
            } else if age <= rd16(URGENCY_T2 + 4) {
                wr8(o + 0x12, 0x5E);
                6
            } else {
                7
            }
        } else if age <= rd16(URGENCY_T1 + 6) {
            6
        } else {
            7
        }
    };
    wr8(q + 0x11, level);
    if rd8(q + 0x18) == 1 && (level == 5 || level == 6) {
        wr8(q + 0x11, 4);
    }
}

/// BL from 0x5224, after 0x5220's `push {r4-r7, lr}; ldr r5, =0x821B4`.
#[unsafe(naked)]
pub unsafe extern "C" fn link_urgency_hook() {
    naked_asm!("bl {f}", "pop {{r4, r5, r6, r7, pc}}", f = sym link_urgency);
}

// -------------------------------------------------------------------------
// Remote name request: Remote Host Supported Features Notification.
//
// During a remote name request the controller should report the remote
// host's features (HCI event 0x3D, ROM 0x2B608) before Remote Name Request
// Complete (event 7). ROM 0x2AE96(conn, status) completes a name request:
// it sends 0x3D when bits 21 and 24 of conn+0x1C are set, then, if bit 22
// (name request outstanding) is set, fills the pre-allocated event buffer
// (conn+0x44: [7, 0xFF, status, BD_ADDR, name...]), clears bit 22 and
// sends it. Bit 21 is set together with bit 22 only when a request starts
// on the connection itself (0x2BEFC); a request handed over from a paging
// record (0x1130C) sets only bit 22, so 0x3D is lost there.
// Broadcom's slots 29-31 use a separate flag instead: bit 31 of conn+0xEC,
// set wherever bit 22 is set (both places), tested (with bit 24) for 0x3D
// and cleared when event 7 is sent. Same here.
// -------------------------------------------------------------------------

const ROM_EVT_REMOTE_HOST_FEATURES: u32 = 0x0002_B608;
const ROM_COPY: u32 = 0x0005_4984;
const ROM_EVT_SEND: u32 = 0x0002_AADC;
const NAME_REQ_FLAG: u32 = 1 << 31; // in conn+0xEC

extern "C" fn name_request_complete(conn: u32, status: u32) {
    hit(8);
    let f = rd32(conn + 0x1C);
    if rd32(conn + 0xEC) & NAME_REQ_FLAG != 0 && f & (1 << 24) != 0 {
        rom3(ROM_EVT_REMOTE_HOST_FEATURES, conn, conn + 0x3C, 0);
    }
    if rd32(conn + 0x1C) & (1 << 22) != 0 {
        let ev = rd32(conn + 0x44);
        wr8(ev, 7);
        wr8(ev + 1, 0xFF);
        wr8(ev + 2, status as u8);
        rom3(ROM_COPY, ev + 3, conn + 0x28, 6);
        wr32(conn + 0x44, 0);
        wr32(conn + 0x1C, rd32(conn + 0x1C) & !(1 << 22));
        wr32(conn + 0xEC, rd32(conn + 0xEC) & !NAME_REQ_FLAG);
        rom3(ROM_EVT_SEND, ev, 0, 0);
    }
}

/// BL from 0x2AE98, after 0x2AE96's `push {r4-r6, lr}`: r0 = conn, r1 = status.
#[unsafe(naked)]
pub unsafe extern "C" fn name_request_complete_hook() {
    naked_asm!("bl {f}", "pop {{r4, r5, r6, pc}}", f = sym name_request_complete);
}

/// Replaces `ldr r3,[r0,#0x1C]; orrs r3,r1` at 0x1130C (r1 = 1 << 22, r0 =
/// the connection taking over a name request): set bit 22 as the ROM does
/// plus our flag, continue at the ROM's `bl 0x13068` (0x11312).
#[unsafe(naked)]
pub unsafe extern "C" fn name_request_handover_hook() {
    naked_asm!(
        "movs r2, #0xEC",
        "ldr r3, [r0, r2]",
        "movs r1, #1",
        "lsls r1, r1, #31",
        "orrs r3, r1",
        "str r3, [r0, r2]",
        "movs r1, #1",
        "lsls r1, r1, #22",
        "ldr r3, [r0, #0x1C]",
        "orrs r3, r1",
        "str r3, [r0, #0x1C]",
        "ldr r3, ={cont}",
        "bx r3",
        ".ltorg",
        cont = const 0x0001_1312 | 1,
    );
}

/// Replaces `ldr r0,[r5,#0x1C]; movs r1,#3` at 0x2BEFC (start of a name
/// request on connection r5): set bits 21/22 as the ROM does plus our flag,
/// continue at 0x2BF06 with r0/r1 as the ROM leaves them.
#[unsafe(naked)]
pub unsafe extern "C" fn name_request_start_hook() {
    naked_asm!(
        "movs r2, #0xEC",
        "ldr r0, [r5, r2]",
        "movs r1, #1",
        "lsls r1, r1, #31",
        "orrs r0, r1",
        "str r0, [r5, r2]",
        "ldr r0, [r5, #0x1C]",
        "movs r1, #3",
        "lsls r1, r1, #21",
        "orrs r0, r1",
        "str r0, [r5, #0x1C]",
        "ldr r3, ={cont}",
        "bx r3",
        ".ltorg",
        cont = const 0x0002_BF06 | 1,
    );
}

/// Replaces `str r1,[r5,#0x10]; (bl 0xF40C, first half)` at 0x16AB8 in ROM
/// 0x16A9A: the activity state at 0x82D2C gets the object (+0x10) and, as
/// Broadcom's slot 37 adds, the link it belongs to (+0x0C, r4), which the
/// ROM never stored. Then the ROM's `bl 0xF40C` (r0 = link) is redone and
/// execution continues at 0x16ABE.
#[unsafe(naked)]
pub unsafe extern "C" fn activity_link_hook() {
    naked_asm!(
        "str r1, [r5, #0x10]",
        "str r4, [r5, #0x0C]",
        "ldr r3, ={f40c}",
        "bl 2f",
        "ldr r3, ={cont}",
        "bx r3",
        "2:",
        "bx r3",
        ".ltorg",
        f40c = const 0x0000_F40C | 1,
        cont = const 0x0001_6ABE | 1,
    );
}
