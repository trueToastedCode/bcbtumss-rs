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
//! Stage 3a: the same monitors for LE connections (feature bit 0x02).
//! Stage 3b: LE advertisement monitoring and filtering (bits 0x04/0x08):
//!           LE_Monitor_Advertisement v1, Cancel, Set_Advertisement_Filter_
//!           Enable, LE_Monitor_Device_Event (logic in advmon.rs; advertising
//!           reports are intercepted before the ROM builds the HCI event).

use core::cell::UnsafeCell;

use crate::advmon::{self, AdvMon, DeviceEvent, Queue, Record};
use crate::hci::{err, Cmd, Resp};
use crate::rom::{self, Rssi, Timer};

/// Must match `VsMsftOpCode` in driver/bcbtums_rs.inx.
pub const OPCODE: u16 = 0xFD78;

const SUB_READ_SUPPORTED_FEATURES: u8 = 0x00;
const SUB_MONITOR_RSSI: u8 = 0x01;
const SUB_CANCEL_MONITOR_RSSI: u8 = 0x02;
const SUB_LE_MONITOR_ADV: u8 = 0x03;
const SUB_LE_CANCEL_MONITOR_ADV: u8 = 0x04;
const SUB_LE_SET_ADV_FILTER_ENABLE: u8 = 0x05;
const SUB_READ_ABSOLUTE_RSSI: u8 = 0x06;

const FEATURE_RSSI_BREDR: u64 = 0x01;
const FEATURE_RSSI_LE: u64 = 0x02;
const FEATURE_RSSI_LE_ADV: u64 = 0x04;
const FEATURE_LE_ADV_MONITOR: u64 = 0x08;

/// Supported_features bitmap (8 octets). Same set as Broadcom's 1780 patch.
pub const FEATURES: u64 = FEATURE_RSSI_BREDR | FEATURE_RSSI_LE | FEATURE_RSSI_LE_ADV | FEATURE_LE_ADV_MONITOR;

/// Prefix of every Microsoft-defined vendor event we send (0xFF event).
/// Value is ours to choose; "bR" for bcbtums-rs.
pub const EVENT_PREFIX: &[u8] = &[0x62, 0x52];
const MS_EVENT_RSSI: u8 = 0x01;
const MS_EVENT_LE_MONITOR_DEVICE: u8 = 0x02;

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

/// Something to send to the host once we are back on the caller's stack.
#[derive(Clone, Copy)]
enum Msg {
    Rssi { status: u8, handle: u16, rssi: u8 },
    Device(DeviceEvent),
    Report(Record),
}

const OUTBOX: usize = 16;

struct Outbox {
    head: usize,
    len: usize,
    items: [Option<Msg>; OUTBOX],
}

impl Outbox {
    fn push(&mut self, m: Msg) {
        if self.len < OUTBOX {
            self.items[(self.head + self.len) % OUTBOX] = Some(m);
            self.len += 1;
        }
    }
    fn pop(&mut self) -> Option<Msg> {
        if self.len == 0 {
            return None;
        }
        let m = self.items[self.head].take();
        self.head = (self.head + 1) % OUTBOX;
        self.len -= 1;
        m
    }
}

struct State {
    mon: [Monitor; MAX_MONITORS],
    timer: Timer,
    timer_ready: bool,
    running: bool,
    samples: u32,
    adv: AdvMon,
    dev_q: Queue<DeviceEvent, 8>,
    rep_q: Queue<Record, 4>,
    out: Outbox,
}

struct Shared(UnsafeCell<State>);
unsafe impl Sync for Shared {}

static STATE: Shared = Shared(UnsafeCell::new(State {
    mon: [IDLE; MAX_MONITORS],
    timer: Timer::new(),
    timer_ready: false,
    running: false,
    samples: 0,
    adv: AdvMon::new(),
    dev_q: Queue::new(),
    rep_q: Queue::new(),
    out: Outbox { head: 0, len: 0, items: [None; OUTBOX] },
}));

/// All access to STATE goes through here, with interrupts (and thereby
/// thread switches between the HCI, link-layer and timer threads) off.
fn locked<R>(f: impl FnOnce(&mut State) -> R) -> R {
    rom::with_irqs_off(|| f(unsafe { &mut *STATE.0.get() }))
}

/// Run `body(arg)` with IRQs off on the private stack (see stack.rs), then
/// send whatever it queued from the caller's stack.
fn run_private(arg: u32, body: extern "C" fn(u32)) {
    rom::with_irqs_off(|| unsafe { crate::stack::run(arg, body) });
    drain();
}

/// Send queued messages, one at a time (pop under the lock, send outside).
fn drain() {
    while let Some(m) = locked(|s| s.out.pop()) {
        match m {
            Msg::Rssi { status, handle, rssi } => send_rssi_event(status, handle, rssi),
            Msg::Device(e) => send_device_event(&e),
            Msg::Report(r) => rom::send_le_adv_report(&r),
        }
    }
}

/// Move the advertisement monitor's outputs into the outbox.
fn collect_adv(s: &mut State) {
    for e in s.dev_q.iter() {
        s.out.push(Msg::Device(*e));
    }
    for r in s.rep_q.iter() {
        s.out.push(Msg::Report(*r));
    }
    s.dev_q = Queue::new();
    s.rep_q = Queue::new();
}

