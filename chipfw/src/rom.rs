//! Calls into ROM routines of the BCM20702A1 (LMP subversion 0x220E).
//!
//! Addresses and behaviour come from our own disassembly of the pristine ROM
//! (see docs/FIRMWARE.md, "ROM services"). Call them only from handler
//! context (the HCI dispatcher thread).

use core::mem::transmute;

/// `conn_by_handle(handle, kinds) -> *conn` (ROM 0xEBD6).
/// kinds bit 0: ACL table (11 entries of 0x110 bytes at 0x83888),
/// kinds bit 1: SCO/eSCO table (3 entries of 0x140 bytes at 0x81C94).
/// Returns NULL when no live connection has that handle. Word 0 of an ACL
/// entry is the link id used by the link-manager routines below.
const CONN_BY_HANDLE: usize = 0x0000_EBD6 | 1;

/// `link_rssi(link_id, out: *mut i8) -> bool` (ROM 0xE00A): raw receiver RSSI
/// of a link in dBm (signed). Link ids 1..=11 are BR/EDR ACL links,
/// 0x0E..=0x10 LE links. HCI_Read_RSSI turns this into a value relative to
/// the golden receive power range.
const LINK_RSSI: usize = 0x0000_E00A | 1;

pub const KIND_ACL: u32 = 1;

/// Per-connection flag word checked by HCI_Read_RSSI; bit 2 set means RSSI
/// is not valid in the link's current state (ROM answers 0x0C).
const CONN_FLAGS: usize = 0xF8;

pub enum Rssi {
    NoConnection,
    NotAvailable,
    Dbm(i8),
}

/// Absolute RSSI of the BR/EDR ACL connection `handle`.
pub fn acl_rssi(handle: u16) -> Rssi {
    unsafe {
        let by_handle: extern "C" fn(u32, u32) -> *const u32 = transmute(CONN_BY_HANDLE);
        let link_rssi: extern "C" fn(u32, *mut i8) -> u32 = transmute(LINK_RSSI);
        let conn = by_handle((handle & 0x0FFF) as u32, KIND_ACL);
        if conn.is_null() {
            return Rssi::NoConnection;
        }
        let flags = (conn as *const u8).add(CONN_FLAGS).cast::<u32>().read_volatile();
        if flags & (1 << 2) != 0 {
            return Rssi::NotAvailable;
        }
        let mut v: i8 = 0;
        if link_rssi(conn.read_volatile(), &mut v) == 0 {
            return Rssi::NotAvailable;
        }
        Rssi::Dbm(v)
    }
}

/// `le_conn_by_handle(handle) -> *conn` (ROM 0x45DC0): 15 LE connection
/// records of 0xC0 bytes at 0x89028 (+0x30 bit 0 = in use, +0x2C handle).
const LE_CONN_BY_HANDLE: usize = 0x0004_5DC0 | 1;
/// Byte in an LE connection record: index of its link-layer state.
const LE_CONN_LL_INDEX: usize = 0xBE;
/// `ll_rssi(index) -> i8` (ROM 0x49258): last RSSI (dBm) of an LE link,
/// read under the IRQ lock; what HCI_Read_RSSI (ROM 0x46BC2) returns for LE.
const LE_LINK_RSSI: usize = 0x0004_9258 | 1;

/// HCI_Read_RSSI's LE test (ROM 0x45E96): LE handles are 0x40..=0x5F
/// (ignoring bits 8..11).
pub fn is_le_handle(handle: u16) -> bool {
    ((handle as u32 & 0xFFFF_F0FF).wrapping_sub(0x40)) < 0x20
}

/// RSSI of the LE connection `handle` (dBm).
pub fn le_rssi(handle: u16) -> Rssi {
    unsafe {
        let by_handle: extern "C" fn(u32) -> *const u8 = transmute(LE_CONN_BY_HANDLE);
        let ll_rssi: extern "C" fn(u32) -> i32 = transmute(LE_LINK_RSSI);
        let conn = by_handle((handle & 0x0FFF) as u32);
        if conn.is_null() {
            return Rssi::NoConnection;
        }
        let idx = conn.add(LE_CONN_LL_INDEX).read_volatile();
        Rssi::Dbm(ll_rssi(idx as u32) as i8)
    }
}

/// RSSI of any connection: BR/EDR ACL first, then LE (same order as the ROM).
pub fn conn_rssi(handle: u16) -> (Rssi, bool) {
    match acl_rssi(handle) {
        Rssi::NoConnection if is_le_handle(handle) => (le_rssi(handle), true),
        r => (r, false),
    }
}

// ---------------------------------------------------------------------------
// Interrupt lock (ROM 0x4D778 / 0x4D78C, Thumb->ARM veneers around the CPSR
// I/F bits): `let s = irq_disable(); ...; irq_restore(s);` Nests.
// ---------------------------------------------------------------------------

const IRQ_DISABLE: usize = 0x0004_D778 | 1;
const IRQ_RESTORE: usize = 0x0004_D78C | 1;

