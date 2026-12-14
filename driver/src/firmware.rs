//! Glue between the device (registry, file system, USB) and the portable
//! download state machine in `bcm-patchram`.

use alloc::vec;
use alloc::vec::Vec;
use core::mem::{size_of, zeroed};
use core::ptr::null_mut;

use bcm_patchram::download::{Config, Outcome};
use bcm_patchram::hci::EventAssembler;
use bcm_patchram::{Action, Downloader, Input, Transport};
use wdk::println;
use wdk_sys::ntddk::*;
use wdk_sys::*;

use crate::usb;
use crate::wdm::{self, UString};

/// Values written back to the device's hardware key so the result can be
/// checked from user mode (`Get-ItemProperty ...\Device Parameters`).
const REG_RESULT: &str = "PatchRamResult"; // 0 ok, 1 already current, >=0x100 failure
const REG_BUILD: &str = "PatchRamBuild"; // build reported by the controller afterwards

const MAX_HEX_SIZE: usize = 1 << 20;

pub struct DeviceKey(HANDLE);

impl DeviceKey {
    pub unsafe fn open(pdo: PDEVICE_OBJECT) -> Option<Self> {
        let mut h: HANDLE = null_mut();
        let s = unsafe { IoOpenDeviceRegistryKey(pdo, PLUGPLAY_REGKEY_DEVICE, KEY_ALL_ACCESS, &mut h) };
        if wdm::nt_success(s) { Some(Self(h)) } else { None }
    }

    unsafe fn query(&self, name: &str) -> Option<(u32, Vec<u8>)> {
        let mut uname = UString::new(name);
        let mut us = uname.as_unicode();
        let mut buf = vec![0u8; 1024];
        let mut len: u32 = 0;
        let s = unsafe {
            ZwQueryValueKey(
                self.0,
                &mut us,
                _KEY_VALUE_INFORMATION_CLASS::KeyValuePartialInformation,
                buf.as_mut_ptr() as PVOID,
                buf.len() as u32,
                &mut len,
            )
        };
        if !wdm::nt_success(s) {
            return None;
        }
        let info = buf.as_ptr() as *const KEY_VALUE_PARTIAL_INFORMATION;
        let (ty, dlen) = unsafe { ((*info).Type, (*info).DataLength as usize) };
        let off = core::mem::offset_of!(KEY_VALUE_PARTIAL_INFORMATION, Data);
        let end = (off + dlen).min(buf.len());
        Some((ty, buf[off..end].to_vec()))
    }

    pub unsafe fn dword(&self, name: &str) -> Option<u32> {
        match unsafe { self.query(name) } {
            Some((t, d)) if t == REG_DWORD && d.len() >= 4 => Some(u32::from_le_bytes([d[0], d[1], d[2], d[3]])),
            _ => None,
        }
    }

    pub unsafe fn string(&self, name: &str) -> Option<UString> {
        match unsafe { self.query(name) } {
            Some((t, d)) if t == REG_SZ || t == REG_EXPAND_SZ => {
                let w: Vec<u16> = d.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                Some(UString::from_utf16(&w))
            }
            _ => None,
        }
    }

    pub unsafe fn set_dword(&self, name: &str, v: u32) {
        let mut uname = UString::new(name);
        let mut us = uname.as_unicode();
        let mut val = v;
        unsafe {
            let _ = ZwSetValueKey(self.0, &mut us, 0, REG_DWORD, &mut val as *mut u32 as PVOID, 4);
        }
    }
}

impl DeviceKey {
    pub unsafe fn set_string(&self, name: &str, value: &str) {
        let mut uname = UString::new(name);
        let mut us = uname.as_unicode();
        let mut data: Vec<u16> = value.encode_utf16().collect();
        data.push(0);
        unsafe {
            let _ = ZwSetValueKey(self.0, &mut us, 0, REG_SZ, data.as_mut_ptr() as PVOID, (data.len() * 2) as u32);
        }
    }
}

impl Drop for DeviceKey {
    fn drop(&mut self) {
        unsafe { let _ = ZwClose(self.0); }
    }
}

