//! Fixes of ROM bugs, re-implemented by us from our own analysis of the ROM.
//!
//! Each fix documents what the ROM does, what the Bluetooth Core
//! specification requires, and what we change. Simple fixes replace a
//! single ROM word (two Thumb instructions) through a patch slot without any
//! code ("word patches"); `bcmfw build --rom` checks the original word.

/// One direct ROM word replacement.
#[repr(C)]
pub struct Word {
    pub rom_addr: u32,
    /// the ROM's bytes at rom_addr (memory order), verified at build time
    pub original: [u8; 4],
    /// replacement bytes (memory order)
    pub value: [u8; 4],
}

/// Thumb-1 `movs rd, #imm8` (format 3, op 00).
const fn movs(rd: u8, imm: u8) -> [u8; 2] {
    [imm, 0x20 | rd]
}

/// Thumb-1 `adds rd, #imm8` (format 3, op 10).
const fn adds(rd: u8, imm: u8) -> [u8; 2] {
    [imm, 0x30 | rd]
}

const fn pair(a: [u8; 2], b: [u8; 2]) -> [u8; 4] {
    [a[0], a[1], b[0], b[1]]
}

#[used]
#[unsafe(link_section = ".bcbtums.words")]
static WORDS: [Word; 1] = [
    // ---------------------------------------------------------------------
    // LE connection parameters: Peripheral (slave) latency upper bound.
    //
    // ROM 0x4638C `le_conn_params_valid(int_min, int_max, latency, timeout,
    // ce_min, ce_max)` is used by HCI_LE_Create_Connection (via 0x4647E)
    // and HCI_LE_Connection_Update (via 0x46772); a false result gives
    // status 0x12 (Invalid HCI Command Parameters). Its latency check is
    //     movs r3, #0xFF ; adds r3, #0xF5   -> r3 = 0x1F4 (500)
    //     cmp  r6, r3    ; bhi invalid
    // i.e. latency 500 is accepted. Core spec v4.0 Vol 2 Part E 7.8.12:
    // Conn_Latency range 0x0000-0x01F3 (499). Building the limit as
    // 0xFE + 0xF5 = 0x1F3 rejects 500 as the specification requires.
    // ---------------------------------------------------------------------
    Word {
        rom_addr: 0x0004_63A4,
        original: pair(movs(3, 0xFF), adds(3, 0xF5)),
        value: pair(movs(3, 0xFE), adds(3, 0xF5)),
    },
];
