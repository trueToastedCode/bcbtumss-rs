//! bcmtool – user-space access to a BCM20702 bound to WinUSB (dev loop).
//!
//!   bcmtool version                       HCI Read_Local_Version + Broadcom FC79
//!   bcmtool reset                         HCI_Reset
//!   bcmtool read  <addr> <len>            Read_RAM (0xFC4D), hexdump
//!   bcmtool dump  <start> <end> <file>    Read_RAM a whole range into a file
//!   bcmtool write <addr> <hexbytes>       Write_RAM (0xFC4C)
//!   bcmtool upload <file.hex> [--control] [--force] [--cm3]
//!                                         patchram download (same state machine as the driver)
//!   bcmtool hci <hexbytes>                send a raw HCI command, print events for 1 s
//!   bcmtool probe <out.txt>               run read-only HCI queries, one line per command (diffable)
//!   bcmtool rom-reset                     force a watchdog reset (bus fault at 0x60000) back to
//!                                         pristine ROM (patchram cleared), wait for re-enumeration
//!
//! Through the bcbtums_rs driver while Windows Bluetooth runs (elevated, no WinUSB):
//!   bcmtool live <hexbytes>               send one HCI command, print the answering event
//!   bcmtool live conns                    list live ACL connection handles
//!   bcmtool live rssi [handle]            HCI_Read_RSSI vs MSFT Read_Absolute_RSSI
//!   bcmtool live record <file> <secs>     log every HCI command/event (timestamped) to a file
//!   bcmtool live events                   MSFT vendor events (prefix "bR") seen since last call
//!   bcmtool live monitor <h> <hi> <lo> <low_s> <period> [secs]
//!                                         MSFT Monitor_Rssi, print RSSI events, cancel
//!   bcmtool audio-test <capture|render> [name] [secs]
//!                                         WASAPI stream test (HFP capture / A2DP render)
//!   bcmtool le-watch [secs]               Windows LE advertisement watcher (active), summary
//!   bcmtool live wake <live args>         same, while an inquiry keeps an idle adapter awake
//!
//! For the other commands switch the adapter to WinUSB first: scripts\dev-winusb.ps1 (back: scripts\dev-driver.ps1).

mod audio;
mod lewatch;
mod live;

use std::io::Write as _;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use bcm_patchram::download::Config;
use bcm_patchram::hci::{self, EventAssembler};
use bcm_patchram::{Action, Downloader, Input, Outcome, Transport};
use nusb::descriptors::TransferType;
use nusb::transfer::{Bulk, ControlOut, ControlType, In, Interrupt, Out, Recipient};
use nusb::{Endpoint, Interface, MaybeFuture};

const VID: u16 = 0x0A5C;
const PID: u16 = 0x6417;
const OP_READ_RAM: u16 = 0xFC4D;

type Res<T> = Result<T, String>;

struct Hci {
    intf: Interface,
    evt: Endpoint<Interrupt, In>,
    acl_out: Endpoint<Bulk, Out>,
    asm: EventAssembler,
    verbose: bool,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

impl Hci {
    fn open(verbose: bool) -> Res<Self> {
        let info = nusb::list_devices()
            .wait()
            .map_err(|e| format!("list_devices: {e}"))?
            .find(|d| d.vendor_id() == VID && d.product_id() == PID)
            .ok_or("BCM20702 (0A5C:6417) not found – is it bound to WinUSB? (scripts\\dev-winusb.ps1)")?;
        let dev = info.open().wait().map_err(|e| format!("open: {e}"))?;
        let intf = dev.claim_interface(0).wait().map_err(|e| format!("claim interface 0: {e}"))?;
        let desc = intf.descriptor().ok_or("no interface descriptor")?;
        let mut evt_addr = None;
        let mut out_addr = None;
        for ep in desc.endpoints() {
            match (ep.transfer_type(), ep.address() & 0x80 != 0) {
                (TransferType::Interrupt, true) => evt_addr = Some(ep.address()),
                (TransferType::Bulk, false) => out_addr = Some(ep.address()),
                _ => {}
            }
        }
        let evt = intf
            .endpoint::<Interrupt, In>(evt_addr.ok_or("no interrupt-IN endpoint")?)
            .map_err(|e| format!("event endpoint: {e}"))?;
        let acl_out = intf
            .endpoint::<Bulk, Out>(out_addr.ok_or("no bulk-OUT endpoint")?)
            .map_err(|e| format!("bulk endpoint: {e}"))?;
        Ok(Hci { intf, evt, acl_out, asm: EventAssembler::new(), verbose })
    }

