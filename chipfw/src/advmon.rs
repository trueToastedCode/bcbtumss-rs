//! LE advertisement monitoring for the Microsoft HCI extension
//! (HCI_VS_MSFT_LE_Monitor_Advertisement v1 / Cancel / Set_Advertisement_
//! Filter_Enable, HCI_VS_MSFT_LE_Monitor_Device_Event), written from
//! Microsoft's public specification. Pure logic, no ROM access: the caller
//! feeds advertising-report records and a 100 ms tick and sends what comes
//! out. Unit-tested on the host (chipfw/tests/advmon_host.rs).
//!
//! Report record = the ROM's 41-byte LE advertising report entry:
//!   [0] event type, [1] address type, [2..8] address, [8] data length,
//!   [9..40] data, [40] RSSI (dBm, signed)

use crate::aes;

pub const REC: usize = 41;
pub const MAX_MONITORS: usize = 30;
pub const MAX_DEVICES: usize = 30;
const PATTERN_BYTES: usize = 64;

pub type Record = [u8; REC];

const EVT_SCAN_RSP: u8 = 0x04;

pub mod status {
    pub const OK: u8 = 0x00;
    pub const UNKNOWN_ID: u8 = 0x02;
    pub const MEMORY_FULL: u8 = 0x07;
    pub const DISALLOWED: u8 = 0x0C;
    pub const INVALID_PARAMS: u8 = 0x12;
}

#[derive(Clone, Copy)]
enum Cond {
    None,
    /// raw list of [len][ad_type][start][pattern(len-2)] entries
    Patterns { count: u8, len: u8, raw: [u8; PATTERN_BYTES] },
    /// UUID in little-endian (as in AD data), 2/4/16 bytes
    Uuid { len: u8, v: [u8; 16] },
    Irk([u8; 16]),
    Addr { kind: u8, a: [u8; 6] },
}

#[derive(Clone, Copy)]
struct Monitor {
    used: bool,
    handle: u8,
    high: i8,
    low: i8,
    /// RSSI_threshold_low_time_interval in 100 ms ticks
    low_ticks: u16,
    /// RSSI_sampling_period: 0 all, 1..=0xFE x100 ms, 0xFF none
    period: u8,
    cond: Cond,
}

#[derive(Clone, Copy)]
struct Device {
    used: bool,
    mon: u8, // index into monitors
    kind: u8,
    addr: [u8; 6],
    below: bool,
    below_ticks: u16,
    unseen_ticks: u16,
    rssi: i8,
    sum: i32,
    cnt: u16,
    elapsed: u8,
    last: Record,
}

const NO_MON: Monitor = Monitor { used: false, handle: 0, high: 0, low: 0, low_ticks: 0, period: 0, cond: Cond::None };
const NO_DEV: Device = Device {
    used: false,
    mon: 0,
    kind: 0,
    addr: [0; 6],
    below: false,
    below_ticks: 0,
    unseen_ticks: 0,
    rssi: 0,
    sum: 0,
    cnt: 0,
    elapsed: 0,
    last: [0; REC],
};

/// Monitor_Device_Event payload: address type, address, handle, state.
#[derive(Clone, Copy)]
pub struct DeviceEvent {
    pub kind: u8,
    pub addr: [u8; 6],
    pub handle: u8,
    pub state: u8,
}

/// Small fixed queue for outputs.
pub struct Queue<T: Copy, const N: usize> {
    pub n: usize,
    pub items: [Option<T>; N],
}

