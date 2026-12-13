//! Small re-implementations of WDM header macros / inline functions that
//! bindgen cannot generate, plus a few safe-ish helpers.

use alloc::vec::Vec;
use core::ptr::null_mut;

use wdk_sys::ntddk::*;
use wdk_sys::*;

pub const fn nt_success(s: NTSTATUS) -> bool {
    s >= 0
}

/// `IoGetCurrentIrpStackLocation`
#[inline]
pub unsafe fn current_stack(irp: PIRP) -> PIO_STACK_LOCATION {
    unsafe { (*irp).Tail.Overlay.__bindgen_anon_2.__bindgen_anon_1.CurrentStackLocation }
}

/// `IoGetNextIrpStackLocation`
#[inline]
pub unsafe fn next_stack(irp: PIRP) -> PIO_STACK_LOCATION {
    unsafe { current_stack(irp).sub(1) }
}

/// `IoSkipCurrentIrpStackLocation`
#[inline]
pub unsafe fn skip_current(irp: PIRP) {
    unsafe {
        (*irp).CurrentLocation += 1;
        let s = &mut (*irp).Tail.Overlay.__bindgen_anon_2.__bindgen_anon_1.CurrentStackLocation;
        *s = (*s).add(1);
    }
}

/// `IoCopyCurrentIrpStackLocationToNext`
#[inline]
pub unsafe fn copy_current_to_next(irp: PIRP) {
    unsafe {
        let cur = current_stack(irp);
        let next = next_stack(irp);
        // copy everything up to (excluding) CompletionRoutine/Context
        let off = core::mem::offset_of!(IO_STACK_LOCATION, CompletionRoutine);
        core::ptr::copy_nonoverlapping(cur as *const u8, next as *mut u8, off);
        (*next).Control = 0;
    }
}

/// `IoSetCompletionRoutine` (invoke on success, error and cancel).
#[inline]
pub unsafe fn set_completion(irp: PIRP, routine: PIO_COMPLETION_ROUTINE, ctx: PVOID) {
    unsafe {
        let next = next_stack(irp);
        (*next).CompletionRoutine = routine;
        (*next).Context = ctx;
        (*next).Control = (SL_INVOKE_ON_SUCCESS | SL_INVOKE_ON_ERROR | SL_INVOKE_ON_CANCEL) as u8;
    }
}

/// `IoCompleteRequest`
#[inline]
pub unsafe fn complete(irp: PIRP, status: NTSTATUS) -> NTSTATUS {
    unsafe {
        (*irp).IoStatus.__bindgen_anon_1.Status = status;
        IofCompleteRequest(irp, IO_NO_INCREMENT as i8);
    }
    status
}

/// Relative timeout for KeWaitForSingleObject / KeDelayExecutionThread.
pub fn relative_ms(ms: u32) -> LARGE_INTEGER {
    LARGE_INTEGER { QuadPart: -(ms as i64) * 10_000 }
}

pub unsafe fn sleep_ms(ms: u32) {
    let mut t = relative_ms(ms);
    unsafe {
        let _ = KeDelayExecutionThread(_MODE::KernelMode as i8, 0, &mut t);
    }
}

/// Owned, NUL-terminated UTF-16 buffer + a UNICODE_STRING that points into it.
pub struct UString {
    buf: Vec<u16>,
}

impl UString {
    pub fn new(s: &str) -> Self {
        let mut buf: Vec<u16> = s.encode_utf16().collect();
        buf.push(0);
        Self { buf }
    }

    pub fn from_utf16(s: &[u16]) -> Self {
        let mut buf: Vec<u16> = s.iter().copied().take_while(|&c| c != 0).collect();
        buf.push(0);
        Self { buf }
    }

    pub fn as_unicode(&mut self) -> UNICODE_STRING {
        let bytes = ((self.buf.len() - 1) * 2) as u16;
        UNICODE_STRING {
            Length: bytes,
            MaximumLength: bytes + 2,
            Buffer: self.buf.as_mut_ptr(),
        }
    }

    pub fn chars(&self) -> &[u16] {
        &self.buf[..self.buf.len() - 1]
    }

    pub fn to_string_lossy(&self) -> alloc::string::String {
        char::decode_utf16(self.chars().iter().copied())
            .map(|r| r.unwrap_or('?'))
            .collect()
    }
}

/// A notification KEVENT living on the heap (must not move while in use).
pub struct Event(alloc::boxed::Box<KEVENT>);

impl Event {
    pub fn new() -> Self {
        let mut ev: alloc::boxed::Box<KEVENT> = alloc::boxed::Box::new(unsafe { core::mem::zeroed() });
        unsafe { KeInitializeEvent(&mut *ev, _EVENT_TYPE::NotificationEvent, 0) };
        Self(ev)
    }

    pub fn as_ptr(&mut self) -> PKEVENT {
        &mut *self.0
    }

    /// Wait without timeout.
    pub unsafe fn wait(&mut self) {
        unsafe {
            let _ = KeWaitForSingleObject(
                self.as_ptr() as PVOID,
                _KWAIT_REASON::Executive,
                _MODE::KernelMode as i8,
                0,
                null_mut(),
            );
        }
    }

    /// Wait with timeout; returns false on timeout.
    pub unsafe fn wait_ms(&mut self, ms: u32) -> bool {
        let mut t = relative_ms(ms);
        let s = unsafe {
            KeWaitForSingleObject(
                self.as_ptr() as PVOID,
                _KWAIT_REASON::Executive,
                _MODE::KernelMode as i8,
                0,
                &mut t,
            )
        };
        s != STATUS_TIMEOUT
    }
}