    fn send_control(&mut self, cmd: &[u8]) -> Res<()> {
        if self.verbose {
            eprintln!("-> {}", hex(cmd));
        }
        self.intf
            .control_out(
                ControlOut {
                    control_type: ControlType::Class,
                    recipient: Recipient::Device,
                    request: 0,
                    value: 0,
                    index: 0,
                    data: cmd,
                },
                Duration::from_secs(5),
            )
            .wait()
            .map_err(|e| format!("control_out: {e}"))
    }

    fn send_bulk(&mut self, cmd: &[u8]) -> Res<()> {
        if self.verbose {
            eprintln!("=> {}", hex(cmd));
        }
        self.acl_out.submit(cmd.to_vec().into());
        let c = self
            .acl_out
            .wait_next_complete(Duration::from_secs(5))
            .ok_or("bulk out timeout")?;
        c.status.map_err(|e| format!("bulk out: {e}"))
    }

    /// One complete HCI event, or None on timeout.
    fn read_event(&mut self, timeout: Duration) -> Res<Option<Vec<u8>>> {
        let deadline = Instant::now() + timeout;
        loop {
            while self.evt.pending() < 2 {
                self.evt.submit(nusb::transfer::Buffer::new(64));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(c) = self.evt.wait_next_complete(left) else {
                return Ok(None);
            };
            c.status.map_err(|e| format!("interrupt in: {e}"))?;
            if let Some(ev) = self.asm.push(&c.buffer[..c.actual_len]) {
                if self.verbose {
                    eprintln!("<- {}", hex(&ev));
                }
                return Ok(Some(ev));
            }
        }
    }

    /// Send a command over EP0 and wait for its Command Complete.
    fn command(&mut self, cmd: &[u8]) -> Res<Vec<u8>> {
        let op = hci::command_opcode(cmd);
        self.send_control(cmd)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let ev = self.read_event(left)?.ok_or(format!("timeout waiting for CC {op:04X}"))?;
            if let Some(cc) = hci::parse_command_complete(&ev) {
                if cc.opcode == op {
                    if cc.status != 0 {
                        return Err(format!("command {op:04X} failed, status {:#04x}", cc.status));
                    }
                    return Ok(cc.ret.to_vec());
                }
            }
        }
    }

    fn read_ram(&mut self, addr: u32, len: u8) -> Res<Vec<u8>> {
        let mut p = addr.to_le_bytes().to_vec();
        p.push(len);
        let r = self.command(&hci::build_command(OP_READ_RAM, &p))?;
        Ok(r)
    }
}

fn num(s: &str) -> Res<u32> {
    let r = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(h, 16)
    } else {
        s.parse()
    };
    r.map_err(|_| format!("bad number {s}"))
}

fn bytes(s: &str) -> Res<Vec<u8>> {
    let c: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if c.len() % 2 != 0 {
        return Err("odd number of hex digits".into());
    }
    (0..c.len()).step_by(2).map(|i| u8::from_str_radix(&c[i..i + 2], 16).map_err(|e| e.to_string())).collect()
}

fn hexdump(base: u32, d: &[u8]) {
    for (i, row) in d.chunks(16).enumerate() {
        let asc: String = row.iter().map(|&b| if (32..127).contains(&b) { b as char } else { '.' }).collect();
        println!("{:08x}: {:<48} {asc}", base + 16 * i as u32, hex(row));
    }
}

fn cmd_version(h: &mut Hci) -> Res<()> {
    let r = h.command(&[0x01, 0x10, 0x00])?;
    if r.len() >= 8 {
        println!(
            "HCI version {} rev {:#06x}, LMP version {} subversion {:#06x}, manufacturer {:#06x}",
            r[0],
            u16::from_le_bytes([r[1], r[2]]),
            r[3],
            u16::from_le_bytes([r[6], r[7]]),
            u16::from_le_bytes([r[4], r[5]])
        );
    }
    let r = h.command(&hci::CMD_READ_VERBOSE_CONFIG)?;
    if r.len() >= 6 {
        println!(
            "chip id {:#04x}, target {:#04x}, build base {}, build {}",
            r[0],
            r[1],
            u16::from_le_bytes([r[2], r[3]]),
            u16::from_le_bytes([r[4], r[5]])
        );
    }
    Ok(())
}

