//! Minimal ELF32 little-endian reader for chipfw images: loadable segments and
//! the `.bcbtums.hooks` and `.bcbtums.words` tables.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub addr: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookDecl {
    pub rom_addr: u32,
    /// Thumb target (bit 0 set by the linker for Thumb functions).
    pub target: u32,
}

/// Direct replacement of one 4-byte-aligned ROM word (no code), e.g. a
/// changed constant. `original` documents/verifies what is replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WordDecl {
    pub rom_addr: u32,
    pub original: [u8; 4],
    pub value: [u8; 4],
}

pub struct Elf {
    pub segments: Vec<Segment>,
    pub hooks: Vec<HookDecl>,
    pub words: Vec<WordDecl>,
    pub entry: u32,
}

fn u16_at(b: &[u8], o: usize) -> Result<u16, String> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or_else(|| format!("ELF truncated at {o:#x}"))
}
fn u32_at(b: &[u8], o: usize) -> Result<u32, String> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| format!("ELF truncated at {o:#x}"))
}

pub fn parse(b: &[u8]) -> Result<Elf, String> {
    if b.get(0..4) != Some(b"\x7fELF") || b[4] != 1 || b[5] != 1 {
        return Err("not an ELF32 little-endian file".into());
    }
    if u16_at(b, 18)? != 40 {
        return Err("not an ARM ELF".into());
    }
    let entry = u32_at(b, 24)?;
    let phoff = u32_at(b, 28)? as usize;
    let shoff = u32_at(b, 32)? as usize;
    let phentsize = u16_at(b, 42)? as usize;
    let phnum = u16_at(b, 44)? as usize;
    let shentsize = u16_at(b, 46)? as usize;
    let shnum = u16_at(b, 48)? as usize;
    let shstrndx = u16_at(b, 50)? as usize;

    let mut segments = Vec::new();
    for i in 0..phnum {
        let p = phoff + i * phentsize;
        let (ptype, off, paddr, filesz) = (u32_at(b, p)?, u32_at(b, p + 4)? as usize, u32_at(b, p + 12)?, u32_at(b, p + 16)? as usize);
        if ptype == 1 && filesz > 0 {
            let data = b.get(off..off + filesz).ok_or("segment outside file")?.to_vec();
            segments.push(Segment { addr: paddr, data });
        }
    }

    let sh = |i: usize| shoff + i * shentsize;
    let stroff = u32_at(b, sh(shstrndx) + 16)? as usize;
    let mut hooks = Vec::new();
    let mut words = Vec::new();
    let bytes4 = |o: usize| -> Result<[u8; 4], String> {
        b.get(o..o + 4).map(|s| s.try_into().unwrap()).ok_or_else(|| format!("ELF truncated at {o:#x}"))
    };
    for i in 0..shnum {
        let s = sh(i);
        let name_off = stroff + u32_at(b, s)? as usize;
        let end = b[name_off..].iter().position(|&c| c == 0).ok_or("bad section name")?;
        if &b[name_off..name_off + end] == b".bcbtums.hooks" {
            let (off, size) = (u32_at(b, s + 16)? as usize, u32_at(b, s + 20)? as usize);
            for k in (0..size).step_by(8) {
                hooks.push(HookDecl { rom_addr: u32_at(b, off + k)?, target: u32_at(b, off + k + 4)? });
            }
        }
        if &b[name_off..name_off + end] == b".bcbtums.words" {
            let (off, size) = (u32_at(b, s + 16)? as usize, u32_at(b, s + 20)? as usize);
            for k in (0..size).step_by(12) {
                words.push(WordDecl { rom_addr: u32_at(b, off + k)?, original: bytes4(off + k + 4)?, value: bytes4(off + k + 8)? });
            }
        }
    }
    Ok(Elf { segments, hooks, words, entry })
}
