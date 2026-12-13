//! HCI constants, the fixed vendor commands used by bcbtums and event helpers.
//!
//! All byte sequences in this module were recovered from the stack-initialised
//! buffers in `bcbtums.sys!FUN_14000d1dc` (see docs/REVERSE_ENGINEERING.md).

use alloc::vec::Vec;

/// Broadcom vendor command: Download_Minidriver.
pub const OP_DOWNLOAD_MINIDRIVER: u16 = 0xFC2E;
/// Broadcom vendor command: Write_RAM (address LE32 + data).
pub const OP_WRITE_RAM: u16 = 0xFC4C;
/// Broadcom vendor command: Launch_RAM (address LE32).
pub const OP_LAUNCH_RAM: u16 = 0xFC4E;
/// Broadcom vendor command used by the "CM3 workaround" (undocumented).
pub const OP_CM3_FC4F: u16 = 0xFC4F;
/// Broadcom vendor command: Read_Verbose_Config_Version_Info.
pub const OP_READ_VERBOSE_CONFIG: u16 = 0xFC79;

/// HCI event code: Command Complete.
pub const EVT_COMMAND_COMPLETE: u8 = 0x0E;
/// HCI event code: vendor specific.
pub const EVT_VENDOR: u8 = 0xFF;

/// `79 FC 00` – Read_Verbose_Config_Version_Info, no parameters.
pub const CMD_READ_VERBOSE_CONFIG: [u8; 3] = [0x79, 0xFC, 0x00];
/// `2E FC 00` – Download_Minidriver, no parameters.
pub const CMD_DOWNLOAD_MINIDRIVER: [u8; 3] = [0x2E, 0xFC, 0x00];
/// `4E FC 04 FF FF FF FF` – Launch_RAM at 0xFFFFFFFF ("reset into patch").
pub const CMD_LAUNCH_RAM: [u8; 7] = [0x4E, 0xFC, 0x04, 0xFF, 0xFF, 0xFF, 0xFF];

/// CM3 workaround step 1: Write_RAM 0x00200470 <- 00 00 00 00.
pub const CMD_CM3_STEP1: [u8; 11] = [
    0x4C, 0xFC, 0x08, 0x70, 0x04, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00,
];
/// CM3 workaround step 2: vendor command 0xFC4F (14 parameter bytes).
pub const CMD_CM3_STEP2: [u8; 17] = [
    0x4F, 0xFC, 0x0E, 0x01, 0x00, 0xD4, 0x7E, 0x02, 0x00, 0x8E, 0xF0, 0x84, 0xBA, 0x00, 0x00,
    0x00, 0x00,
];
/// CM3 workaround step 3: Write_RAM 0x000B63E0 <- 20 bytes of Thumb code.
pub const CMD_CM3_STEP3: [u8; 27] = [
    0x4C, 0xFC, 0x18, 0xE0, 0x63, 0x0B, 0x00, 0x04, 0x20, 0xC5, 0xF8, 0x84, 0x03, 0x0F, 0xB4,
    0x4A, 0xF7, 0x44, 0xF8, 0x0F, 0xBC, 0x71, 0xF7, 0x74, 0xBD, 0x00, 0x00,
];

/// Vendor event sent by the controller once the launched patch is running:
/// `FF 02 1E 00`.
pub const EVT_PATCH_RUNNING: [u8; 4] = [0xFF, 0x02, 0x1E, 0x00];

/// Opcode of a serialised HCI command (`opcode_lo, opcode_hi, len, params..`).
pub fn command_opcode(cmd: &[u8]) -> u16 {
    if cmd.len() < 2 {
        return 0;
    }
    u16::from_le_bytes([cmd[0], cmd[1]])
}

/// Build a serialised HCI command.
pub fn build_command(opcode: u16, params: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(3 + params.len());
    v.extend_from_slice(&opcode.to_le_bytes());
    v.push(params.len() as u8);
    v.extend_from_slice(params);
    v
}

/// A parsed Command Complete event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandComplete<'a> {
    pub num_packets: u8,
    pub opcode: u16,
    pub status: u8,
    /// Return parameters after the status byte.
    pub ret: &'a [u8],
}

/// Parse an HCI event as Command Complete. Returns `None` for other events or
/// truncated buffers.
pub fn parse_command_complete(ev: &[u8]) -> Option<CommandComplete<'_>> {
    if ev.len() < 6 || ev[0] != EVT_COMMAND_COMPLETE {
        return None;
    }
    let plen = ev[1] as usize;
    if plen < 4 || ev.len() < 2 + plen {
        return None;
    }
    Some(CommandComplete {
        num_packets: ev[2],
        opcode: u16::from_le_bytes([ev[3], ev[4]]),
        status: ev[5],
        ret: &ev[6..2 + plen],
    })
}

/// Firmware information returned by Read_Verbose_Config_Version_Info.
///
/// bcbtums only uses `build`, read as LE16 at event offset 10 (i.e. return
/// parameter offset 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerboseConfig {
    pub chip_id: u8,
    pub target_id: u8,
    pub build_base: u16,
    pub build: u16,
}

pub fn parse_verbose_config(cc: &CommandComplete<'_>) -> Option<VerboseConfig> {
    if cc.opcode != OP_READ_VERBOSE_CONFIG || cc.ret.len() < 6 {
        return None;
    }
    Some(VerboseConfig {
        chip_id: cc.ret[0],
        target_id: cc.ret[1],
        build_base: u16::from_le_bytes([cc.ret[2], cc.ret[3]]),
        build: u16::from_le_bytes([cc.ret[4], cc.ret[5]]),
    })
}

/// Reassembles HCI events that the USB interrupt endpoint may deliver split
/// across several transfers (max packet size is 16 bytes on BCM20702).
#[derive(Default)]
pub struct EventAssembler {
    buf: Vec<u8>,
}

impl EventAssembler {
    pub const fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Feed one interrupt-IN transfer. Returns a complete event once enough
    /// bytes have arrived (any surplus bytes are discarded).
    pub fn push(&mut self, chunk: &[u8]) -> Option<Vec<u8>> {
        self.buf.extend_from_slice(chunk);
        if self.buf.len() >= 2 {
            let need = 2 + self.buf[1] as usize;
            if self.buf.len() >= need {
                let mut ev = core::mem::take(&mut self.buf);
                ev.truncate(need);
                return Some(ev);
            }
        }
        None
    }
}