fn cmd_dump(h: &mut Hci, start: u32, end: u32, path: &str) -> Res<()> {
    let mut f = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
    let t0 = Instant::now();
    let mut a = start;
    while a < end {
        let n = (end - a).min(240) as u8;
        let d = match h.read_ram(a, n) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("\nstopped at {a:#x}: {e}");
                break;
            }
        };
        f.write_all(&d).map_err(|e| e.to_string())?;
        a += d.len() as u32;
        if d.is_empty() {
            return Err(format!("empty read at {a:#x}"));
        }
        if (a - start) % 0x4000 < 240 {
            eprint!("\r{a:#08x} ({:.0} KiB/s)   ", (a - start) as f64 / 1024.0 / t0.elapsed().as_secs_f64());
        }
    }
    eprintln!("\nwrote {} bytes ({start:#x}..{a:#x}) to {path}", a - start);
    Ok(())
}

fn cmd_upload(h: &mut Hci, path: &str, control: bool, force: bool, cm3: bool) -> Res<()> {
    let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let cmds = bcm_patchram::write_ram_commands(&data).map_err(|e| format!("{path}: {e:?}"))?;
    let cfg = Config {
        use_cm3_workaround: cm3,
        write_ram_transport: if control { Transport::Control } else { Transport::Bulk },
        force,
        ..Config::default()
    };
    let n = cmds.len();
    let mut dl = Downloader::new(cfg, cmds, bcm_patchram::build_number_from_filename(path));
    let t0 = Instant::now();
    let mut act = dl.start();
    let outcome = loop {
        act = match act {
            Action::Send { transport, cmd } => {
                let r = match transport {
                    Transport::Control => h.send_control(&cmd),
                    Transport::Bulk => h.send_bulk(&cmd),
                };
                dl.step(Input::Sent(r.map_err(|e| {
                    eprintln!("{e}");
                    -1
                })))
            }
            Action::ReadEvent { timeout_ms } => match h.read_event(Duration::from_millis(timeout_ms as u64))? {
                Some(ev) => dl.step(Input::Event(&ev)),
                None => dl.step(Input::Timeout),
            },
            Action::Sleep { ms } => {
                std::thread::sleep(Duration::from_millis(ms as u64));
                dl.step(Input::SleepDone)
            }
            Action::Finished(o) => break o,
        };
    };
    println!("{outcome:?} ({n} records, {:.2}s)", t0.elapsed().as_secs_f64());
    match outcome {
        Outcome::Failed { .. } => Err("upload failed".into()),
        _ => Ok(()),
    }
}