/// `static` cell for data set once in DriverEntry and only read afterwards.
pub struct Global<T>(core::cell::UnsafeCell<T>);
unsafe impl<T> Sync for Global<T> {}
impl<T> Global<T> {
    pub const fn new(v: T) -> Self {
        Self(core::cell::UnsafeCell::new(v))
    }
    pub fn get(&self) -> *mut T {
        self.0.get()
    }
}

/// Directory (NT path, trailing '\') that holds bcbtums_rs.sys, i.e. the
/// DriverStore folder the INF copied the firmware into (DIRID 13).
static DRIVER_DIR: Global<Option<Vec<u16>>> = Global::new(None);

/// Remember our install directory from the service key's `ImagePath`.
pub unsafe fn init_driver_dir(registry_path: PCUNICODE_STRING) {
    unsafe {
        let mut oa: OBJECT_ATTRIBUTES = zeroed();
        oa.Length = size_of::<OBJECT_ATTRIBUTES>() as u32;
        oa.ObjectName = registry_path as PUNICODE_STRING;
        oa.Attributes = OBJ_CASE_INSENSITIVE | OBJ_KERNEL_HANDLE;
        let mut h: HANDLE = null_mut();
        if !wdm::nt_success(ZwOpenKey(&mut h, KEY_READ, &mut oa)) {
            return;
        }
        let key = DeviceKey(h);
        let Some(img) = key.string("ImagePath") else { return };
        let mut v: Vec<u16> = img.chars().to_vec();
        let Some(i) = v.iter().rposition(|&c| c == b'\\' as u16) else { return };
        v.truncate(i + 1);
        if v.first() != Some(&(b'\\' as u16)) {
            // relative ImagePath ("System32\DriverStore\...") is relative to %SystemRoot%
            let mut p: Vec<u16> = "\\SystemRoot\\".encode_utf16().collect();
            p.extend_from_slice(&v);
            v = p;
        }
        println!("bcbtums_rs: driver directory {}", UString::from_utf16(&v).to_string_lossy());
        *DRIVER_DIR.get() = Some(v);
    }
}

/// Find `<name>` next to our .sys (DriverStore, DIRID 13) or, like bcbtums,
/// in `\SystemRoot\System32\drivers\`.
unsafe fn read_driver_file(name: &UString) -> Result<Vec<u8>, NTSTATUS> {
    let mut dirs: Vec<Vec<u16>> = Vec::new();
    if let Some(d) = unsafe { (*DRIVER_DIR.get()).clone() } {
        dirs.push(d);
    }
    dirs.push("\\SystemRoot\\System32\\drivers\\".encode_utf16().collect());
    let mut last = STATUS_OBJECT_NAME_NOT_FOUND;
    for mut full in dirs {
        full.extend_from_slice(name.chars());
        match unsafe { read_file_at(&full) } {
            Ok(d) => return Ok(d),
            Err(s) => last = s,
        }
    }
    Err(last)
}

unsafe fn read_file_at(path_w: &[u16]) -> Result<Vec<u8>, NTSTATUS> {
    unsafe {
        let mut path = UString::from_utf16(path_w);
        let mut upath = path.as_unicode();
        let mut oa: OBJECT_ATTRIBUTES = zeroed();
        oa.Length = size_of::<OBJECT_ATTRIBUTES>() as u32;
        oa.ObjectName = &mut upath;
        oa.Attributes = OBJ_CASE_INSENSITIVE | OBJ_KERNEL_HANDLE;
        let mut iosb: IO_STATUS_BLOCK = zeroed();
        let mut h: HANDLE = null_mut();
        let s = ZwCreateFile(
            &mut h,
            GENERIC_READ | SYNCHRONIZE,
            &mut oa,
            &mut iosb,
            null_mut(),
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ,
            FILE_OPEN,
            FILE_SYNCHRONOUS_IO_NONALERT | FILE_NON_DIRECTORY_FILE,
            null_mut(),
            0,
        );
        if !wdm::nt_success(s) {
            return Err(s);
        }
        let mut std_info: FILE_STANDARD_INFORMATION = zeroed();
        let s = ZwQueryInformationFile(
            h,
            &mut iosb,
            &mut std_info as *mut _ as PVOID,
            size_of::<FILE_STANDARD_INFORMATION>() as u32,
            _FILE_INFORMATION_CLASS::FileStandardInformation,
        );
        if !wdm::nt_success(s) {
            let _ = ZwClose(h);
            return Err(s);
        }
        let size = std_info.EndOfFile.QuadPart as usize;
        if size == 0 || size > MAX_HEX_SIZE {
            let _ = ZwClose(h);
            return Err(STATUS_FILE_INVALID);
        }
        let mut data = vec![0u8; size];
        let s = ZwReadFile(
            h,
            null_mut(),
            None,
            null_mut(),
            &mut iosb,
            data.as_mut_ptr() as PVOID,
            size as u32,
            null_mut(),
            null_mut(),
        );
        let _ = ZwClose(h);
        if !wdm::nt_success(s) {
            return Err(s);
        }
        data.truncate(iosb.Information as usize);
        Ok(data)
    }
}

