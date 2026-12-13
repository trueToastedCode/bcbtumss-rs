//! `bcmtool live ...`: HCI commands through the bcbtums_rs driver's
//! development tap (`\\.\bcbtums_rs`) while Windows Bluetooth is running.
//! Needs an elevated prompt.

use std::fs::OpenOptions;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;

const IOCTL_BCBTUMS_HCI_COMMAND: u32 = 0x0022_2000;
const IOCTL_BCBTUMS_READ_EVENTS: u32 = 0x0022_2004;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn DeviceIoControl(
        h: *mut core::ffi::c_void,
        code: u32,
        inb: *const u8,
        inl: u32,
        outb: *mut u8,
        outl: u32,
        ret: *mut u32,
        ov: *mut core::ffi::c_void,
    ) -> i32;
}

#[repr(C)]
struct SearchParams {
    size: u32,
    ret_authenticated: i32,
    ret_remembered: i32,
    ret_unknown: i32,
    ret_connected: i32,
    issue_inquiry: i32,
    timeout_multiplier: u8, // x 1.28 s
    radio: *mut core::ffi::c_void,
}

#[link(name = "bthprops")]
unsafe extern "system" {
    fn BluetoothFindFirstDevice(p: *const SearchParams, info: *mut u8) -> *mut core::ffi::c_void;
    fn BluetoothFindDeviceClose(h: *mut core::ffi::c_void) -> i32;
}

/// Keep the adapter in D0 for a while by running a classic inquiry through
/// the Windows Bluetooth stack (BTHUSB idles the radio otherwise).
fn start_inquiry(seconds: u8) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let p = SearchParams {
            size: size_of::<SearchParams>() as u32,
            ret_authenticated: 0,
            ret_remembered: 0,
            ret_unknown: 1,
            ret_connected: 0,
            issue_inquiry: 1,
            timeout_multiplier: ((seconds as u32 * 100 / 128).max(1)) as u8,
            radio: core::ptr::null_mut(),
        };
        let mut info = vec![0u8; 560];
        info[..4].copy_from_slice(&560u32.to_le_bytes());
        unsafe {
            let h = BluetoothFindFirstDevice(&p, info.as_mut_ptr());
            if !h.is_null() {
                BluetoothFindDeviceClose(h);
            }
        }
    })
}

pub struct Tap(std::fs::File);

impl Tap {
    pub fn open() -> Result<Self, String> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(r"\\.\bcbtums_rs")
            .map(Tap)
            .map_err(|e| format!(r"\\.\bcbtums_rs: {e} (driver >= 0.1.4 loaded? elevated prompt?)"))
    }

    /// Send `cmd` (full HCI command incl. header), return the answering event.
    pub fn command(&self, cmd: &[u8]) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; 258];
        let mut n = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.0.as_raw_handle() as _,
                IOCTL_BCBTUMS_HCI_COMMAND,
                cmd.as_ptr(),
                cmd.len() as u32,
                out.as_mut_ptr(),
                out.len() as u32,
                &mut n,
                core::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let e = std::io::Error::last_os_error();
            // STATUS_DEVICE_POWERED_OFF -> ERROR_NOT_READY (21)
            let hint = match e.raw_os_error() {
                Some(21) => " (adapter idle/selectively suspended or not started: connect a device or run `bcmtool live wake ...`)",
                Some(170) => " (another live request is running)",
                _ => "",
            };
            return Err(format!("DeviceIoControl: {e}{hint}"));
        }
        out.truncate(n as usize);
        Ok(out)
    }

    /// Captured MSFT vendor events since the last call, split into events.
    pub fn events(&self) -> Result<Vec<Vec<u8>>, String> {
        let mut out = vec![0u8; 4096];
        let mut n = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.0.as_raw_handle() as _,
                IOCTL_BCBTUMS_READ_EVENTS,
                core::ptr::null(),
                0,
                out.as_mut_ptr(),
                out.len() as u32,
                &mut n,
                core::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(format!("DeviceIoControl: {}", std::io::Error::last_os_error()));
        }
        // entries: [0x01][command] / [0x04][event]
        let mut v = Vec::new();
        let mut d = &out[..n as usize];
        while d.len() >= 3 {
            let l = match d[0] {
                0x01 if d.len() >= 4 => 1 + 3 + d[3] as usize,
                _ => 1 + 2 + d[2] as usize,
            }
            .min(d.len());
            v.push(d[..l].to_vec());
            d = &d[l..];
        }
        Ok(v)
    }

    /// Return parameters of a Command Complete (status first).
    pub fn complete(&self, cmd: &[u8]) -> Result<Vec<u8>, String> {
        let ev = self.command(cmd)?;
        match ev.first() {
            Some(0x0E) if ev.len() >= 6 => Ok(ev[5..].to_vec()),
            _ => Err(format!("unexpected event {}", crate::hex(&ev))),
        }
    }
}

/// Live ACL handles: HCI_Read_RSSI succeeds only for existing connections.
pub fn connections(t: &Tap) -> Result<Vec<u16>, String> {
    let mut v = Vec::new();
    for h in 0u16..0x100 {
        let r = t.complete(&[0x05, 0x14, 0x02, h as u8, (h >> 8) as u8])?;
        if r.first() == Some(&0) {
            v.push(h);
        }
    }
    Ok(v)
}

