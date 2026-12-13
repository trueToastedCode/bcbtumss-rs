//! Broadcom BCM20702 "patchram" support, re-implemented from the behaviour of
//! Broadcom's `bcbtums.sys` (v12.0.1.1012) Windows filter driver.
//!
//! The crate is `no_std` + `alloc` so the exact same logic runs inside the
//! kernel-mode driver and in host-side unit tests / the CLI simulator.
//!
//! * [`ihex`]     – Intel HEX parser that turns the `.hex` file into HCI
//!                  `Write_RAM` (0xFC4C) commands, byte-identical to bcbtums.
//! * [`hci`]      – HCI opcodes, fixed vendor commands and event helpers.
//! * [`download`] – transport-agnostic download state machine (mirrors the
//!                  state machine at `bcbtums.sys!0x14000d1dc`).

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod download;
pub mod hci;
pub mod ihex;

pub use download::{Action, Downloader, Input, Outcome, Transport};
pub use ihex::{build_number_from_filename, write_ram_commands, HexError};

/// Errors produced by the download state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The hex file could not be parsed.
    Hex(HexError),
    /// A Command Complete event reported a non-zero status.
    CommandFailed { opcode: u16, status: u8 },
    /// The controller answered with a Command Complete for another opcode.
    UnexpectedOpcode { expected: u16, got: u16 },
    /// The controller sent an event that could not be parsed.
    MalformedEvent,
    /// No event arrived in time.
    Timeout { opcode: u16 },
    /// The transport failed to send a command (NTSTATUS / OS error code).
    SendFailed { opcode: u16, code: i32 },
    /// Too many unrelated events while waiting for a response.
    TooManyUnexpectedEvents,
}

impl From<HexError> for Error {
    fn from(e: HexError) -> Self {
        Error::Hex(e)
    }
}
