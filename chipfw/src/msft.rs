//! Microsoft-defined HCI extension ("HCI_VS_MSFT_*"), implemented from
//! Microsoft's public specification:
//! https://learn.microsoft.com/windows-hardware/drivers/bluetooth/microsoft-defined-bluetooth-hci-commands-and-events
//!
//! The base opcode is chosen by the vendor and published to Windows through
//! the `VsMsftOpCode` registry value (our INF: 0xFD78). Windows only issues
//! subcommands whose feature bit we report, so features are added here one by
//! one as they become functional.
//!
//! Stage 1:  Read_Supported_Features (mandatory).
//! Stage 2:  BR/EDR RSSI (feature bit 0x01): Read_Absolute_RSSI,
//!           Monitor_Rssi / Cancel_Monitor_Rssi with HCI_VS_MSFT_RSSI_Event
//!           (threshold and periodic events; verified on hardware, build 3005).

use core::cell::UnsafeCell;

use crate::hci::{err, Cmd, Resp};
use crate::rom::{self, Rssi, Timer};

/// Must match `VsMsftOpCode` in driver/bcbtums_rs.inx.
pub const OPCODE: u16 = 0xFD78;

const SUB_READ_SUPPORTED_FEATURES: u8 = 0x00;
const SUB_MONITOR_RSSI: u8 = 0x01;
const SUB_CANCEL_MONITOR_RSSI: u8 = 0x02;
const SUB_READ_ABSOLUTE_RSSI: u8 = 0x06;

const FEATURE_RSSI_BREDR: u64 = 0x01;
/// Report feature bit 0x01 to the host.
const ADVERTISE_RSSI: bool = true;

/// Supported_features bitmap (8 octets).
pub const FEATURES: u64 = if ADVERTISE_RSSI { FEATURE_RSSI_BREDR } else { 0 };

/// Prefix of every Microsoft-defined vendor event we send (0xFF event).
/// Value is ours to choose; "bR" for bcbtums-rs.
pub const EVENT_PREFIX: &[u8] = &[0x62, 0x52];
const MS_EVENT_RSSI: u8 = 0x01;

/// RSSI value meaning "not available" in MSFT return parameters.
const RSSI_UNAVAILABLE: u8 = 127;

const ERR_UNKNOWN_CONNECTION: u8 = 0x02;
const ERR_MEMORY_FULL: u8 = 0x07;
const ERR_COMMAND_DISALLOWED: u8 = 0x0C;

// ---------------------------------------------------------------------------
// RSSI monitors
// ---------------------------------------------------------------------------

const MAX_MONITORS: usize = 4;
/// Sampling tick of the monitor timer: 100 ms (the unit of RSSI_sampling_period).
const SAMPLE_TICKS: u32 = 100_000 / rom::TICK_US;

#[derive(Clone, Copy, PartialEq)]
enum Last {
    None,
    High,
    Low,
}

#[derive(Clone, Copy)]
struct Monitor {
    active: bool,
    handle: u16,
    high: i8,
    low: i8,
    /// RSSI_threshold_low_time_interval in 100 ms samples
    low_samples: u16,
    /// RSSI_sampling_period (x100 ms); 0x00/0xFF = no periodic events
    period: u8,
    last: Last,
    below_for: u16,
    sum: i32,
    count: u8,
}

const IDLE: Monitor = Monitor {
    active: false,
    handle: 0,
    high: 0,
    low: 0,
    low_samples: 0,
    period: 0,
    last: Last::None,
    below_for: 0,
    sum: 0,
    count: 0,
};

struct State {
    mon: [Monitor; MAX_MONITORS],
    timer: Timer,
    timer_ready: bool,
    running: bool,
    samples: u32,
}

struct Shared(UnsafeCell<State>);
unsafe impl Sync for Shared {}

static STATE: Shared = Shared(UnsafeCell::new(State {
    mon: [IDLE; MAX_MONITORS],
    timer: Timer::new(),
    timer_ready: false,
    running: false,
    samples: 0,
}));

/// All access to STATE goes through here, with interrupts (and thereby
/// thread switches between the HCI and the timer thread) off.
fn locked<R>(f: impl FnOnce(&mut State) -> R) -> R {
    rom::with_irqs_off(|| f(unsafe { &mut *STATE.0.get() }))
}

/// Number of 100 ms samples taken so far (exposed by FCF0 for checking the
/// timer tick length against wall-clock time).
pub fn samples() -> u32 {
    locked(|s| s.samples)
}