pub fn run(args: &[&str]) -> Result<(), String> {
    if args.first() == Some(&"wake") {
        // live wake <cmd...>: run <cmd> while an inquiry keeps the radio awake
        let inq = start_inquiry(8);
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let r = run(&args[1..]);
        let _ = inq.join();
        return r;
    }
    let t = Tap::open()?;
    match args.first().copied() {
        Some("conns") => {
            for h in connections(&t)? {
                let rel = t.complete(&[0x05, 0x14, 0x02, h as u8, (h >> 8) as u8])?;
                println!("handle {h:#05x}  Read_RSSI (relative) {}", rel.get(3).map(|&b| b as i8).unwrap_or(0));
            }
            Ok(())
        }
        Some("rssi") => {
            let hs = match args.get(1) {
                Some(s) => vec![crate::num(s)? as u16],
                None => connections(&t)?,
            };
            if hs.is_empty() {
                return Err("no connections".into());
            }
            for h in hs {
                let rel = t.complete(&[0x05, 0x14, 0x02, h as u8, (h >> 8) as u8])?;
                let abs = t.complete(&[0x78, 0xFD, 0x03, 0x06, h as u8, (h >> 8) as u8])?;
                println!(
                    "handle {h:#05x}  relative {:>4} dB (status {:02X})   MSFT Read_Absolute_RSSI {:>4} dBm (status {:02X}, raw {})",
                    rel.get(3).map(|&b| b as i8).unwrap_or(0),
                    rel[0],
                    abs.get(4).map(|&b| b as i8).unwrap_or(0),
                    abs[0],
                    crate::hex(&abs)
                );
            }
            Ok(())
        }
        Some("events") => {
            for e in t.events()? {
                println!("{}", describe(&e));
            }
            Ok(())
        }
        Some("monitor") => {
            // monitor <handle> <high dBm> <low dBm> <low secs> <period x100ms> [run secs]
            let n = |i: usize| -> Result<i64, String> {
                let s = args.get(i).ok_or("monitor <handle> <high> <low> <low_secs> <period> [secs]")?;
                if let Some(neg) = s.strip_prefix('-') { Ok(-(crate::num(neg)? as i64)) } else { Ok(crate::num(s)? as i64) }
            };
            let h = n(1)? as u16;
            let (hi, lo, iv, per) = (n(2)? as i8 as u8, n(3)? as i8 as u8, n(4)? as u8, n(5)? as u8);
            let secs = n(6).unwrap_or(10) as u64;
            let _ = t.events()?;
            let r = t.complete(&[0x78, 0xFD, 0x07, 0x01, h as u8, (h >> 8) as u8, hi, lo, iv, per])?;
            println!("Monitor_Rssi -> {}", crate::hex(&r));
            let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            while std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(250));
                for e in t.events()? {
                    println!("{:>8.2}s  {}", secs as f64 - (end - std::time::Instant::now()).as_secs_f64(), describe(&e));
                }
            }
            let r = t.complete(&[0x78, 0xFD, 0x03, 0x02, h as u8, (h >> 8) as u8])?;
            println!("Cancel_Monitor_Rssi -> {}", crate::hex(&r));
            Ok(())
        }
        Some(hexcmd) => {
            let ev = t.command(&crate::bytes(hexcmd)?)?;
            println!("{}", crate::hex(&ev));
            Ok(())
        }
        None => Err("live: [wake] conns | rssi [handle] | events | monitor ... | <hex command>".into()),
    }
}

/// Pretty-print a captured entry ([0x01] command / [0x04] event).
fn describe(x: &[u8]) -> String {
    let (kind, e) = (x[0], &x[1..]);
    if kind == 0x01 {
        let sub = e.get(3).copied().unwrap_or(0xFF);
        let name = match sub {
            0 => "Read_Supported_Features",
            1 => "Monitor_Rssi",
            2 => "Cancel_Monitor_Rssi",
            3 => "LE_Monitor_Advertisement",
            4 => "LE_Cancel_Monitor_Advertisement",
            5 => "LE_Set_Advertisement_Filter_Enable",
            6 => "Read_Absolute_RSSI",
            _ => "?",
        };
        return format!("host -> {name:<34} {}", crate::hex(e));
    }
    if e.first() == Some(&0x0E) {
        return format!("ctrl -> Command Complete              {}", crate::hex(e));
    }
    if e.len() >= 9 && e[4] == 0x01 {
        let h = u16::from_le_bytes([e[6], e[7]]);
        return format!("ctrl -> RSSI_Event status {:02X} handle {h:#05x} rssi {} dBm   [{}]", e[5], e[8] as i8, crate::hex(e));
    }
    if e.len() >= 14 && e[4] == 0x02 {
        return format!(
            "ctrl -> LE_Monitor_Device_Event handle {} state {} addr {:02X}{:02X}{:02X}{:02X}{:02X}{:02X} type {}",
            e[12], e[13], e[11], e[10], e[9], e[8], e[7], e[6], e[5]
        );
    }
    format!("ctrl -> {}", crate::hex(e))
}
