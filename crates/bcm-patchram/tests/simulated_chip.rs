//! End-to-end test of the download state machine against a simulated BCM20702.

use std::collections::{BTreeMap, VecDeque};

use bcm_patchram::download::{Config, Stage};
use bcm_patchram::hci::*;
use bcm_patchram::*;

/// Very small model of the controller side of the protocol.
struct FakeChip {
    rom_build: u16,
    patch_build: u16,
    minidriver: bool,
    launched: bool,
    ram: BTreeMap<u32, u8>,
    events: VecDeque<Vec<u8>>,
    log: Vec<(Transport, u16)>,
    fail_opcode: Option<u16>,
    silent_after_launch: bool,
}

fn cc(opcode: u16, status: u8, ret: &[u8]) -> Vec<u8> {
    let mut v = vec![EVT_COMMAND_COMPLETE, (4 + ret.len()) as u8, 1];
    v.extend_from_slice(&opcode.to_le_bytes());
    v.push(status);
    v.extend_from_slice(ret);
    v
}

impl FakeChip {
    fn new(rom_build: u16, patch_build: u16) -> Self {
        Self {
            rom_build,
            patch_build,
            minidriver: false,
            launched: false,
            ram: BTreeMap::new(),
            events: VecDeque::new(),
            log: vec![],
            fail_opcode: None,
            silent_after_launch: false,
        }
    }

    fn command(&mut self, t: Transport, cmd: &[u8]) {
        let op = command_opcode(cmd);
        assert_eq!(cmd[2] as usize, cmd.len() - 3, "length byte");
        self.log.push((t, op));
        if Some(op) == self.fail_opcode {
            self.events.push_back(cc(op, 0x12, &[]));
            return;
        }
        match op {
            OP_READ_VERBOSE_CONFIG => {
                let b = if self.launched { self.patch_build } else { self.rom_build };
                let mut ret = vec![0x02, 0x63, 0x00, 0x00];
                ret.extend_from_slice(&b.to_le_bytes());
                self.events.push_back(cc(op, 0, &ret));
            }
            OP_DOWNLOAD_MINIDRIVER => {
                self.minidriver = true;
                self.events.push_back(cc(op, 0, &[]));
            }
            OP_WRITE_RAM => {
                let addr = u32::from_le_bytes(cmd[3..7].try_into().unwrap());
                for (i, b) in cmd[7..].iter().enumerate() {
                    self.ram.insert(addr + i as u32, *b);
                }
                self.events.push_back(cc(op, 0, &[]));
            }
            OP_LAUNCH_RAM => {
                assert!(self.minidriver, "launch without minidriver");
                self.launched = true;
                self.events.push_back(cc(op, 0, &[]));
                if !self.silent_after_launch {
                    // a stray event first, then the "running" event
                    self.events.push_back(vec![0x13, 0x01, 0x00]);
                    self.events.push_back(EVT_PATCH_RUNNING.to_vec());
                }
            }
            OP_CM3_FC4F => self.events.push_back(cc(op, 0, &[])),
            other => panic!("unexpected opcode {other:04X}"),
        }
    }
}

fn run(dl: &mut Downloader, chip: &mut FakeChip) -> Outcome {
    let mut act = dl.start();
    for _ in 0..100_000 {
        act = match act {
            Action::Send { transport, cmd } => {
                chip.command(transport, &cmd);
                dl.step(Input::Sent(Ok(())))
            }
            Action::ReadEvent { .. } => match chip.events.pop_front() {
                Some(ev) => dl.step(Input::Event(&ev)),
                None => dl.step(Input::Timeout),
            },
            Action::Sleep { .. } => dl.step(Input::SleepDone),
            Action::Finished(o) => return o,
        };
    }
    panic!("state machine did not finish");
}

const TINY: &[u8] = b":020000040009F1\n:0400100001020304E2\n:020014000506DF\n:00000001FF\n";

