//! HCI command/response access for handlers called by the ROM dispatcher.
//!
//! ROM handlers are invoked as `handler(r0 = response, r1 = command)`:
//!   command : [opcode lo, opcode hi, param_len, params...]
//!   response: +0x00 status, +0x03 return-parameter length (excluding
//!             status), +0x0E return parameters (after status)
//! The response buffer holds at least 30 bytes of return parameters
//! (stack frame of the dispatcher at ROM 0x2A948); stay below that.

/// 0xFCF0's 26 bytes are delivered, a 28-byte answer (0xFCF2 in 3015) was
/// not; stay at 26.
pub const MAX_RET: usize = 26;

pub type Handler = unsafe extern "C" fn(resp: *mut u8, cmd: *const u8);

pub struct Cmd(*const u8);

impl Cmd {
    pub unsafe fn new(p: *const u8) -> Self {
        Cmd(p)
    }
    pub fn opcode(&self) -> u16 {
        unsafe { u16::from_le_bytes([self.0.read(), self.0.add(1).read()]) }
    }
    pub fn params(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.0.add(3), self.0.add(2).read() as usize) }
    }
}

pub struct Resp(*mut u8);

impl Resp {
    pub unsafe fn new(p: *mut u8) -> Self {
        Resp(p)
    }
    /// Command Complete with `status` and return parameters `ret` (after status).
    pub fn complete(&mut self, status: u8, ret: &[u8]) {
        let n = ret.len().min(MAX_RET);
        unsafe {
            for (i, b) in ret[..n].iter().enumerate() {
                self.0.add(0x0E + i).write_volatile(*b);
            }
            self.0.add(3).write_volatile(n as u8);
            self.0.write_volatile(status);
        }
    }
}

/// HCI error codes used here.
pub mod err {
    pub const UNKNOWN_COMMAND: u8 = 0x01;
    pub const INVALID_PARAMS: u8 = 0x12;
}
