//! Transport-agnostic firmware download state machine.
//!
//! This mirrors `bcbtums.sys!FUN_14000d1dc` (states 0..10 in the original):
//!
//! ```text
//!  Start ─► FC79 (version) ──build == file build──► AlreadyCurrent
//!                 │ (differs)
//!                 ├─ UseCM3Workaround ─► CM3 1 ─► CM3 2 ─► CM3 3 ─┐
//!                 ▼                                              │
//!            FC2E Download_Minidriver ◄──────────────────────────┘
//!                 ▼ (wait 100 ms)
//!            FC4C Write_RAM × N   (bulk-OUT pipe in bcbtums)
//!                 ▼
//!            FC4E Launch_RAM(0xFFFFFFFF)
//!                 ▼
//!            wait vendor event FF 02 1E 00 ("patch running")
//!                 ▼
//!            FC79 again → Patched { from, to }
//! ```
//!
//! The driver (or a simulator) runs it like this:
//!
//! ```ignore
//! let mut act = dl.start();
//! loop {
//!     act = match act {
//!         Action::Send { transport, cmd } => dl.step(Input::Sent(send(transport, &cmd))),
//!         Action::ReadEvent { timeout_ms } => match read_event(timeout_ms) {
//!             Some(ev) => dl.step(Input::Event(&ev)),
//!             None => dl.step(Input::Timeout),
//!         },
//!         Action::Sleep { ms } => { sleep(ms); dl.step(Input::SleepDone) }
//!         Action::Finished(outcome) => break outcome,
//!     };
//! }
//! ```

use alloc::vec::Vec;

use crate::hci::{self, *};
use crate::Error;

/// Which USB path a command has to go through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// HCI command over the default control pipe (class request, bRequest 0).
    Control,
    /// HCI command written to the bulk-OUT (ACL) pipe. bcbtums uses this for
    /// the patch `Write_RAM` commands once the minidriver is running.
    Bulk,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Send { transport: Transport, cmd: Vec<u8> },
    ReadEvent { timeout_ms: u32 },
    Sleep { ms: u32 },
    Finished(Outcome),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input<'a> {
    /// Result of the previous `Send` (Err carries NTSTATUS / OS error).
    Sent(Result<(), i32>),
    Event(&'a [u8]),
    Timeout,
    SleepDone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The controller already runs the build named in the file; nothing sent.
    AlreadyCurrent { build: u16 },
    /// Patch downloaded and launched.
    Patched {
        from: u16,
        to: u16,
        /// Build derived from the file name, if any.
        expected: Option<u16>,
        commands: usize,
    },
    Failed { error: Error, stage: Stage },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    QueryVersion,
    Cm3(u8),
    Minidriver,
    WriteRam(usize),
    Launch,
    WaitRunning,
    Verify,
}

/// Tunables (defaults match bcbtums where it has a fixed value).
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Run the 3-command "UseCM3Workaround" sequence before the minidriver.
    pub use_cm3_workaround: bool,
    /// Transport for the patch Write_RAM commands (bcbtums: bulk).
    pub write_ram_transport: Transport,
    /// Delay after Download_Minidriver completes (bcbtums: 100 ms timer).
    pub minidriver_settle_ms: u32,
    /// How long to wait for each Command Complete.
    pub command_timeout_ms: u32,
    /// How long to wait for `FF 02 1E 00` after Launch_RAM.
    pub launch_timeout_ms: u32,
    /// Download even when the controller already reports the file's build.
    pub force: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            use_cm3_workaround: false,
            write_ram_transport: Transport::Bulk,
            minidriver_settle_ms: 100,
            command_timeout_ms: 2000,
            launch_timeout_ms: 3000,
            force: false,
        }
    }
}

const MAX_UNEXPECTED_EVENTS: u8 = 16;

pub struct Downloader {
    cfg: Config,
    cmds: Vec<Vec<u8>>,
    expected_build: Option<u16>,
    stage: Stage,
    waiting_opcode: u16,
    initial_build: u16,
    unexpected: u8,
    settling: bool,
}