struct Prepared {
    cmds: Vec<Vec<u8>>,
    expected: Option<u16>,
    cfg: Config,
}

/// Read the configured patchram file and turn it into Write_RAM commands.
unsafe fn prepare(key: &DeviceKey) -> Option<Prepared> {
    unsafe {
        // Dev override (not touched by the INF): PatchRamFileOverride wins over RAMPatchFileName.
        let Some(name) = key.string("PatchRamFileOverride").or_else(|| key.string("RAMPatchFileName")) else {
            println!("bcbtums_rs: no RAMPatchFileName configured, nothing to do");
            return None;
        };
        let name_s = name.to_string_lossy();
        let expected = bcm_patchram::build_number_from_filename(&name_s);

        let cfg = Config {
            use_cm3_workaround: key.dword("UseCM3Workaround").unwrap_or(0) != 0,
            // extension (not in bcbtums): 1 = send Write_RAM over control pipe
            write_ram_transport: if key.dword("PatchRamWriteRamOverControl").unwrap_or(0) != 0 {
                Transport::Control
            } else {
                Transport::Bulk
            },
            force: key.dword("PatchRamForce").unwrap_or(0) != 0,
            ..Config::default()
        };

        let hex = match read_driver_file(&name) {
            Ok(d) => d,
            Err(s) => {
                println!("bcbtums_rs: cannot read {}: {:#x}", name_s, s);
                key.set_dword(REG_RESULT, 0x100);
                return None;
            }
        };
        let cmds = match bcm_patchram::write_ram_commands(&hex) {
            Ok(c) => c,
            Err(e) => {
                println!("bcbtums_rs: bad hex file {}: {:?}", name_s, e);
                key.set_dword(REG_RESULT, 0x101);
                return None;
            }
        };
        drop(hex);
        println!(
            "bcbtums_rs: {} -> {} Write_RAM commands, expected build {:?}",
            name_s,
            cmds.len(),
            expected
        );
        Some(Prepared { cmds, expected, cfg })
    }
}

/// Run the complete patchram download at device start. Never fails the
/// device start: on any error the controller simply keeps running its ROM
/// firmware.
pub unsafe fn download(pdo: PDEVICE_OBJECT, lower: PDEVICE_OBJECT) {
    unsafe {
        let Some(key) = DeviceKey::open(pdo) else {
            println!("bcbtums_rs: cannot open device registry key");
            return;
        };
        let Some(Prepared { cmds, expected, cfg }) = prepare(&key) else {
            return;
        };

        let pipes = match usb::select_configuration(lower) {
            Ok(p) => p,
            Err(s) => {
                println!("bcbtums_rs: select configuration failed: {:#x}", s);
                key.set_dword(REG_RESULT, 0x102);
                return;
            }
        };

        let mut asm = EventAssembler::new();

        // Dev option PatchRamRomReset=1: if the controller runs any patch
        // patch (warm reboot keeps patchram powered), force a watchdog reset
        // back to pristine ROM via a Read_RAM bus fault at 0x60000. The device
        // drops off USB, re-enumerates, and the next start downloads onto ROM.
        if key.dword("PatchRamRomReset").unwrap_or(0) != 0 {
            if let Some(build) = query_build(lower, &pipes, &mut asm) {
                if build != 0 {
                    println!("bcbtums_rs: controller runs build {} (want {:?}) -> ROM reset", build, expected);
                    key.set_dword(REG_RESULT, 0x200);
                    key.set_dword(REG_BUILD, build as u32);
                    let _ = usb::send_control(lower, &[0x4D, 0xFC, 0x05, 0x00, 0x00, 0x06, 0x00, 0x04]);
                    return;
                }
            }
        }
        let ok = run_downloader(&key, lower, &pipes, &mut asm, cfg, cmds, expected);
        if ok {
            run_probes(&key, lower, &pipes, &mut asm);
        }
    }
}

