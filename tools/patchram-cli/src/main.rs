//! patchram-cli – inspect Broadcom patchram .hex files and convert them.
//!
//!   patchram-cli info <file.hex>            summary of records / address ranges
//!   patchram-cli dump <file.hex>            print every HCI command in hex
//!   patchram-cli hcd  <file.hex> <out.hcd>  write a Linux btbcm-compatible .hcd
//!   patchram-cli simulate <file.hex> [--cm3] run the download state machine
//!                                            against a simulated controller

use std::process::ExitCode;

use bcm_patchram::download::Config;
use bcm_patchram::hci::*;
use bcm_patchram::*;

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  patchram-cli info <file.hex>\n  patchram-cli dump <file.hex>\n  \
         patchram-cli hcd <file.hex> <out.hcd>\n  patchram-cli simulate <file.hex> [--cm3]"
    );
    ExitCode::from(2)
}

fn load(path: &str) -> Result<Vec<Vec<u8>>, String> {
    let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    write_ram_commands(&data).map_err(|e| format!("{path}: {e:?}"))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(cmd), Some(path)) = (args.first(), args.get(1)) else {
        return usage();
    };
    let cmds = match load(path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    match cmd.as_str() {
        "info" => {
            let payload: usize = cmds.iter().map(|c| c.len() - 7).sum();
            println!("file            : {path}");
            println!("expected build  : {:?}", build_number_from_filename(path));
            println!("Write_RAM cmds  : {}", cmds.len());
            println!("payload bytes   : {payload}");
            // merge contiguous ranges
            let mut ranges: Vec<(u32, u32)> = Vec::new();
            for c in &cmds {
                let a = u32::from_le_bytes(c[3..7].try_into().unwrap());
                let e = a + (c.len() - 7) as u32;
                match ranges.last_mut() {
                    Some(r) if r.1 == a => r.1 = e,
                    _ => ranges.push((a, e)),
                }
            }
            println!("address ranges  :");
            for (a, e) in ranges {
                println!("  0x{a:08X}..0x{e:08X} ({} bytes)", e - a);
            }
        }
        "dump" => {
            for (i, c) in cmds.iter().enumerate() {
                println!("{i:4}: {}", hex(c));
            }
            println!("  + : {}", hex(&CMD_LAUNCH_RAM));
        }
        "hcd" => {
            let Some(out) = args.get(2) else { return usage() };
            let mut v: Vec<u8> = cmds.concat();
            v.extend_from_slice(&CMD_LAUNCH_RAM);
            if let Err(e) = std::fs::write(out, &v) {
                eprintln!("error: {out}: {e}");
                return ExitCode::FAILURE;
            }
            println!("wrote {} bytes to {out}", v.len());
        }
        "simulate" => {
            let cfg = Config {
                use_cm3_workaround: args.iter().any(|a| a == "--cm3"),
                ..Config::default()
            };
            let expected = build_number_from_filename(path);
            let mut dl = Downloader::new(cfg, cmds, expected);
            let mut pending: std::collections::VecDeque<Vec<u8>> = Default::default();
            let mut launched = false;
            let mut act = dl.start();
            loop {
                act = match act {
                    Action::Send { transport, cmd } => {
                        let op = command_opcode(&cmd);
                        println!("-> {transport:?} {op:04X} ({} bytes)", cmd.len());
                        let mut ret = vec![];
                        if op == OP_READ_VERBOSE_CONFIG {
                            let b = if launched { expected.unwrap_or(1) } else { 0 };
                            ret = vec![2, 0x63, 0, 0];
                            ret.extend_from_slice(&b.to_le_bytes());
                        }
                        let mut ev = vec![0x0E, 4 + ret.len() as u8, 1];
                        ev.extend_from_slice(&op.to_le_bytes());
                        ev.push(0);
                        ev.extend_from_slice(&ret);
                        pending.push_back(ev);
                        if op == OP_LAUNCH_RAM {
                            launched = true;
                            pending.push_back(EVT_PATCH_RUNNING.to_vec());
                        }
                        dl.step(Input::Sent(Ok(())))
                    }
                    Action::ReadEvent { .. } => match pending.pop_front() {
                        Some(ev) => dl.step(Input::Event(&ev)),
                        None => dl.step(Input::Timeout),
                    },
                    Action::Sleep { ms } => {
                        println!("   sleep {ms} ms");
                        dl.step(Input::SleepDone)
                    }
                    Action::Finished(o) => {
                        println!("=> {o:?}");
                        break;
                    }
                };
            }
        }
        _ => return usage(),
    }
    ExitCode::SUCCESS
}
