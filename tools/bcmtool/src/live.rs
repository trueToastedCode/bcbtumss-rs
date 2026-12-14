//! `bcmtool live ...`: HCI commands through the bcbtums_rs driver's
//! development tap (`\\.\bcbtums_rs`) while Windows Bluetooth is running.
//! Needs an elevated prompt.

use std::fs::OpenOptions;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;

const IOCTL_BCBTUMS_HCI_COMMAND: u32 = 0x0022_2000;
const IOCTL_BCBTUMS_READ_EVENTS: u32 = 0x0022_2004;
const IOCTL_BCBTUMS_SET_LOG_ALL: u32 = 0x0022_2008;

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
        let mut out = vec![0u8; 65536];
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
        // entries: [kind][t: u32 ms][command (kind 1) | event (kind 4)]
        // returned as [kind][payload]; timestamps via events_timed()
        Ok(split_log(&out[..n as usize]).into_iter().map(|(_, e)| e).collect())
    }

    /// Like `events`, with the driver's timestamp (ms since boot).
    pub fn events_timed(&self) -> Result<Vec<(u32, Vec<u8>)>, String> {
        let mut out = vec![0u8; 65536];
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
        Ok(split_log(&out[..n as usize]))
    }

    pub fn set_log_all(&self, on: bool) -> Result<(), String> {
        let b = [on as u8];
        let mut n = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.0.as_raw_handle() as _,
                IOCTL_BCBTUMS_SET_LOG_ALL,
                b.as_ptr(),
                1,
                core::ptr::null_mut(),
                0,
                &mut n,
                core::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(format!("DeviceIoControl: {}", std::io::Error::last_os_error()));
        }
        Ok(())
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
        Some("record") => {
            let file = args.get(1).ok_or("record <file> <secs>")?;
            let secs = args.get(2).map(|s| crate::num(s)).transpose()?.unwrap_or(60) as u64;
            record(&t, file, secs)
        }
        Some("fixes") => {
            // chipfw 0xFCF2: how often each re-implemented ROM fix ran
            const NAMES: [&str; 9] = [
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
            let r = t.complete(&[0xF2, 0xFC, 0x00])?;
            if r.first() != Some(&0) {
                return Err(format!("FCF2 status {:02X} (firmware older than 3016?)", r.first().copied().unwrap_or(0xFF)));
            }
            for (i, n) in NAMES.iter().enumerate() {
                if let Some(b) = r.get(1 + i * 2..3 + i * 2) {
                    println!("{n:<18} {}", u16::from_le_bytes([b[0], b[1]]));
                }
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
        None => Err("live: [wake] conns | rssi [handle] | events | record <file> <secs> | monitor ... | <hex command>".into()),
    }
}

fn split_log(mut d: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let mut v = Vec::new();
    while d.len() >= 7 {
        let t = u32::from_le_bytes([d[1], d[2], d[3], d[4]]);
        let l = match d[0] {
            0x01 if d.len() >= 8 => 5 + 3 + d[7] as usize,
            _ => 5 + 2 + d[6] as usize,
        }
        .min(d.len());
        let mut e = vec![d[0]];
        e.extend_from_slice(&d[5..l]);
        v.push((t, e));
        d = &d[l..];
    }
    v
}

/// `live record <file> <secs>`: log every HCI command/event (except
/// Number_Of_Completed_Packets) with timestamps into a text file.
fn record(t: &Tap, file: &str, secs: u64) -> Result<(), String> {
    use std::io::Write;
    let mut f = std::fs::File::create(file).map_err(|e| format!("{file}: {e}"))?;
    let _ = t.events_timed()?;
    t.set_log_all(true)?;
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let mut t0: Option<u32> = None;
    let mut lines = 0;
    let r = (|| -> Result<(), String> {
        while std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(200));
            for (ts, e) in t.events_timed()? {
                if e[0] == 0x04 && e.get(1) == Some(&0x13) {
                    continue;
                }
                let base = *t0.get_or_insert(ts);
                writeln!(f, "{:>8.3}  {}", (ts.wrapping_sub(base)) as f64 / 1000.0, decode(&e)).map_err(|e| e.to_string())?;
                lines += 1;
            }
        }
        Ok(())
    })();
    t.set_log_all(false)?;
    r?;
    println!("{lines} HCI lines written to {file}");
    Ok(())
}

