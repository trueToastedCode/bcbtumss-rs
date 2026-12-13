//! Microsoft-defined HCI extension ("HCI_VS_MSFT_*"), implemented from
//! Microsoft's public specification:
//! https://learn.microsoft.com/windows-hardware/drivers/bluetooth/microsoft-defined-bluetooth-hci-commands-and-events
//!
//! The base opcode is chosen by the vendor and published to Windows through
//! the `VsMsftOpCode` registry value (our INF: 0xFD78). Windows only issues
//! subcommands whose feature bit we report, so features are added here one by
//! one as they become functional.
//!
//! Stage 1:  Read_Supported_Features (mandatory), no optional features.
//! Stage 2a: Read_Absolute_RSSI implemented (not advertised yet: feature
//!           bit 0x01 also requires Monitor_Rssi + RSSI events).

use crate::hci::{err, Cmd, Resp};
use crate::rom::{self, Rssi};

/// Must match `VsMsftOpCode` in driver/bcbtums_rs.inx.
pub const OPCODE: u16 = 0xFD78;

const SUB_READ_SUPPORTED_FEATURES: u8 = 0x00;
const SUB_READ_ABSOLUTE_RSSI: u8 = 0x06;

/// Supported_features bitmap (8 octets). Nothing optional yet.
pub const FEATURES: u64 = 0;

/// Prefix of every Microsoft-defined vendor event we will send (0xFF event).
/// Value is ours to choose; "bR" for bcbtums-rs.
pub const EVENT_PREFIX: &[u8] = &[0x62, 0x52];

/// RSSI value meaning "not available" in MSFT return parameters.
const RSSI_UNAVAILABLE: u8 = 127;

const ERR_UNKNOWN_CONNECTION: u8 = 0x02;
const ERR_COMMAND_DISALLOWED: u8 = 0x0C;

pub unsafe extern "C" fn handle(resp: *mut u8, cmd: *const u8) {
    let (mut resp, cmd) = unsafe { (Resp::new(resp), Cmd::new(cmd)) };
    let p = cmd.params();
    let Some(&sub) = p.first() else {
        resp.complete(err::INVALID_PARAMS, &[]);
        return;
    };
    match sub {
        SUB_READ_SUPPORTED_FEATURES => {
            let mut r = [0u8; 1 + 8 + 1 + 2];
            r[0] = sub;
            r[1..9].copy_from_slice(&FEATURES.to_le_bytes());
            r[9] = EVENT_PREFIX.len() as u8;
            r[10..10 + EVENT_PREFIX.len()].copy_from_slice(EVENT_PREFIX);
            resp.complete(0, &r[..10 + EVENT_PREFIX.len()]);
        }
        SUB_READ_ABSOLUTE_RSSI => {
            // params: sub, Connection_Handle (2)
            // return: Status, sub, Connection_Handle (2), RSSI (1)
            if p.len() != 3 {
                resp.complete(err::INVALID_PARAMS, &[sub]);
                return;
            }
            let h = u16::from_le_bytes([p[1], p[2]]);
            let (status, rssi) = match rom::acl_rssi(h) {
                Rssi::Dbm(v) => (0, v as u8),
                Rssi::NoConnection => (ERR_UNKNOWN_CONNECTION, RSSI_UNAVAILABLE),
                Rssi::NotAvailable => (ERR_COMMAND_DISALLOWED, RSSI_UNAVAILABLE),
            };
            resp.complete(status, &[sub, p[1], p[2], rssi]);
        }
        // Not advertised -> Windows won't send them; answer per HCI rules.
        _ => resp.complete(err::UNKNOWN_COMMAND, &[sub]),
    }
}
