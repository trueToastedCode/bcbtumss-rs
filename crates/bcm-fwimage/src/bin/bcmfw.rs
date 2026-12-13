//! bcmfw – inspect and build BCM20702A1 patchram images.
//!
//!   bcmfw info  <image.hex>
//!       list config entries, patch slots and code blobs
//!   bcmfw build --hw <broadcom.hex> --build <n> [--name <device name>] [--elf <chipfw.elf>] -o <out.hex>
//!       our own image: hardware/RF config tables taken from the Broadcom
//!       file, Broadcom's patches (tag 0x08), init hooks (0x0B) and code blobs
//!       dropped, our build number (tag 0x69) and optional device name (0x41).
//!       --elf adds our firmware: its loadable segments become RAM blobs and
//!       every `.bcbtums.hooks` entry (rom_addr, target) becomes a patch slot
//!       holding a Thumb `BL target` at rom_addr, and every `.bcbtums.words`
//!       entry (rom_addr, original, value) a slot replacing that ROM word.
//!       --rom <rom.bin> additionally checks that each replaced word still
//!       holds `original` (i.e. the patch matches this ROM).
//!       Name the output ..._<build>.hex so the driver's version check matches.

use std::process::ExitCode;

use bcm_fwimage::*;
use bcm_fwimage::thumb;

const TAG_INIT_HOOK: u8 = 0x0B;
const TAG_BUILD: u8 = 0x69;

fn usage() -> ExitCode {
    eprintln!("{}", include_str!("bcmfw.rs").lines().take_while(|l| l.starts_with("//!")).map(|l| l.get(4..).unwrap_or("")).collect::<Vec<_>>().join("\n"));
    ExitCode::from(2)
}