impl<T: Copy, const N: usize> Queue<T, N> {
    pub const fn new() -> Self {
        Queue { n: 0, items: [None; N] }
    }
    fn push(&mut self, v: T) {
        if self.n < N {
            self.items[self.n] = Some(v);
            self.n += 1;
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items[..self.n].iter().filter_map(|x| x.as_ref())
    }
}

pub struct AdvMon {
    mons: [Monitor; MAX_MONITORS],
    devs: [Device; MAX_DEVICES],
    filter: bool,
    next_handle: u8,
    /// statistics: reports seen / passed on to the host
    pub reports_in: u32,
    pub reports_out: u32,
}

fn ad_structures(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut i = 0usize;
    core::iter::from_fn(move || {
        while i < data.len() {
            let l = data[i] as usize;
            if l == 0 {
                return None;
            }
            if i + 1 + l > data.len() {
                return None;
            }
            let t = data[i + 1];
            let v = &data[i + 2..i + 1 + l];
            i += 1 + l;
            return Some((t, v));
        }
        None
    })
}

impl Monitor {
    fn matches(&self, rec: &Record) -> bool {
        let dlen = (rec[8] as usize).min(31);
        let data = &rec[9..9 + dlen];
        let addr: [u8; 6] = [rec[2], rec[3], rec[4], rec[5], rec[6], rec[7]];
        match &self.cond {
            Cond::None => false,
            Cond::Addr { kind, a } => (rec[1] & 1) == (*kind & 1) && addr == *a,
            Cond::Irk(irk) => rec[1] & 1 == 1 && aes::rpa_matches(irk, &addr),
            Cond::Uuid { len, v } => {
                let ul = *len as usize;
                let (t1, t2) = match ul {
                    2 => (0x02, 0x03),
                    4 => (0x04, 0x05),
                    _ => (0x06, 0x07),
                };
                ad_structures(data).any(|(t, d)| (t == t1 || t == t2) && d.chunks_exact(ul).any(|u| u == &v[..ul]))
            }
            Cond::Patterns { count, len, raw } => {
                let mut p = &raw[..*len as usize];
                for _ in 0..*count {
                    if p.len() < 3 {
                        break;
                    }
                    let l = p[0] as usize;
                    if l < 2 || p.len() < 1 + l {
                        break;
                    }
                    let (ty, start, pat) = (p[1], p[2] as usize, &p[3..1 + l]);
                    if ad_structures(data).any(|(t, d)| t == ty && d.len() >= start + pat.len() && &d[start..start + pat.len()] == pat) {
                        return true;
                    }
                    p = &p[1 + l..];
                }
                false
            }
        }
    }
}

impl AdvMon {
    pub const fn new() -> Self {
        AdvMon {
            mons: [NO_MON; MAX_MONITORS],
            devs: [NO_DEV; MAX_DEVICES],
            filter: false,
            next_handle: 0,
            reports_in: 0,
            reports_out: 0,
        }
    }

    pub fn active(&self) -> bool {
        self.mons.iter().any(|m| m.used)
    }

    pub fn filter_enabled(&self) -> bool {
        self.filter
    }

    /// (monitors, tracked devices, of which started)
    pub fn counts(&self) -> (u8, u8) {
        (self.mons.iter().filter(|m| m.used).count() as u8, self.devs.iter().filter(|d| d.used).count() as u8)
    }

    /// Process one report and count it.
    pub fn report(&mut self, rec: &Record, ev: &mut Queue<DeviceEvent, 8>) -> bool {
        self.reports_in = self.reports_in.wrapping_add(1);
        let f = self.on_report(rec, ev);
        if f {
            self.reports_out = self.reports_out.wrapping_add(1);
        }
        f
    }

    /// LE_Monitor_Advertisement v1: `p` = full parameters incl. subcommand.
    /// Returns (status, monitor handle).
    pub fn add(&mut self, p: &[u8]) -> (u8, u8) {
        use status::*;
        if p.len() < 7 {
            return (INVALID_PARAMS, 0);
        }
        let (high, low, interval, period, ctype) = (p[1] as i8, p[2] as i8, p[3], p[4], p[5]);
        let c = &p[6..];
        if !(-127..=20).contains(&high) || !(-127..=20).contains(&low) || interval == 0 || interval > 0x3C {
            return (INVALID_PARAMS, 0);
        }
        let cond = match ctype {
            0x01 => {
                let count = c[0];
                let raw = &c[1..];
                // validate
                let mut q = raw;
                for _ in 0..count {
                    if q.is_empty() || (q[0] as usize) < 2 || q.len() < 1 + q[0] as usize {
                        return (INVALID_PARAMS, 0);
                    }
                    q = &q[1 + q[0] as usize..];
                }
                let used = raw.len() - q.len();
                if count == 0 || used > PATTERN_BYTES {
                    return (if count == 0 { INVALID_PARAMS } else { MEMORY_FULL }, 0);
                }
                let mut buf = [0u8; PATTERN_BYTES];
                buf[..used].copy_from_slice(&raw[..used]);
                Cond::Patterns { count, len: used as u8, raw: buf }
            }
            0x02 => {
                let len = match c[0] {
                    1 => 2,
                    2 => 4,
                    3 => 16,
                    _ => return (INVALID_PARAMS, 0),
                };
                if c.len() < 1 + len {
                    return (INVALID_PARAMS, 0);
                }
                let mut v = [0u8; 16];
                v[..len].copy_from_slice(&c[1..1 + len]);
                Cond::Uuid { len: len as u8, v }
            }
            0x03 => {
                if c.len() < 16 {
                    return (INVALID_PARAMS, 0);
                }
                let mut k = [0u8; 16];
                k.copy_from_slice(&c[..16]);
                Cond::Irk(k)
            }
            0x04 => {
                if c.len() < 7 || c[0] > 1 {
                    return (INVALID_PARAMS, 0);
                }
                let mut a = [0u8; 6];
                a.copy_from_slice(&c[1..7]);
                Cond::Addr { kind: c[0], a }
            }
            _ => return (INVALID_PARAMS, 0),
        };
        let Some(slot) = self.mons.iter().position(|m| !m.used) else {
            return (MEMORY_FULL, 0);
        };
        // pick a handle not in use
        let mut h = self.next_handle;
        while self.mons.iter().any(|m| m.used && m.handle == h) {
            h = h.wrapping_add(1);
        }
        self.next_handle = h.wrapping_add(1);
        self.mons[slot] = Monitor { used: true, handle: h, high, low, low_ticks: interval as u16 * 10, period, cond };
        (OK, h)
    }