/// After a system sleep the controller may have lost power: it then runs
/// its ROM again (build 0) although the device was never restarted, and
/// BTHUSB re-initialises it as it is. Called while the D0 IRP is held below
/// BTHUSB (so nothing else talks to the controller), with BTHUSB's own pipe
/// handles (its configuration stays selected across a reset-resume).
/// Results: PatchRamResumeBuild (build found, 0xFFFF = no answer),
/// PatchRamResumeResult (as PatchRamResult), PatchRamResumeCount.
pub unsafe fn restore_after_sleep(pdo: PDEVICE_OBJECT, lower: PDEVICE_OBJECT, pipes: &usb::Pipes) {
    unsafe {
        let Some(key) = DeviceKey::open(pdo) else {
            return;
        };
        let mut asm = EventAssembler::new();
        let build = query_build_quick(lower, pipes, &mut asm);
        key.set_dword("PatchRamResumeBuild", build.map(|b| b as u32).unwrap_or(0xFFFF));
        if build != Some(0) {
            return; // still patched (power kept) or no answer: leave it alone
        }
        let n = key.dword("PatchRamResumeCount").unwrap_or(0);
        key.set_dword("PatchRamResumeCount", n.wrapping_add(1));
        let Some(Prepared { cmds, expected, mut cfg }) = prepare(&key) else {
            return;
        };
        if pipes.bulk_out.is_null() {
            cfg.write_ram_transport = Transport::Control;
        }
        println!("bcbtums_rs: controller lost its firmware during sleep, downloading again");
        let ok = run_downloader(&key, lower, pipes, &mut asm, cfg, cmds, expected);
        let r = key.dword(REG_RESULT).unwrap_or(0x1FF);
        key.set_dword("PatchRamResumeResult", if ok { r } else { 0x1FF });
    }
}

/// Drive the Downloader state machine over USB; record the outcome.
unsafe fn run_downloader(
    key: &DeviceKey,
    lower: PDEVICE_OBJECT,
    pipes: &usb::Pipes,
    asm: &mut EventAssembler,
    cfg: Config,
    cmds: Vec<Vec<u8>>,
    expected: Option<u16>,
) -> bool {
    unsafe {
        let pipes = pipes;
        let mut dl = Downloader::new(cfg, cmds, expected);
        let mut act = dl.start();
        let outcome = loop {
            act = match act {
                Action::Send { transport, cmd } => {
                    let s = match transport {
                        Transport::Control => usb::send_control(lower, &cmd),
                        Transport::Bulk => usb::send_bulk(lower, pipes, &cmd),
                    };
                    dl.step(Input::Sent(if wdm::nt_success(s) { Ok(()) } else { Err(s) }))
                }
                Action::ReadEvent { timeout_ms } => match usb::read_event(lower, pipes, asm, timeout_ms) {
                    Ok(Some(ev)) => dl.step(Input::Event(&ev)),
                    Ok(None) => dl.step(Input::Timeout),
                    Err(s) => dl.step(Input::Sent(Err(s))),
                },
                Action::Sleep { ms } => {
                    wdm::sleep_ms(ms);
                    dl.step(Input::SleepDone)
                }
                Action::Finished(o) => break o,
            };
        };

        let ok = !matches!(outcome, Outcome::Failed { .. });
        match outcome {
            Outcome::AlreadyCurrent { build } => {
                println!("bcbtums_rs: controller already runs build {}", build);
                key.set_dword(REG_RESULT, 1);
                key.set_dword(REG_BUILD, build as u32);
            }
            Outcome::Patched { from, to, expected, commands } => {
                println!(
                    "bcbtums_rs: patched {} commands, build {} -> {} (expected {:?})",
                    commands, from, to, expected
                );
                key.set_dword(REG_RESULT, 0);
                key.set_dword(REG_BUILD, to as u32);
            }
            Outcome::Failed { error, stage } => {
                println!("bcbtums_rs: download failed at {:?}: {:?}", stage, error);
                key.set_dword(REG_RESULT, 0x1FF);
            }
        }
        ok
    }
}

