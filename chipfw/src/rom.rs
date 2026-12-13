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