fn info(path: &str) -> Result<(), String> {
    let img = FwImage::parse_hex(&std::fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    println!("{path}");
    println!("  device name : {:?}", img.device_name());
    let build = img.entries.iter().find_map(|e| match e {
        Entry::Config { tag: TAG_BUILD, data } if data.len() == 2 => Some(u16::from_le_bytes([data[0], data[1]])),
        _ => None,
    });
    println!("  build (0x69): {build:?}");
    let mut tags = std::collections::BTreeMap::<u8, usize>::new();
    for e in &img.entries {
        *tags.entry(e.tag()).or_default() += 1;
    }
    println!("  entries     : {} {:?}", img.entries.len(), tags.iter().map(|(t, n)| format!("{t:02X}x{n}")).collect::<Vec<_>>());
    println!("  patches     : {}", img.patches().count());
    println!("  blobs       : {} ({} bytes)", img.blobs.len(), img.blobs.iter().map(|b| b.data.len()).sum::<usize>());
    println!("  config size : {} bytes", img.config_bytes().len());
    Ok(())
}

fn build(args: &[String]) -> Result<(), String> {
    let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let hw = get("--hw").ok_or("--hw <broadcom.hex> required")?;
    let out = get("-o").ok_or("-o <out.hex> required")?;
    let build: u16 = get("--build").ok_or("--build <n> required")?.parse().map_err(|_| "bad --build")?;
    if build == 0 || build > 0x0FFF {
        return Err("--build must be 1..4095 (the controller reports only 12 bits; HCI revision = 0x1000 | build)".into());
    }
    let name = get("--name");
    let src = FwImage::parse_hex(&std::fs::read(&hw).map_err(|e| format!("{hw}: {e}"))?).map_err(|e| e.to_string())?;

    let mut entries = Vec::new();
    let (mut kept, mut dropped) = (0, 0);
    for e in src.entries {
        match &e {
            Entry::Patch(_) => dropped += 1,
            Entry::Config { tag: TAG_INIT_HOOK, .. } => dropped += 1,
            Entry::Config { tag: TAG_END, .. } => {}
            Entry::Config { tag: TAG_BUILD, .. } => {
                entries.push(Entry::Config { tag: TAG_BUILD, data: build.to_le_bytes().to_vec() });
                kept += 1;
            }
            Entry::Config { tag: TAG_DEVICE_NAME, data } => {
                let data = match &name {
                    Some(n) => {
                        let mut d = n.as_bytes().to_vec();
                        d.push(0);
                        d
                    }
                    None => data.clone(),
                };
                entries.push(Entry::Config { tag: TAG_DEVICE_NAME, data });
                kept += 1;
            }
            _ => {
                entries.push(e);
                kept += 1;
            }
        }
    }
    let mut blobs = Vec::new();
    if let Some(elf_path) = get("--elf") {
        let elf = bcm_fwimage::elf::parse(&std::fs::read(&elf_path).map_err(|e| format!("{elf_path}: {e}"))?)?;
        let config_end = CONFIG_BASE + 0x1000; // config TLVs must stay below our code
        for s in &elf.segments {
            if s.addr < config_end || s.addr + s.data.len() as u32 > 0x000A_0000 {
                return Err(format!("segment {:#x}+{:#x} outside patch RAM", s.addr, s.data.len()));
            }
            blobs.push(Blob { addr: s.addr, data: s.data.clone() });
        }
        for (slot, h) in elf.hooks.iter().enumerate() {
            if h.rom_addr % 4 != 0 || h.rom_addr >= 0x0006_0000 {
                return Err(format!("hook at {:#x}: must be a 4-byte aligned ROM address", h.rom_addr));
            }
            let insn = thumb::encode_bl_bw(thumb::BranchKind::Bl, h.rom_addr, h.target & !1)
                .ok_or(format!("hook {:#x} -> {:#x}: BL out of range", h.rom_addr, h.target))?;
            entries.push(Entry::Patch(Patch { slot: slot as u8, rom_addr: h.rom_addr, insn, code_addr: 0, code: vec![] }));
            println!("  hook slot {slot:3}: ROM {:#07x} -> BL {:#07x}", h.rom_addr, h.target & !1);
        }
        let rom = match get("--rom") {
            Some(p) => Some(std::fs::read(&p).map_err(|e| format!("{p}: {e}"))?),
            None => None,
        };
        let mut used: Vec<u32> = elf.hooks.iter().map(|h| h.rom_addr).collect();
        for (i, w) in elf.words.iter().enumerate() {
            let slot = elf.hooks.len() + i;
            if w.rom_addr % 4 != 0 || w.rom_addr >= 0x0006_0000 || used.contains(&w.rom_addr) {
                return Err(format!("word patch at {:#x}: must be a unique 4-byte aligned ROM address", w.rom_addr));
            }
            used.push(w.rom_addr);
            if let Some(rom) = &rom {
                let a = w.rom_addr as usize;
                if rom.get(a..a + 4) != Some(&w.original[..]) {
                    return Err(format!("word patch at {:#x}: ROM holds {:02x?}, expected {:02x?}", w.rom_addr, rom.get(a..a + 4), w.original));
                }
            }
            entries.push(Entry::Patch(Patch { slot: slot as u8, rom_addr: w.rom_addr, insn: w.value, code_addr: 0, code: vec![] }));
            println!(
                "  word slot {slot:3}: ROM {:#07x} {:02x?} -> {:02x?}{}",
                w.rom_addr,
                w.original,
                w.value,
                if rom.is_some() { " (checked)" } else { "" }
            );
        }
        let code: usize = elf.segments.iter().map(|s| s.data.len()).sum();
        println!("  code: {code} bytes in {} segment(s) from {elf_path}", elf.segments.len());
    }
    entries.push(Entry::Config { tag: TAG_END, data: vec![] });
    let img = FwImage { entries, blobs };
    if img.config_bytes().len() > 0x1000 {
        return Err("config area exceeds 4 KiB".into());
    }
    std::fs::write(&out, img.to_hex(0xF0)).map_err(|e| format!("{out}: {e}"))?;
    println!("{out}: kept {kept} hw/config entries from {hw}, dropped {dropped} (patches/hooks), build {build}");
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(|s| s.as_str()) {
        Some("info") if args.len() > 1 => info(&args[1]),
        Some("build") => build(&args[1..]),
        _ => return usage(),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
