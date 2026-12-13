//! Intel HEX → HCI `Write_RAM` conversion.
//!
//! Behaviour mirrors `bcbtums.sys!FUN_14000c8d8`:
//! * record type `00` (data)    → one `Write_RAM` command:
//!   `4C FC <len+4> <addr LE32> <data..>`, where `addr = (ext << 16) | rec_addr`
//! * record type `04` (extended linear address) → updates `ext`
//! * record type `01` (EOF)     → stops parsing
//! * any other record type      → error (bcbtums fails with STATUS_INVALID_PARAMETER-ish)
//! * every record's checksum is verified.

use alloc::vec::Vec;

use crate::hci::OP_WRITE_RAM;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HexError {
    /// Line `line` (1-based) does not start with ':' or has odd/invalid hex.
    BadSyntax { line: usize },
    /// The record is shorter than its byte count says.
    Truncated { line: usize },
    /// Checksum mismatch.
    BadChecksum { line: usize },
    /// Unsupported record type (only 00, 01, 04 are accepted, like bcbtums).
    UnsupportedRecord { line: usize, kind: u8 },
    /// Data record too long for one HCI command (params are limited to 255 bytes).
    RecordTooLong { line: usize },
    /// No EOF record found.
    MissingEof,
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn decode_line(line: &[u8], lineno: usize, out: &mut Vec<u8>) -> Result<(), HexError> {
    out.clear();
    if line.first() != Some(&b':') || (line.len() - 1) % 2 != 0 {
        return Err(HexError::BadSyntax { line: lineno });
    }
    for pair in line[1..].chunks_exact(2) {
        let hi = hex_val(pair[0]).ok_or(HexError::BadSyntax { line: lineno })?;
        let lo = hex_val(pair[1]).ok_or(HexError::BadSyntax { line: lineno })?;
        out.push(hi << 4 | lo);
    }
    Ok(())
}

/// One decoded Intel HEX record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record<'a> {
    pub kind: u8,
    pub addr: u16,
    pub data: &'a [u8],
}

/// Parse `hex` and call `f` for every record until (and excluding) EOF.
pub fn for_each_record(
    hex: &[u8],
    mut f: impl FnMut(usize, Record<'_>) -> Result<(), HexError>,
) -> Result<(), HexError> {
    let mut buf = Vec::with_capacity(300);
    for (idx, raw) in hex.split(|&b| b == b'\n').enumerate() {
        let lineno = idx + 1;
        // trim CR / whitespace
        let mut line = raw;
        while let Some((&last, rest)) = line.split_last() {
            if last == b'\r' || last == b' ' || last == b'\t' {
                line = rest;
            } else {
                break;
            }
        }
        while let Some((&first, rest)) = line.split_first() {
            if first == b' ' || first == b'\t' || first == 0xEF || first == 0xBB || first == 0xBF {
                line = rest; // also strips a UTF-8 BOM
            } else {
                break;
            }
        }
        if line.is_empty() {
            continue;
        }
        decode_line(line, lineno, &mut buf)?;
        if buf.len() < 5 {
            return Err(HexError::Truncated { line: lineno });
        }
        let count = buf[0] as usize;
        if buf.len() < 5 + count {
            return Err(HexError::Truncated { line: lineno });
        }
        let sum = buf[..5 + count].iter().fold(0u8, |a, b| a.wrapping_add(*b));
        if sum != 0 {
            return Err(HexError::BadChecksum { line: lineno });
        }
        let rec = Record {
            kind: buf[3],
            addr: u16::from_be_bytes([buf[1], buf[2]]),
            data: &buf[4..4 + count],
        };
        if rec.kind == 0x01 {
            return Ok(());
        }
        f(lineno, rec)?;
    }
    Err(HexError::MissingEof)
}

/// Convert a Broadcom patchram `.hex` file into the list of serialised HCI
/// `Write_RAM` commands, in file order.
pub fn write_ram_commands(hex: &[u8]) -> Result<Vec<Vec<u8>>, HexError> {
    let mut cmds = Vec::new();
    let mut ext: u16 = 0;
    for_each_record(hex, |line, rec| {
        match rec.kind {
            0x00 => {
                if rec.data.len() > 255 - 4 {
                    return Err(HexError::RecordTooLong { line });
                }
                let addr = (u32::from(ext) << 16) | u32::from(rec.addr);
                let mut cmd = Vec::with_capacity(7 + rec.data.len());
                cmd.extend_from_slice(&OP_WRITE_RAM.to_le_bytes());
                cmd.push((rec.data.len() + 4) as u8);
                cmd.extend_from_slice(&addr.to_le_bytes());
                cmd.extend_from_slice(rec.data);
                cmds.push(cmd);
            }
            0x04 => {
                if rec.data.len() != 2 {
                    return Err(HexError::Truncated { line });
                }
                ext = u16::from_be_bytes([rec.data[0], rec.data[1]]);
            }
            kind => return Err(HexError::UnsupportedRecord { line, kind }),
        }
        Ok(())
    })?;
    Ok(cmds)
}

/// bcbtums derives the expected firmware build number from the file name:
/// the last dot-separated numeric field before the extension, e.g.
/// `BCM20702A1_001.002.014.1502.1780.hex` → `1780`.
pub fn build_number_from_filename(name: &str) -> Option<u16> {
    // strip directory components (either separator)
    let base = name.rsplit(['\\', '/']).next().unwrap_or(name);
    let stem = match base.rfind('.') {
        Some(i) => &base[..i],
        None => base,
    };
    let last = stem.rsplit('.').next()?;
    if last.is_empty() || last.len() > 5 || !last.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    last.parse::<u32>().ok().and_then(|v| u16::try_from(v).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: &[u8] = b":020000040009F1\r\n\
:0400100001020304E2\r\n\
:00000001FF\r\n";

    #[test]
    fn converts_records() {
        let cmds = write_ram_commands(SMALL).unwrap();
        assert_eq!(cmds.len(), 1);
        // addr = 0x0009_0010
        assert_eq!(
            cmds[0],
            [0x4C, 0xFC, 0x08, 0x10, 0x00, 0x09, 0x00, 0x01, 0x02, 0x03, 0x04]
        );
    }

    #[test]
    fn rejects_bad_checksum() {
        let bad = b":0400100001020304E3\n:00000001FF\n";
        assert_eq!(
            write_ram_commands(bad),
            Err(HexError::BadChecksum { line: 1 })
        );
    }

    #[test]
    fn rejects_unknown_type() {
        let bad = b":0400000500000000F7\n:00000001FF\n";
        assert!(matches!(
            write_ram_commands(bad),
            Err(HexError::UnsupportedRecord { kind: 5, .. })
        ));
    }

    #[test]
    fn needs_eof() {
        assert_eq!(
            write_ram_commands(b":0400100001020304E2\n"),
            Err(HexError::MissingEof)
        );
    }

    #[test]
    fn build_from_name() {
        assert_eq!(
            build_number_from_filename("BCM20702A1_001.002.014.1502.1780.hex"),
            Some(1780)
        );
        assert_eq!(
            build_number_from_filename(r"C:\x\BCM4356A2_001.003.015.0097.0303.hex"),
            Some(303)
        );
        assert_eq!(build_number_from_filename("patch.hex"), None);
    }
}
