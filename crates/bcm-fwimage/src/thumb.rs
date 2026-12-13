//! Minimal Thumb-2 helpers for patch instructions (BL / B.W encode/decode).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchKind {
    /// `BL` – call, returns to the instruction after the patched one.
    Bl,
    /// `B.W` – unconditional jump.
    BW,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Branch {
    pub kind: BranchKind,
    pub target: u32,
}

/// Decode a 32-bit Thumb-2 `BL` or `B.W` (encoding T4) located at `pc`.
/// `insn` is the little-endian byte image (two halfwords).
pub fn decode_bl_bw(pc: u32, insn: [u8; 4]) -> Option<Branch> {
    let h1 = u16::from_le_bytes([insn[0], insn[1]]) as u32;
    let h2 = u16::from_le_bytes([insn[2], insn[3]]) as u32;
    if h1 >> 11 != 0b11110 {
        return None;
    }
    let kind = match (h2 >> 12) & 0b1101 {
        0b1101 => BranchKind::Bl,
        0b1001 => BranchKind::BW,
        _ => return None,
    };
    let s = (h1 >> 10) & 1;
    let imm10 = h1 & 0x3FF;
    let j1 = (h2 >> 13) & 1;
    let j2 = (h2 >> 11) & 1;
    let imm11 = h2 & 0x7FF;
    let i1 = !(j1 ^ s) & 1;
    let i2 = !(j2 ^ s) & 1;
    let mut off = (s << 24) | (i1 << 23) | (i2 << 22) | (imm10 << 12) | (imm11 << 1);
    if s == 1 {
        off |= 0xFE00_0000; // sign-extend 25 bits
    }
    Some(Branch { kind, target: pc.wrapping_add(4).wrapping_add(off) })
}

/// Encode `BL`/`B.W` from `pc` to `target` (both Thumb, even addresses).
pub fn encode_bl_bw(kind: BranchKind, pc: u32, target: u32) -> Option<[u8; 4]> {
    let off = target.wrapping_sub(pc.wrapping_add(4)) as i32;
    if off & 1 != 0 || !(-(1 << 24)..(1 << 24)).contains(&off) {
        return None;
    }
    let off = off as u32;
    let s = (off >> 24) & 1;
    let i1 = (off >> 23) & 1;
    let i2 = (off >> 22) & 1;
    let imm10 = (off >> 12) & 0x3FF;
    let imm11 = (off >> 1) & 0x7FF;
    let j1 = (!(i1 ^ s)) & 1;
    let j2 = (!(i2 ^ s)) & 1;
    let h1 = 0xF000 | (s << 10) | imm10;
    let top = match kind {
        BranchKind::Bl => 0xD000,
        BranchKind::BW => 0x9000,
    };
    let h2 = top | (j1 << 13) | (j2 << 11) | imm11;
    let a = (h1 as u16).to_le_bytes();
    let b = (h2 as u16).to_le_bytes();
    Some([a[0], a[1], b[0], b[1]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_broadcom_slot0() {
        // slot 0: ROM 0x11850 -> BL 0x9427C
        let b = decode_bl_bw(0x0001_1850, [0x82, 0xF0, 0x14, 0xFD]).unwrap();
        assert_eq!(b, Branch { kind: BranchKind::Bl, target: 0x0009_427C });
        assert_eq!(encode_bl_bw(BranchKind::Bl, 0x0001_1850, 0x0009_427C), Some([0x82, 0xF0, 0x14, 0xFD]));
    }

    #[test]
    fn roundtrip_backwards() {
        for (pc, t) in [(0x9_4000u32, 0x1_0000u32), (0x100, 0x9_9998), (0x4_CCA4, 0x4_CCA0)] {
            for k in [BranchKind::Bl, BranchKind::BW] {
                let e = encode_bl_bw(k, pc, t).unwrap();
                assert_eq!(decode_bl_bw(pc, e), Some(Branch { kind: k, target: t }));
            }
        }
    }
}
