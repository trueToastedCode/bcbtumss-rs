//! Structural model of a Broadcom BCM20702 patchram image (`.hex`).
//!
//! An image is a set of RAM writes (Intel HEX → HCI Write_RAM). On the
//! BCM20702A1 they fall into two kinds of regions:
//!
//! * the **config area** at [`CONFIG_BASE`]: a list of TLV entries
//!   `[tag:u8][len:u16 LE][data]` terminated by tag `0xFE`, interpreted by the
//!   ROM when Launch_RAM runs. Tag `0x08` entries are **ROM patches** (see
//!   [`Patch`]); the rest are configuration (device name, register init
//!   tables, RF calibration, ...).
//! * **blobs**: other RAM ranges with code/data the patches call into.
//!
//! [`FwImage::parse_hex`] and [`FwImage::to_ram`] / [`FwImage::to_hex`] are
//! exact inverses at RAM level (verified by the round-trip test against the
//! real Broadcom file).

use std::collections::BTreeMap;
use std::fmt;

pub mod elf;
pub mod thumb;

/// Where the BCM20702A1 ROM expects the config TLVs.
pub const CONFIG_BASE: u32 = 0x0009_0000;
pub const TAG_PATCH: u8 = 0x08;
pub const TAG_END: u8 = 0xFE;
pub const TAG_DEVICE_NAME: u8 = 0x41;

#[derive(Debug)]
pub enum Error {
    Hex(bcm_patchram::HexError),
    NoConfigArea,
    TruncatedEntry { offset: u32 },
    BadPatchEntry { offset: u32 },
    MissingEnd,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

/// A ROM patch slot (config tag 0x08).
///
/// Layout of the entry data:
/// ```text
/// [slot:u8][rom_addr:u32][insn:4 bytes][code_len:u16][code_addr:u32][code: code_len bytes]
/// ```
/// The patchram hardware substitutes the 4 bytes at `rom_addr` with `insn`
/// (normally a Thumb-2 `BL code_addr`); the ROM loader copies `code` to
/// `code_addr` when the patch is launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    pub slot: u8,
    pub rom_addr: u32,
    pub insn: [u8; 4],
    pub code_addr: u32,
    pub code: Vec<u8>,
}