fn op_name(op: u16) -> &'static str {
    match op {
        0x0401 => "Inquiry",
        0x0402 => "Inquiry_Cancel",
        0x0405 => "Create_Connection",
        0x0406 => "Disconnect",
        0x0409 => "Accept_Connection_Request",
        0x040B => "Link_Key_Request_Reply",
        0x040C => "Link_Key_Request_Negative_Reply",
        0x0411 => "Authentication_Requested",
        0x0413 => "Set_Connection_Encryption",
        0x0419 => "Remote_Name_Request",
        0x041B => "Read_Remote_Supported_Features",
        0x041C => "Read_Remote_Extended_Features",
        0x041D => "Read_Remote_Version_Information",
        0x0428 => "Setup_Synchronous_Connection",
        0x0429 => "Accept_Synchronous_Connection_Request",
        0x042B => "IO_Capability_Request_Reply",
        0x042C => "User_Confirmation_Request_Reply",
        0x0803 => "Sniff_Mode",
        0x0804 => "Exit_Sniff_Mode",
        0x0807 => "QoS_Setup",
        0x0809 => "Role_Discovery",
        0x080B => "Switch_Role",
        0x080D => "Write_Link_Policy_Settings",
        0x080F => "Write_Default_Link_Policy_Settings",
        0x0811 => "Sniff_Subrating",
        0x0C01 => "Set_Event_Mask",
        0x0C03 => "Reset",
        0x0C05 => "Set_Event_Filter",
        0x0C08 => "Flush",
        0x0C1A => "Write_Scan_Enable",
        0x0C1C => "Write_Page_Scan_Activity",
        0x0C1E => "Write_Inquiry_Scan_Activity",
        0x0C24 => "Write_Class_Of_Device",
        0x0C28 => "Write_Automatic_Flush_Timeout",
        0x0C37 => "Write_Link_Supervision_Timeout",
        0x0C52 => "Write_Extended_Inquiry_Response",
        0x0C6D => "Write_LE_Host_Supported",
        0x1001 => "Read_Local_Version",
        0x1002 => "Read_Local_Supported_Commands",
        0x1003 => "Read_Local_Supported_Features",
        0x1005 => "Read_Buffer_Size",
        0x1009 => "Read_BD_ADDR",
        0x1405 => "Read_RSSI",
        0x2001 => "LE_Set_Event_Mask",
        0x200B => "LE_Set_Scan_Parameters",
        0x200C => "LE_Set_Scan_Enable",
        0xFD78 => "MSFT",
        _ => "",
    }
}

fn event_name(c: u8) -> &'static str {
    match c {
        0x01 => "Inquiry_Complete",
        0x02 => "Inquiry_Result",
        0x03 => "Connection_Complete",
        0x04 => "Connection_Request",
        0x05 => "Disconnection_Complete",
        0x06 => "Authentication_Complete",
        0x07 => "Remote_Name_Request_Complete",
        0x08 => "Encryption_Change",
        0x0B => "Read_Remote_Supported_Features_Complete",
        0x0C => "Read_Remote_Version_Complete",
        0x0D => "QoS_Setup_Complete",
        0x0E => "Command_Complete",
        0x0F => "Command_Status",
        0x10 => "Hardware_Error",
        0x12 => "Role_Change",
        0x14 => "Mode_Change",
        0x17 => "Link_Key_Request",
        0x18 => "Link_Key_Notification",
        0x1B => "Max_Slots_Change",
        0x22 => "Inquiry_Result_With_RSSI",
        0x23 => "Read_Remote_Extended_Features_Complete",
        0x2C => "Synchronous_Connection_Complete",
        0x2D => "Synchronous_Connection_Changed",
        0x2E => "Sniff_Subrating",
        0x2F => "Extended_Inquiry_Result",
        0x30 => "Encryption_Key_Refresh_Complete",
        0x31 => "IO_Capability_Request",
        0x32 => "IO_Capability_Response",
        0x33 => "User_Confirmation_Request",
        0x36 => "Simple_Pairing_Complete",
        0x38 => "Link_Supervision_Timeout_Changed",
        0x3D => "Remote_Host_Supported_Features",
        0x3E => "LE_Meta",
        0xFF => "Vendor",
        _ => "",
    }
}

fn decode(x: &[u8]) -> String {
    let (kind, e) = (x[0], &x[1..]);
    if kind == 0x01 && e.len() >= 3 {
        let op = u16::from_le_bytes([e[0], e[1]]);
        return format!("CMD {:04X} {:<36} {}", op, op_name(op), crate::hex(&e[3..]));
    }
    if e.len() >= 2 {
        let extra = match e[0] {
            0x0E if e.len() >= 5 => {
                let op = u16::from_le_bytes([e[3], e[4]]);
                format!("{:04X} {}", op, op_name(op))
            }
            0x0F if e.len() >= 6 => {
                let op = u16::from_le_bytes([e[4], e[5]]);
                format!("{:04X} {} status {:02X}", op, op_name(op), e[2])
            }
            _ => String::new(),
        };
        return format!("EVT {:02X} {:<28} {:<40} {}", e[0], event_name(e[0]), extra, crate::hex(&e[2..]));
    }
    crate::hex(x)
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