    pub fn cancel(&mut self, handle: u8) -> u8 {
        let Some(i) = self.mons.iter().position(|m| m.used && m.handle == handle) else {
            return status::UNKNOWN_ID;
        };
        self.mons[i].used = false;
        for d in self.devs.iter_mut().filter(|d| d.used && d.mon as usize == i) {
            d.used = false;
        }
        status::OK
    }

    pub fn set_filter(&mut self, enable: u8) -> u8 {
        if enable > 1 {
            return status::INVALID_PARAMS;
        }
        if (enable == 1) == self.filter {
            return status::DISALLOWED;
        }
        self.filter = enable == 1;
        status::OK
    }

    fn find_dev(&self, mon: usize, kind: u8, addr: &[u8; 6]) -> Option<usize> {
        self.devs
            .iter()
            .position(|d| d.used && d.mon as usize == mon && d.kind & 1 == kind & 1 && d.addr == *addr)
    }

    /// Process one advertising report. Returns whether the ROM should still
    /// forward it to the host.
    pub fn on_report(&mut self, rec: &Record, ev: &mut Queue<DeviceEvent, 8>) -> bool {
        let rssi = rec[40] as i8;
        let kind = rec[1];
        let addr: [u8; 6] = [rec[2], rec[3], rec[4], rec[5], rec[6], rec[7]];
        let mut forward = false;
        if rec[0] == EVT_SCAN_RSP {
            // scan response of a device being monitored (data rarely matches)
            for d in self.devs.iter_mut().filter(|d| d.used && d.kind & 1 == kind & 1 && d.addr == addr) {
                d.unseen_ticks = 0;
                if self.mons[d.mon as usize].period == 0 {
                    forward = true;
                }
            }
            return !self.filter || forward;
        }
        for mi in 0..MAX_MONITORS {
            let m = self.mons[mi];
            if !m.used || !m.matches(rec) {
                continue;
            }
            let di = match self.find_dev(mi, kind, &addr) {
                Some(di) => di,
                None => {
                    if rssi < m.high {
                        continue; // not (yet) monitored
                    }
                    let di = match self.devs.iter().position(|d| !d.used) {
                        Some(di) => di,
                        None => {
                            // full: replace the weakest device if this one is stronger
                            let (wi, w) = self.devs.iter().enumerate().min_by_key(|(_, d)| d.rssi).unwrap();
                            if w.rssi >= rssi {
                                continue;
                            }
                            ev.push(DeviceEvent { kind: w.kind, addr: w.addr, handle: self.mons[w.mon as usize].handle, state: 0 });
                            wi
                        }
                    };
                    self.devs[di] = Device { used: true, mon: mi as u8, kind, addr, ..NO_DEV };
                    ev.push(DeviceEvent { kind, addr, handle: m.handle, state: 1 });
                    di
                }
            };
            let d = &mut self.devs[di];
            d.unseen_ticks = 0;
            d.rssi = rssi;
            d.below = rssi <= m.low;
            if !d.below {
                d.below_ticks = 0;
            }
            match m.period {
                0 => forward = true,
                0xFF => {}
                _ => {
                    d.sum += rssi as i32;
                    d.cnt += 1;
                    d.last = *rec;
                }
            }
        }
        !self.filter || forward
    }

    /// Every 100 ms. Ends monitoring of devices that stayed weak or silent
    /// for the low interval; emits averaged reports for sampled monitors.
    pub fn on_tick(&mut self, ev: &mut Queue<DeviceEvent, 8>, rep: &mut Queue<Record, 4>) {
        for d in self.devs.iter_mut().filter(|d| d.used) {
            let m = &self.mons[d.mon as usize];
            d.unseen_ticks = d.unseen_ticks.saturating_add(1);
            if d.below {
                d.below_ticks = d.below_ticks.saturating_add(1);
            }
            if d.below_ticks >= m.low_ticks || d.unseen_ticks >= m.low_ticks {
                d.used = false;
                ev.push(DeviceEvent { kind: d.kind, addr: d.addr, handle: m.handle, state: 0 });
                continue;
            }
            if m.period != 0 && m.period != 0xFF {
                d.elapsed += 1;
                if d.elapsed >= m.period {
                    d.elapsed = 0;
                    if d.cnt > 0 {
                        if self.filter {
                            let mut r = d.last;
                            r[40] = (d.sum / d.cnt as i32) as i8 as u8;
                            rep.push(r);
                        }
                        d.sum = 0;
                        d.cnt = 0;
                    }
                }
            }
        }
    }
}