impl Downloader {
    /// `cmds` are the serialised Write_RAM commands from
    /// [`crate::write_ram_commands`], `expected_build` comes from
    /// [`crate::build_number_from_filename`].
    pub fn new(cfg: Config, cmds: Vec<Vec<u8>>, expected_build: Option<u16>) -> Self {
        Self {
            cfg,
            cmds,
            expected_build,
            stage: Stage::QueryVersion,
            waiting_opcode: 0,
            initial_build: 0,
            unexpected: 0,
            settling: false,
        }
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    pub fn start(&mut self) -> Action {
        self.stage = Stage::QueryVersion;
        self.send(Transport::Control, CMD_READ_VERBOSE_CONFIG.to_vec())
    }

    fn send(&mut self, transport: Transport, cmd: Vec<u8>) -> Action {
        self.waiting_opcode = hci::command_opcode(&cmd);
        self.unexpected = 0;
        Action::Send { transport, cmd }
    }

    fn fail(&self, error: Error) -> Action {
        Action::Finished(Outcome::Failed { error, stage: self.stage })
    }

    fn read(&self) -> Action {
        let timeout_ms = if self.stage == Stage::WaitRunning {
            self.cfg.launch_timeout_ms
        } else {
            self.cfg.command_timeout_ms
        };
        Action::ReadEvent { timeout_ms }
    }

    fn ignore(&mut self) -> Action {
        self.unexpected += 1;
        if self.unexpected > MAX_UNEXPECTED_EVENTS {
            return self.fail(Error::TooManyUnexpectedEvents);
        }
        self.read()
    }

    fn start_minidriver(&mut self) -> Action {
        self.stage = Stage::Minidriver;
        self.send(Transport::Control, CMD_DOWNLOAD_MINIDRIVER.to_vec())
    }

    fn send_write_ram(&mut self, i: usize) -> Action {
        if i >= self.cmds.len() {
            self.stage = Stage::Launch;
            return self.send(Transport::Control, CMD_LAUNCH_RAM.to_vec());
        }
        self.stage = Stage::WriteRam(i);
        let cmd = self.cmds[i].clone();
        let t = self.cfg.write_ram_transport;
        self.send(t, cmd)
    }

    fn verify(&mut self) -> Action {
        self.stage = Stage::Verify;
        self.send(Transport::Control, CMD_READ_VERBOSE_CONFIG.to_vec())
    }

    pub fn step(&mut self, input: Input<'_>) -> Action {
        match input {
            Input::Sent(Ok(())) => self.read(),
            Input::Sent(Err(code)) => self.fail(Error::SendFailed {
                opcode: self.waiting_opcode,
                code,
            }),
            Input::SleepDone => {
                if self.settling {
                    self.settling = false;
                    self.send_write_ram(0)
                } else {
                    self.read()
                }
            }
            Input::Timeout => {
                if self.stage == Stage::WaitRunning {
                    // bcbtums would stall here; be lenient: the controller
                    // may simply not emit the vendor event. Check the version.
                    self.verify()
                } else {
                    self.fail(Error::Timeout { opcode: self.waiting_opcode })
                }
            }
            Input::Event(ev) => self.on_event(ev),
        }
    }

    fn on_event(&mut self, ev: &[u8]) -> Action {
        if self.stage == Stage::WaitRunning {
            if ev.len() >= 4 && ev[..4] == EVT_PATCH_RUNNING {
                return self.verify();
            }
            return self.ignore();
        }

        let Some(cc) = hci::parse_command_complete(ev) else {
            return self.ignore(); // e.g. vendor / num-completed-packets events
        };
        if cc.opcode != self.waiting_opcode {
            return self.ignore();
        }
        if cc.status != 0 {
            return self.fail(Error::CommandFailed { opcode: cc.opcode, status: cc.status });
        }

        match self.stage {
            Stage::QueryVersion => {
                let Some(vc) = hci::parse_verbose_config(&cc) else {
                    return self.fail(Error::MalformedEvent);
                };
                self.initial_build = vc.build;
                if !self.cfg.force && self.expected_build == Some(vc.build) {
                    return Action::Finished(Outcome::AlreadyCurrent { build: vc.build });
                }
                if self.cfg.use_cm3_workaround {
                    self.stage = Stage::Cm3(1);
                    self.send(Transport::Control, CMD_CM3_STEP1.to_vec())
                } else {
                    self.start_minidriver()
                }
            }
            Stage::Cm3(1) => {
                self.stage = Stage::Cm3(2);
                self.send(Transport::Control, CMD_CM3_STEP2.to_vec())
            }
            Stage::Cm3(2) => {
                self.stage = Stage::Cm3(3);
                self.send(Transport::Control, CMD_CM3_STEP3.to_vec())
            }
            Stage::Cm3(_) => self.start_minidriver(),
            Stage::Minidriver => {
                self.settling = true;
                Action::Sleep { ms: self.cfg.minidriver_settle_ms }
            }
            Stage::WriteRam(i) => self.send_write_ram(i + 1),
            Stage::Launch => {
                self.stage = Stage::WaitRunning;
                self.unexpected = 0;
                self.read()
            }
            Stage::WaitRunning => unreachable!(),
            Stage::Verify => {
                let Some(vc) = hci::parse_verbose_config(&cc) else {
                    return self.fail(Error::MalformedEvent);
                };
                Action::Finished(Outcome::Patched {
                    from: self.initial_build,
                    to: vc.build,
                    expected: self.expected_build,
                    commands: self.cmds.len(),
                })
            }
        }
    }
}