fn update_timer(s: &mut State) {
    let want = s.mon.iter().any(|m| m.active);
    let t: *mut Timer = &mut s.timer;
    unsafe {
        if want && !s.running {
            if !s.timer_ready {
                rom::timer_init(t, on_sample, 0, SAMPLE_TICKS);
                s.timer_ready = true;
            }
            rom::timer_start(t, SAMPLE_TICKS);
            s.running = true;
        } else if !want && s.running {
            rom::timer_stop(t);
            s.running = false;
        }
    }
}

struct Pending {
    n: usize,
    ev: [(u8, u16, u8); MAX_MONITORS * 2],
}

/// Timer thread, every 100 ms.
extern "C" fn on_sample(_arg: u32) {
    let mut out = Pending { n: 0, ev: [(0, 0, 0); MAX_MONITORS * 2] };
    locked(|s| {
        s.samples = s.samples.wrapping_add(1);
        for m in s.mon.iter_mut().filter(|m| m.active) {
            let handle = m.handle;
            let mut push = |st: u8, rssi: u8| {
                if out.n < out.ev.len() {
                    out.ev[out.n] = (st, handle, rssi);
                    out.n += 1;
                }
            };
            let v = match rom::acl_rssi(m.handle) {
                Rssi::Dbm(v) => v,
                Rssi::NotAvailable => continue,
                Rssi::NoConnection => {
                    // connection gone: report and stop monitoring it
                    push(ERR_UNKNOWN_CONNECTION, RSSI_UNAVAILABLE);
                    m.active = false;
                    continue;
                }
            };
            if v >= m.high {
                m.below_for = 0;
                if m.last != Last::High {
                    m.last = Last::High;
                    push(0, v as u8);
                }
            } else if v <= m.low {
                m.below_for = m.below_for.saturating_add(1);
                if m.below_for >= m.low_samples && m.last != Last::Low {
                    m.last = Last::Low;
                    push(0, v as u8);
                }
            } else {
                m.below_for = 0;
            }
            if m.period != 0 && m.period != 0xFF {
                m.sum += v as i32;
                m.count += 1;
                if m.count >= m.period {
                    let avg = m.sum / m.count as i32;
                    m.sum = 0;
                    m.count = 0;
                    push(0, avg as i8 as u8);
                }
            }
        }
        update_timer(s);
    });
    for &(status, h, rssi) in &out.ev[..out.n] {
        send_rssi_event(status, h, rssi);
    }
}

fn send_rssi_event(status: u8, handle: u16, rssi: u8) {
    let mut p = [0u8; 8];
    let n = EVENT_PREFIX.len();
    p[..n].copy_from_slice(EVENT_PREFIX);
    let h = handle.to_le_bytes();
    let tail = [MS_EVENT_RSSI, status, h[0], h[1], rssi];
    p[n..n + tail.len()].copy_from_slice(&tail);
    rom::send_event(0xFF, &p[..n + tail.len()]);
}

fn monitor_rssi(p: &[u8]) -> u8 {
    // sub, handle(2), high, low, low_time_interval, sampling_period
    if p.len() != 7 {
        return err::INVALID_PARAMS;
    }
    let handle = u16::from_le_bytes([p[1], p[2]]) & 0x0FFF;
    let (high, low, interval, period) = (p[3] as i8, p[4] as i8, p[5], p[6]);
    if interval == 0 || interval > 0x3C || low > high {
        return err::INVALID_PARAMS;
    }
    if let Rssi::NoConnection = rom::acl_rssi(handle) {
        return ERR_UNKNOWN_CONNECTION;
    }
    locked(|s| {
        if s.mon.iter().any(|m| m.active && m.handle == handle) {
            return ERR_COMMAND_DISALLOWED;
        }
        let Some(m) = s.mon.iter_mut().find(|m| !m.active) else {
            return ERR_MEMORY_FULL;
        };
        *m = Monitor {
            active: true,
            handle,
            high,
            low,
            low_samples: interval as u16 * 10,
            period,
            ..IDLE
        };
        update_timer(s);
        0
    })
}

fn cancel_monitor_rssi(p: &[u8]) -> u8 {
    if p.len() != 3 {
        return err::INVALID_PARAMS;
    }
    let handle = u16::from_le_bytes([p[1], p[2]]) & 0x0FFF;
    locked(|s| {
        let Some(m) = s.mon.iter_mut().find(|m| m.active && m.handle == handle) else {
            return ERR_UNKNOWN_CONNECTION;
        };
        m.active = false;
        update_timer(s);
        0
    })
}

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
        SUB_MONITOR_RSSI => resp.complete(monitor_rssi(p), &[sub]),
        SUB_CANCEL_MONITOR_RSSI => resp.complete(cancel_monitor_rssi(p), &[sub]),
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