/// Like query_build, but bounded tightly (held D0 IRP): one command, at
/// most four events of 500 ms.
unsafe fn query_build_quick(lower: PDEVICE_OBJECT, pipes: &usb::Pipes, asm: &mut EventAssembler) -> Option<u16> {
    unsafe {
        if !wdm::nt_success(usb::send_control(lower, &bcm_patchram::hci::CMD_READ_VERBOSE_CONFIG)) {
            return None;
        }
        for _ in 0..4 {
            let ev = usb::read_event(lower, pipes, asm, 500).ok()??;
            if let Some(cc) = bcm_patchram::hci::parse_command_complete(&ev) {
                if let Some(vc) = bcm_patchram::hci::parse_verbose_config(&cc) {
                    return Some(vc.build);
                }
            }
        }
        None
    }
}

/// Read_Verbose_Config_Version_Info -> firmware build (None on error).
unsafe fn query_build(lower: PDEVICE_OBJECT, pipes: &usb::Pipes, asm: &mut EventAssembler) -> Option<u16> {
    unsafe {
        if !wdm::nt_success(usb::send_control(lower, &bcm_patchram::hci::CMD_READ_VERBOSE_CONFIG)) {
            return None;
        }
        for _ in 0..8 {
            let ev = usb::read_event(lower, pipes, asm, 2000).ok()??;
            if let Some(cc) = bcm_patchram::hci::parse_command_complete(&ev) {
                if let Some(vc) = bcm_patchram::hci::parse_verbose_config(&cc) {
                    return Some(vc.build);
                }
            }
        }
        None
    }
}
fn hex_bytes(s: &str) -> Vec<u8> {
    let digits: Vec<u8> = s.bytes().filter(|c| c.is_ascii_hexdigit()).collect();
    digits
        .chunks_exact(2)
        .map(|p| {
            let v = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
            v(p[0]) << 4 | v(p[1])
        })
        .collect()
}

fn push_hex(out: &mut alloc::string::String, b: &[u8]) {
    const H: &[u8; 16] = b"0123456789ABCDEF";
    for (i, x) in b.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push(H[(x >> 4) as usize] as char);
        out.push(H[(x & 15) as usize] as char);
    }
}

/// Dev option `PatchRamProbe` (REG_SZ): HCI commands in hex, separated by ';'
/// (e.g. "F0 FC 00; 01 10 00"). Each is sent after the download; the
/// Command Complete / Status events are stored in `PatchRamProbeResult`, one
/// line per command - lets us test firmware features without leaving the
/// Windows Bluetooth stack.
unsafe fn run_probes(key: &DeviceKey, lower: PDEVICE_OBJECT, pipes: &usb::Pipes, asm: &mut EventAssembler) {
    unsafe {
        let Some(spec) = key.string("PatchRamProbe") else { return };
        let spec = spec.to_string_lossy();
        let mut out = alloc::string::String::new();
        for c in spec.split(';') {
            let cmd = hex_bytes(c);
            if cmd.len() < 3 {
                continue;
            }
            let op = u16::from_le_bytes([cmd[0], cmd[1]]);
            push_hex(&mut out, &cmd[..2]);
            out.push_str(" ->");
            if !wdm::nt_success(usb::send_control(lower, &cmd)) {
                out.push_str(" send failed\n");
                continue;
            }
            let mut done = false;
            for _ in 0..8 {
                match usb::read_event(lower, pipes, asm, 2000) {
                    Ok(Some(ev)) => {
                        let is_cc = ev.len() >= 5 && ev[0] == 0x0E && u16::from_le_bytes([ev[3], ev[4]]) == op;
                        let is_cs = ev.len() >= 6 && ev[0] == 0x0F && u16::from_le_bytes([ev[4], ev[5]]) == op;
                        if is_cc || is_cs {
                            out.push(' ');
                            push_hex(&mut out, &ev);
                            done = true;
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
            if !done {
                out.push_str(" no response");
            }
            out.push('\n');
        }
        key.set_string("PatchRamProbeResult", &out);
        println!("bcbtums_rs: probe results stored");
    }
}