#[test]
fn downloads_tiny_patch() {
    let cmds = write_ram_commands(TINY).unwrap();
    let mut dl = Downloader::new(Config::default(), cmds, Some(1780));
    let mut chip = FakeChip::new(0x0000, 1780);
    let out = run(&mut dl, &mut chip);
    assert_eq!(
        out,
        Outcome::Patched { from: 0, to: 1780, expected: Some(1780), commands: 2 }
    );
    let ops: Vec<_> = chip.log.iter().map(|(t, o)| (*t, *o)).collect();
    assert_eq!(
        ops,
        vec![
            (Transport::Control, OP_READ_VERBOSE_CONFIG),
            (Transport::Control, OP_DOWNLOAD_MINIDRIVER),
            (Transport::Bulk, OP_WRITE_RAM),
            (Transport::Bulk, OP_WRITE_RAM),
            (Transport::Control, OP_LAUNCH_RAM),
            (Transport::Control, OP_READ_VERBOSE_CONFIG),
        ]
    );
    assert_eq!(chip.ram.get(&0x0009_0010), Some(&1));
    assert_eq!(chip.ram.get(&0x0009_0015), Some(&6));
}

#[test]
fn skips_when_already_current() {
    let cmds = write_ram_commands(TINY).unwrap();
    let mut dl = Downloader::new(Config::default(), cmds, Some(1780));
    let mut chip = FakeChip::new(1780, 1780);
    assert_eq!(run(&mut dl, &mut chip), Outcome::AlreadyCurrent { build: 1780 });
    assert_eq!(chip.log.len(), 1);
}

#[test]
fn cm3_workaround_sequence() {
    let cmds = write_ram_commands(TINY).unwrap();
    let cfg = Config { use_cm3_workaround: true, ..Config::default() };
    let mut dl = Downloader::new(cfg, cmds, Some(1780));
    let mut chip = FakeChip::new(0, 1780);
    run(&mut dl, &mut chip);
    let ops: Vec<u16> = chip.log.iter().map(|(_, o)| *o).collect();
    assert_eq!(&ops[..5], &[0xFC79, 0xFC4C, 0xFC4F, 0xFC4C, 0xFC2E]);
    assert_eq!(chip.ram.get(&0x0020_0470), Some(&0));
    assert_eq!(chip.ram.get(&(0x000B_63E0 + 17)), Some(&0xBD));
}

#[test]
fn reports_failure_stage() {
    let cmds = write_ram_commands(TINY).unwrap();
    let mut dl = Downloader::new(Config::default(), cmds, None);
    let mut chip = FakeChip::new(0, 1780);
    chip.fail_opcode = Some(OP_WRITE_RAM);
    let out = run(&mut dl, &mut chip);
    assert!(matches!(
        out,
        Outcome::Failed { stage: Stage::WriteRam(0), error: Error::CommandFailed { opcode: 0xFC4C, status: 0x12 } }
    ));
}

#[test]
fn lenient_when_no_running_event() {
    let cmds = write_ram_commands(TINY).unwrap();
    let mut dl = Downloader::new(Config::default(), cmds, Some(1780));
    let mut chip = FakeChip::new(0, 1780);
    chip.silent_after_launch = true;
    assert!(matches!(run(&mut dl, &mut chip), Outcome::Patched { to: 1780, .. }));
}

#[test]
fn event_assembler_reassembles() {
    let mut a = EventAssembler::new();
    let ev = cc(OP_READ_VERBOSE_CONFIG, 0, &[2, 0x63, 0, 0, 0xF4, 0x06, 9, 9, 9, 9, 9, 9, 9]);
    assert!(a.push(&ev[..16]).is_none());
    assert_eq!(a.push(&ev[16..]).unwrap(), ev);
}

/// Runs against the real Broadcom file when BCM_HEX points to it.
#[test]
fn real_hex_file() {
    let Ok(path) = std::env::var("BCM_HEX") else {
        eprintln!("BCM_HEX not set, skipping");
        return;
    };
    let data = std::fs::read(&path).unwrap();
    let cmds = write_ram_commands(&data).unwrap();
    let build = build_number_from_filename(&path);
    eprintln!("{} Write_RAM commands, build {:?}", cmds.len(), build);
    assert!(cmds.iter().all(|c| c.len() <= 3 + 255));
    let mut dl = Downloader::new(Config::default(), cmds.clone(), build);
    let mut chip = FakeChip::new(0x0000, build.unwrap_or(0));
    let out = run(&mut dl, &mut chip);
    assert!(matches!(out, Outcome::Patched { .. }), "{out:?}");
    let payload: usize = cmds.iter().map(|c| c.len() - 7).sum();
    eprintln!("{payload} payload bytes, {} distinct RAM addresses", chip.ram.len());
    assert!(chip.ram.len() <= payload);
}