impl Patch {
    pub fn parse(d: &[u8]) -> Option<Self> {
        if d.len() < 15 {
            return None;
        }
        let code_len = u16::from_le_bytes([d[9], d[10]]) as usize;
        if d.len() != 15 + code_len {
            return None;
        }
        Some(Patch {
            slot: d[0],
            rom_addr: u32::from_le_bytes(d[1..5].try_into().unwrap()),
            insn: d[5..9].try_into().unwrap(),
            code_addr: u32::from_le_bytes(d[11..15].try_into().unwrap()),
            code: d[15..].to_vec(),
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(15 + self.code.len());
        v.push(self.slot);
        v.extend_from_slice(&self.rom_addr.to_le_bytes());
        v.extend_from_slice(&self.insn);
        v.extend_from_slice(&(self.code.len() as u16).to_le_bytes());
        v.extend_from_slice(&self.code_addr.to_le_bytes());
        v.extend_from_slice(&self.code);
        v
    }

    /// If `insn` is a Thumb-2 BL/B.W, its absolute target.
    pub fn branch_target(&self) -> Option<thumb::Branch> {
        thumb::decode_bl_bw(self.rom_addr, self.insn)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Patch(Patch),
    Config { tag: u8, data: Vec<u8> },
}

impl Entry {
    pub fn tag(&self) -> u8 {
        match self {
            Entry::Patch(_) => TAG_PATCH,
            Entry::Config { tag, .. } => *tag,
        }
    }
    pub fn data(&self) -> Vec<u8> {
        match self {
            Entry::Patch(p) => p.encode(),
            Entry::Config { data, .. } => data.clone(),
        }
    }
    /// u32 values inside the entry that point into patch RAM – entries that
    /// reference our code must be regenerated, the rest is plain config.
    pub fn ram_pointers(&self) -> Vec<u32> {
        let d = self.data();
        let mut v = Vec::new();
        for w in d.windows(4) {
            let x = u32::from_le_bytes(w.try_into().unwrap());
            if (0x0009_0000..0x000A_0000).contains(&(x & !1)) {
                v.push(x);
            }
        }
        v
    }
}

/// Contiguous RAM range outside the config area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    pub addr: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FwImage {
    pub entries: Vec<Entry>,
    pub blobs: Vec<Blob>,
}

/// Final RAM contents produced by a list of Write_RAM commands.
pub fn ram_from_commands(cmds: &[Vec<u8>]) -> BTreeMap<u32, u8> {
    let mut ram = BTreeMap::new();
    for c in cmds {
        let addr = u32::from_le_bytes(c[3..7].try_into().unwrap());
        for (i, b) in c[7..].iter().enumerate() {
            ram.insert(addr + i as u32, *b);
        }
    }
    ram
}

impl FwImage {
    pub fn parse_hex(hex: &[u8]) -> Result<Self, Error> {
        let cmds = bcm_patchram::write_ram_commands(hex).map_err(Error::Hex)?;
        Self::from_ram(&ram_from_commands(&cmds))
    }

    pub fn from_ram(ram: &BTreeMap<u32, u8>) -> Result<Self, Error> {
        if !ram.contains_key(&CONFIG_BASE) {
            return Err(Error::NoConfigArea);
        }
        let byte = |a: u32| ram.get(&a).copied();
        let mut entries = Vec::new();
        let mut a = CONFIG_BASE;
        loop {
            let (Some(tag), Some(l0), Some(l1)) = (byte(a), byte(a + 1), byte(a + 2)) else {
                return Err(Error::MissingEnd);
            };
            let len = u16::from_le_bytes([l0, l1]) as u32;
            let mut data = Vec::with_capacity(len as usize);
            for i in 0..len {
                data.push(byte(a + 3 + i).ok_or(Error::TruncatedEntry { offset: a })?);
            }
            if tag == TAG_END {
                entries.push(Entry::Config { tag, data });
                a += 3 + len;
                break;
            }
            entries.push(if tag == TAG_PATCH {
                Entry::Patch(Patch::parse(&data).ok_or(Error::BadPatchEntry { offset: a })?)
            } else {
                Entry::Config { tag, data }
            });
            a += 3 + len;
        }
        let config_end = a;

        let mut blobs: Vec<Blob> = Vec::new();
        for (&addr, &b) in ram.range(..CONFIG_BASE).chain(ram.range(config_end..)) {
            match blobs.last_mut() {
                Some(bl) if bl.addr + bl.data.len() as u32 == addr => bl.data.push(b),
                _ => blobs.push(Blob { addr, data: vec![b] }),
            }
        }
        Ok(FwImage { entries, blobs })
    }

    pub fn config_bytes(&self) -> Vec<u8> {
        let mut v = Vec::new();
        for e in &self.entries {
            let d = e.data();
            v.push(e.tag());
            v.extend_from_slice(&(d.len() as u16).to_le_bytes());
            v.extend_from_slice(&d);
        }
        if self.entries.last().map(|e| e.tag()) != Some(TAG_END) {
            v.extend_from_slice(&[TAG_END, 0, 0]);
        }
        v
    }

    pub fn to_ram(&self) -> BTreeMap<u32, u8> {
        let mut ram = BTreeMap::new();
        for (i, b) in self.config_bytes().into_iter().enumerate() {
            ram.insert(CONFIG_BASE + i as u32, b);
        }
        for bl in &self.blobs {
            for (i, b) in bl.data.iter().enumerate() {
                ram.insert(bl.addr + i as u32, *b);
            }
        }
        ram
    }

    pub fn patches(&self) -> impl Iterator<Item = &Patch> {
        self.entries.iter().filter_map(|e| match e {
            Entry::Patch(p) => Some(p),
            _ => None,
        })
    }

    pub fn device_name(&self) -> Option<String> {
        self.entries.iter().find_map(|e| match e {
            Entry::Config { tag: TAG_DEVICE_NAME, data } => {
                Some(String::from_utf8_lossy(data.split(|&b| b == 0).next().unwrap_or(&[])).into_owned())
            }
            _ => None,
        })
    }

    /// Serialise as Intel HEX (config area first, then blobs), records of up
    /// to `chunk` bytes that never cross a 64 KiB boundary.
    pub fn to_hex(&self, chunk: usize) -> String {
        let ram = self.to_ram();
        let mut runs: Vec<(u32, Vec<u8>)> = Vec::new();
        for (&a, &b) in &ram {
            match runs.last_mut() {
                Some((s, d)) if *s + d.len() as u32 == a => d.push(b),
                _ => runs.push((a, vec![b])),
            }
        }
        // config area first (the ROM only reads it at launch, order is cosmetic)
        runs.sort_by_key(|(a, _)| if *a == CONFIG_BASE { 0 } else { 1 });
        let mut out = String::new();
        let mut ext: Option<u16> = None;
        let rec = |out: &mut String, kind: u8, addr: u16, data: &[u8]| {
            let mut bytes = vec![data.len() as u8, (addr >> 8) as u8, addr as u8, kind];
            bytes.extend_from_slice(data);
            let sum = bytes.iter().fold(0u8, |s, b| s.wrapping_add(*b));
            bytes.push(sum.wrapping_neg());
            out.push(':');
            for b in bytes {
                out.push_str(&format!("{b:02X}"));
            }
            out.push_str("\r\n");
        };
        for (start, data) in runs {
            let mut off = 0usize;
            while off < data.len() {
                let a = start + off as u32;
                let hi = (a >> 16) as u16;
                if ext != Some(hi) {
                    rec(&mut out, 0x04, 0, &hi.to_be_bytes());
                    ext = Some(hi);
                }
                let to_boundary = 0x1_0000 - (a & 0xFFFF) as usize;
                let n = chunk.min(data.len() - off).min(to_boundary);
                rec(&mut out, 0x00, a as u16, &data[off..off + n]);
                off += n;
            }
        }
        rec(&mut out, 0x01, 0, &[]);
        out
    }
}