/// Read_RAM at the unmapped address 0x60000 hangs the CPU; the watchdog then
/// resets the controller, which clears patchram and re-enumerates on USB.
fn rom_reset(verbose: bool) -> Res<()> {
    {
        let mut h = Hci::open(verbose)?;
        let mut p = 0x0006_0000u32.to_le_bytes().to_vec();
        p.push(4);
        let _ = h.send_control(&hci::build_command(OP_READ_RAM, &p));
    }
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_secs(2));
    while t0.elapsed() < Duration::from_secs(20) {
        if let Ok(mut h) = Hci::open(verbose) {
            if let Ok(r) = h.command(&hci::CMD_READ_VERBOSE_CONFIG) {
                let build = u16::from_le_bytes([r[4], r[5]]);
                println!("controller back after {:.1}s, build {build}", t0.elapsed().as_secs_f64());
                return if build == 0 { Ok(()) } else { Err(format!("still patched (build {build})")) };
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err("controller did not come back within 20 s".into())
}

/// Read-only HCI queries describing the controller (name, opcode, params).
const PROBES: &[(&str, u16, &[u8])] = &[
    ("Read_Local_Version", 0x1001, &[]),
    ("Read_Local_Supported_Commands", 0x1002, &[]),
    ("Read_Local_Supported_Features", 0x1003, &[]),
    ("Read_Local_Extended_Features p0", 0x1004, &[0]),
    ("Read_Local_Extended_Features p1", 0x1004, &[1]),
    ("Read_Local_Extended_Features p2", 0x1004, &[2]),
    ("Read_Buffer_Size", 0x1005, &[]),
    ("Read_BD_ADDR", 0x1009, &[]),
    ("Read_Data_Block_Size", 0x100A, &[]),
    ("Read_Local_Supported_Codecs", 0x100B, &[]),
    ("Read_Local_Name", 0x0C14, &[]),
    ("Read_Class_of_Device", 0x0C23, &[]),
    ("Read_Voice_Setting", 0x0C25, &[]),
    ("Read_Num_Supported_IAC", 0x0C38, &[]),
    ("Read_Page_Scan_Type", 0x0C46, &[]),
    ("Read_Simple_Pairing_Mode", 0x0C55, &[]),
    ("Read_Inquiry_Response_TX_Power", 0x0C58, &[]),
    ("Read_Default_Erroneous_Data_Reporting", 0x0C5A, &[]),
    ("Read_LE_Host_Support", 0x0C6C, &[]),
    ("Read_Secure_Connections_Host_Support", 0x0C79, &[]),
    ("Read_Authenticated_Payload_Timeout h0", 0x0C7B, &[0, 0]),
    ("LE_Read_Buffer_Size", 0x2002, &[]),
    ("LE_Read_Local_Supported_Features", 0x2003, &[]),
    ("LE_Read_Adv_Channel_TX_Power", 0x2007, &[]),
    ("LE_Read_White_List_Size", 0x200F, &[]),
    ("LE_Read_Supported_States", 0x201C, &[]),
    ("LE_Read_Suggested_Default_Data_Length", 0x2023, &[]),
    ("LE_Read_Resolving_List_Size", 0x202A, &[]),
    ("LE_Read_Maximum_Data_Length", 0x202F, &[]),
    ("LE_Read_PHY h0", 0x2030, &[0, 0]),
    ("BRCM_Read_Verbose_Config", 0xFC79, &[]),
];

fn cmd_probe(h: &mut Hci, path: &str) -> Res<()> {
    let mut out = String::new();
    for (name, op, params) in PROBES {
        let line = match h.command(&hci::build_command(*op, params)) {
            Ok(ret) => format!("{op:04X} {name:<40} ok   {}", hex(&ret)),
            Err(e) => format!("{op:04X} {name:<40} ERR  {e}"),
        };
        println!("{line}");
        out.push_str(&line);
        out.push('\n');
    }
    std::fs::write(path, out).map_err(|e| format!("{path}: {e}"))
}

fn run(args: &[String]) -> Res<()> {
    let verbose = args.iter().any(|a| a == "-v");
    let args: Vec<&str> = args.iter().map(|s| s.as_str()).filter(|a| *a != "-v").collect();
    let Some(&cmd) = args.first() else {
        return Err(include_str!("main.rs").lines().take_while(|l| l.starts_with("//!")).map(|l| &l[3.min(l.len())..]).collect::<Vec<_>>().join("\n"));
    };
    let arg = |i: usize| args.get(i).copied().ok_or(format!("missing argument {i} for {cmd}"));
    if cmd == "audio-test" {
        return audio::run(&args[1..]);
    }
    if cmd == "le-watch" {
        return lewatch::run(args.get(1).map(|s| num(s)).transpose()?.unwrap_or(10) as u64);
    }
    if cmd == "live" {
        return live::run(&args[1..]);
    }
    if cmd == "rom-reset" {
        return rom_reset(verbose);
    }
    let mut h = Hci::open(verbose)?;
    match cmd {
        "version" => cmd_version(&mut h),
        "reset" => h.command(&[0x03, 0x0C, 0x00]).map(|_| println!("reset ok")),
        "read" => {
            let a = num(arg(1)?)?;
            let n = num(arg(2)?)?;
            let mut out = Vec::new();
            while (out.len() as u32) < n {
                let chunk = (n - out.len() as u32).min(240) as u8;
                out.extend(h.read_ram(a + out.len() as u32, chunk)?);
            }
            hexdump(a, &out);
            Ok(())
        }
        "probe" => cmd_probe(&mut h, arg(1)?),
        "dump" => cmd_dump(&mut h, num(arg(1)?)?, num(arg(2)?)?, arg(3)?),
        "write" => {
            let a = num(arg(1)?)?;
            let mut p = a.to_le_bytes().to_vec();
            p.extend(bytes(arg(2)?)?);
            h.command(&hci::build_command(hci::OP_WRITE_RAM, &p)).map(|_| println!("ok"))
        }
        "upload" => cmd_upload(
            &mut h,
            arg(1)?,
            args.contains(&"--control"),
            args.contains(&"--force"),
            args.contains(&"--cm3"),
        ),
        "hci" => {
            h.send_control(&bytes(arg(1)?)?)?;
            while let Some(ev) = h.read_event(Duration::from_secs(1))? {
                println!("{}", hex(&ev));
            }
            Ok(())
        }
        other => Err(format!("unknown command {other}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