pub fn with_irqs_off<R>(f: impl FnOnce() -> R) -> R {
    unsafe {
        let disable: extern "C" fn() -> u32 = transmute(IRQ_DISABLE);
        let restore: extern "C" fn(u32) = transmute(IRQ_RESTORE);
        let s = disable();
        let r = f();
        restore(s);
        r
    }
}

// ---------------------------------------------------------------------------
// Software timers (delta list at 0x8CD2C, serviced by the ThreadX
// "System Timer Thread"). Timer block layout (we only need >= 0x14 bytes):
//   +0x00 next (0 = not queued), +0x04 callback(arg), +0x08 arg,
//   +0x0C remaining ticks (delta), +0x10 reload ticks (0 = one-shot)
// One tick is 12.5 ms: the ROM converts microseconds with `us / 12500`
// (e.g. inquiry length N x 1.28 s -> N x 1280000 / 12500 ticks).
// Callbacks run in the timer thread.
// ---------------------------------------------------------------------------

const TIMER_INIT: usize = 0x0004_D424 | 1; // (timer, callback, arg, reload)
const TIMER_START: usize = 0x0004_D43A | 1; // (timer, ticks) (re)arms
const TIMER_STOP: usize = 0x0004_D462 | 1; // (timer)

pub const TICK_US: u32 = 12_500;

#[repr(C, align(4))]
pub struct Timer(pub [u32; 8]);

impl Timer {
    pub const fn new() -> Self {
        Timer([0; 8])
    }
}

pub type TimerFn = extern "C" fn(arg: u32);

pub unsafe fn timer_init(t: *mut Timer, f: TimerFn, arg: u32, reload_ticks: u32) {
    unsafe {
        let init: extern "C" fn(*mut Timer, TimerFn, u32, u32) = transmute(TIMER_INIT);
        init(t, f, arg, reload_ticks)
    }
}

pub unsafe fn timer_start(t: *mut Timer, ticks: u32) {
    unsafe {
        let start: extern "C" fn(*mut Timer, u32) = transmute(TIMER_START);
        start(t, ticks)
    }
}

pub unsafe fn timer_stop(t: *mut Timer) {
    unsafe {
        let stop: extern "C" fn(*mut Timer) = transmute(TIMER_STOP);
        stop(t)
    }
}

// ---------------------------------------------------------------------------
// HCI events to the host.
//   evt_alloc(code, n) (ROM 0x2ABC6): pool buffer of n+1 bytes,
//       [0] = event code, [1] = n - 2 (parameter length); NULL when empty.
//   evt_send(buf) (ROM 0x2AADC): appends the transport byte, applies the
//       event mask (codes 0x0E/0x0F/0x13/0xEF/0xFF always pass), queues it
//       for the host and frees the buffer.
// ---------------------------------------------------------------------------

const EVT_ALLOC: usize = 0x0002_ABC6 | 1;
const EVT_SEND: usize = 0x0002_AADC | 1;

/// Send HCI event `code` with parameters `params` (<= 64 bytes).
pub fn send_event(code: u8, params: &[u8]) -> bool {
    unsafe {
        let alloc: extern "C" fn(u32, u32) -> *mut u8 = transmute(EVT_ALLOC);
        let send: extern "C" fn(*mut u8) = transmute(EVT_SEND);
        let n = params.len().min(64);
        let b = alloc(code as u32, (n + 2) as u32);
        if b.is_null() {
            return false;
        }
        for (i, v) in params[..n].iter().enumerate() {
            b.add(2 + i).write_volatile(*v);
        }
        send(b);
        true
    }
}

// ---------------------------------------------------------------------------
// LE advertising reports
// ---------------------------------------------------------------------------

/// ROM 0x46E80: turn an advertising-report batch into HCI LE Advertising
/// Report event(s) and send them; clears the batch count.
const ADV_BATCH_FLUSH: usize = 0x0004_6E80 | 1;
/// ROM 0x46E3C: send an LE meta event buffer if the LE meta event is enabled
/// in the event mask (frees it otherwise).
const LE_META_SEND: usize = 0x0004_6E3C | 1;

pub fn adv_batch_flush(batch: *mut u8) {
    unsafe {
        let f: extern "C" fn(*mut u8) = transmute(ADV_BATCH_FLUSH);
        f(batch)
    }
}

/// Send one LE Advertising Report (subevent 0x02) built from a 41-byte
/// report record (used for RSSI-averaged reports of sampled monitors).
pub fn send_le_adv_report(r: &[u8; 41]) {
    unsafe {
        let alloc: extern "C" fn(u32, u32) -> *mut u8 = transmute(EVT_ALLOC);
        let send: extern "C" fn(*mut u8) = transmute(LE_META_SEND);
        let dlen = (r[8] as usize).min(31);
        let params = 2 + 1 + 1 + 6 + 1 + dlen + 1;
        let b = alloc(0x3E, (params + 2) as u32);
        if b.is_null() {
            return;
        }
        let mut i = 2;
        let mut put = |v: u8| {
            b.add(i).write_volatile(v);
            i += 1;
        };
        put(0x02); // LE Advertising Report
        put(1);
        for &v in r[..9].iter() {
            put(v);
        }
        for &v in r[9..9 + dlen].iter() {
            put(v);
        }
        put(r[40]);
        send(b);
    }
}