/// Number of 100 ms samples taken so far (exposed by FCF0 for checking the
/// timer tick length against wall-clock time).
pub fn samples() -> u32 {
    locked(|s| s.samples)
}

/// 0xFCF1 data: filter enabled, monitors, tracked devices, reports seen
/// (LE32), reports passed on (LE32). Only counts while monitors/filter are
/// active (otherwise the batch is not inspected).
pub fn adv_stats() -> [u8; 11] {
    locked(|s| {
        let (m, d) = s.adv.counts();
        let mut r = [0u8; 11];
        r[0] = s.adv.filter_enabled() as u8;
        r[1] = m;
        r[2] = d;
        r[3..7].copy_from_slice(&s.adv.reports_in.to_le_bytes());
        r[7..11].copy_from_slice(&s.adv.reports_out.to_le_bytes());
        r
    })
}

fn update_timer(s: &mut State) {
    let want = s.mon.iter().any(|m| m.active) || s.adv.active();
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

/// Timer thread (300-byte stack!), every 100 ms: move to our own timer
/// stack right away.
extern "C" fn on_sample(arg: u32) {
    unsafe { crate::stack::run_timer(arg, on_sample_big_stack) };
}

extern "C" fn on_sample_big_stack(_arg: u32) {
    run_private(0, sample_body);
}

/// Private stack, IRQs off.
extern "C" fn sample_body(_arg: u32) {
    let s = unsafe { &mut *STATE.0.get() };
    s.samples = s.samples.wrapping_add(1);
    s.adv.on_tick(&mut s.dev_q, &mut s.rep_q);
    for m in s.mon.iter_mut().filter(|m| m.active) {
        let handle = m.handle;
        let out = &mut s.out;
        let mut push = |status: u8, rssi: u8| out.push(Msg::Rssi { status, handle, rssi });
        let v = match rom::conn_rssi(m.handle).0 {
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
    collect_adv(s);
    update_timer(s);
}

fn send_device_event(e: &DeviceEvent) {
    let mut p = [0u8; 16];
    let n = EVENT_PREFIX.len();
    p[..n].copy_from_slice(EVENT_PREFIX);
    p[n] = MS_EVENT_LE_MONITOR_DEVICE;
    p[n + 1] = e.kind;
    p[n + 2..n + 8].copy_from_slice(&e.addr);
    p[n + 8] = e.handle;
    p[n + 9] = e.state;
    rom::send_event(0xFF, &p[..n + 10]);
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

/// Advertising-report batch about to be turned into an HCI LE Advertising
/// Report event by ROM 0x46E80: `[0]` count, `[3..7]` (unaligned) pointer to
/// `count` 41-byte records. Runs every record through the monitors, drops
/// the ones the host must not see and compacts the batch.
pub fn filter_adv_batch(batch: *mut u8) {
    // cheap check first: nothing configured -> ROM behaviour
    if !locked(|s| s.adv.active() || s.adv.filter_enabled()) {
        return;
    }
    run_private(batch as u32, filter_body);
}

/// Private stack, IRQs off.
extern "C" fn filter_body(batch: u32) {
    let s = unsafe { &mut *STATE.0.get() };
    let batch = batch as *mut u8;
    unsafe {
        let n = batch.read_volatile() as usize;
        let recs = (batch.add(3) as *const u32).read_unaligned() as *mut u8;
        if recs.is_null() {
            return;
        }
        let mut kept = 0usize;
        for i in 0..n {
            let src = recs.add(i * advmon::REC);
            let rec = &*(src as *const Record);
            if s.adv.report(rec, &mut s.dev_q) {
                if kept != i {
                    core::ptr::copy(src, recs.add(kept * advmon::REC), advmon::REC);
                }
                kept += 1;
            }
        }
        batch.write_volatile(kept as u8);
    }
    collect_adv(s);
    update_timer(s);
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
    let (r, le) = rom::conn_rssi(handle);
    if let Rssi::NoConnection = r {
        return ERR_UNKNOWN_CONNECTION;
    }
    // LE thresholds are limited to -127..=20 dBm
    if le && (high > 20 || low < -127) {
        return err::INVALID_PARAMS;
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
        SUB_LE_MONITOR_ADV => {
            let (st, h) = locked(|s| {
                let r = s.adv.add(p);
                update_timer(s);
                r
            });
            if st == 0 {
                resp.complete(0, &[sub, h]);
            } else {
                resp.complete(st, &[sub]);
            }
        }
        SUB_LE_CANCEL_MONITOR_ADV => {
            let st = if p.len() != 2 {
                err::INVALID_PARAMS
            } else {
                locked(|s| {
                    let r = s.adv.cancel(p[1]);
                    update_timer(s);
                    r
                })
            };
            resp.complete(st, &[sub]);
        }
        SUB_LE_SET_ADV_FILTER_ENABLE => {
            let st = if p.len() != 2 { err::INVALID_PARAMS } else { locked(|s| s.adv.set_filter(p[1])) };
            resp.complete(st, &[sub]);
        }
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
