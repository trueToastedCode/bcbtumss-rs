//! Live HCI tap for development: lets an administrator send one HCI command
//! to the controller while BTHUSB owns the device, and returns the event that
//! answers it. Used by `bcmtool live ...` to test our chip firmware with real
//! connections (no WinUSB swap, no reboot).
//!
//! * A control device `\\.\bcbtums_rs` (admin + SYSTEM only) accepts
//!   IOCTL_BCBTUMS_HCI_COMMAND (METHOD_BUFFERED): input = HCI command
//!   `[opcode lo, opcode hi, len, params]`, output = the HCI event.
//! * The command goes down as the usual class control request.
//! * The filter watches BTHUSB's interrupt-IN completions (the event pipe is
//!   learned from BTHUSB's own SELECT_CONFIGURATION). The Command Complete /
//!   Command Status answering our command is copied out and its opcode field
//!   rewritten to 0x0000 (the HCI "no-op" credit update), so BTHUSB never sees
//!   an answer to a command it did not send.
//!
//! One request at a time; events that span several interrupt transfers are
//! returned truncated to the first transfer (Command Complete for the
//! commands we use fits easily).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use wdk::println;
use wdk_sys::ntddk::*;
use wdk_sys::*;

use crate::firmware::Global;
use crate::usb;
use crate::wdm::{self, UString};

/// CTL_CODE(FILE_DEVICE_UNKNOWN, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS);
/// access is restricted by the device's security descriptor instead.
pub const IOCTL_BCBTUMS_HCI_COMMAND: u32 = 0x0022_2000;
/// CTL_CODE(FILE_DEVICE_UNKNOWN, 0x801, METHOD_BUFFERED, FILE_ANY_ACCESS):
/// returns (and clears) the Microsoft-extension traffic seen since the last
/// call: entries `[kind][time: u32 LE, ms]` followed by `[HCI command]` for
/// kind 0x01 (MSFT commands BTHUSB sends
/// (opcode 0xFD78) and `[0x04][HCI event]` for their Command Complete and
/// for vendor events with our MSFT prefix. Copies only; BTHUSB still gets
/// everything.
pub const IOCTL_BCBTUMS_READ_EVENTS: u32 = 0x0022_2004;
/// CTL_CODE(FILE_DEVICE_UNKNOWN, 0x802, METHOD_BUFFERED, FILE_ANY_ACCESS):
/// input 1 byte: 1 = log every HCI command and event (not ACL/SCO data),
/// 0 = only the MSFT traffic (default).
pub const IOCTL_BCBTUMS_SET_LOG_ALL: u32 = 0x0022_2008;
static LOG_ALL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// MSFT event prefix of chipfw (msft::EVENT_PREFIX): 0xFF, len, 'b', 'R', ...
const MSFT_PREFIX: [u8; 2] = [0x62, 0x52];
const IOCTL_INTERNAL_USB_SUBMIT_URB: u32 = 0x0022_0003;

const DEVICE_NAME: &str = "\\Device\\bcbtums_rs";
const LINK_NAME: &str = "\\DosDevices\\bcbtums_rs";
/// SYSTEM and Administrators only.
const SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)";
/// Class GUID for IoCreateDeviceSecure: {6C1F7A52-4F0E-4F6E-9A77-B20702A1D002}
const CONTROL_CLASS: GUID = GUID {
    Data1: 0x6C1F_7A52,
    Data2: 0x4F0E,
    Data3: 0x4F6E,
    Data4: [0x9A, 0x77, 0xB2, 0x07, 0x02, 0xA1, 0xD0, 0x02],
};

const PIPE_TYPE_BULK: i32 = 2;
const PIPE_TYPE_INTERRUPT: i32 = 3;
const MDL_MAPPED_TO_SYSTEM_VA: i16 = 0x0001;
const MDL_SOURCE_IS_NONPAGED_POOL: i16 = 0x0004;
const NORMAL_PAGE_PRIORITY_NX: u32 = 16 | 0x4000_0000;
const EVT_COMMAND_COMPLETE: u8 = 0x0E;
const EVT_COMMAND_STATUS: u8 = 0x0F;
const WAIT_MS: u32 = 2000;

// static library wdmsec.lib (linked from build.rs; no dllimport)
unsafe extern "system" {
    // wdmsec.h maps IoCreateDeviceSecure to this name
    #[link_name = "WdmlibIoCreateDeviceSecure"]
    fn IoCreateDeviceSecure(
        driver: PDRIVER_OBJECT,
        ext_size: u32,
        name: PUNICODE_STRING,
        dev_type: u32,
        characteristics: u32,
        exclusive: BOOLEAN,
        sddl: PCUNICODE_STRING,
        class_guid: *const GUID,
        out: *mut PDEVICE_OBJECT,
    ) -> NTSTATUS;
}

static CONTROL: AtomicPtr<DEVICE_OBJECT> = AtomicPtr::new(null_mut());
/// Device object below our filter (USB hub PDO), for sending commands.
static LOWER: AtomicPtr<DEVICE_OBJECT> = AtomicPtr::new(null_mut());
/// BTHUSB's interrupt-IN (HCI event) pipe handle.
static EVT_PIPE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
/// BTHUSB's bulk-OUT (ACL) pipe handle; used to re-download after sleep.
static BULK_OUT: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
/// A system sleep (S1..S5) was requested since the last device D0.
static SLEPT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

const IDLE: u32 = 0;
const ARMING: u32 = 1;
const ARMED: u32 = 2;
const CAPTURING: u32 = 3;
const DONE: u32 = 4;
/// Last device power state requested on the filter (1 = D0 ... 4 = D3).
/// BTHUSB selectively suspends the adapter (D2) while idle; USB requests
/// sent then are cancelled by the hub.
static DEVICE_POWER: AtomicU32 = AtomicU32::new(1);
static STATE: AtomicU32 = AtomicU32::new(IDLE);
static OPCODE: AtomicU32 = AtomicU32::new(0);
static RESULT_LEN: AtomicU32 = AtomicU32::new(0);
static RESULT: Global<[u8; 258]> = Global::new([0; 258]);
/// Captured MSFT events (drop when full).
static LOG_LOCK: Global<KSPIN_LOCK> = Global::new(0);
static LOG_LEN: AtomicU32 = AtomicU32::new(0);
const LOG_SIZE: usize = 65536;
static LOG: Global<[u8; LOG_SIZE]> = Global::new([0; LOG_SIZE]);
static DONE_EVENT: Global<KEVENT> = Global::new(unsafe { core::mem::zeroed() });

pub unsafe fn init() {
    unsafe { KeInitializeEvent(DONE_EVENT.get(), _EVENT_TYPE::NotificationEvent, 0) };
}

pub fn is_control(dev: PDEVICE_OBJECT) -> bool {
    !dev.is_null() && CONTROL.load(Ordering::Acquire) == dev
}

/// Called from AddDevice once the filter is attached.
pub unsafe fn attach(driver: PDRIVER_OBJECT, lower: PDEVICE_OBJECT) {
    LOWER.store(lower, Ordering::Release);
    EVT_PIPE.store(null_mut(), Ordering::Release);
    if !CONTROL.load(Ordering::Acquire).is_null() {
        return;
    }
    unsafe {
        let mut name = UString::new(DEVICE_NAME);
        let mut un = name.as_unicode();
        let mut sddl = UString::new(SDDL);
        let us = sddl.as_unicode();
        let mut dev: PDEVICE_OBJECT = null_mut();
        let s = IoCreateDeviceSecure(
            driver,
            0,
            &mut un,
            FILE_DEVICE_UNKNOWN,
            FILE_DEVICE_SECURE_OPEN,
            0,
            &us,
            &CONTROL_CLASS,
            &mut dev,
        );
        if !wdm::nt_success(s) {
            println!("bcbtums_rs: control device failed {:#x}", s);
            return;
        }
        let mut link = UString::new(LINK_NAME);
        let mut ul = link.as_unicode();
        let s = IoCreateSymbolicLink(&mut ul, &mut un);
        if !wdm::nt_success(s) {
            println!("bcbtums_rs: symlink failed {:#x}", s);
            IoDeleteDevice(dev);
            return;
        }
        (*dev).Flags |= DO_BUFFERED_IO;
        (*dev).Flags &= !DO_DEVICE_INITIALIZING;
        CONTROL.store(dev, Ordering::Release);
    }
}

/// Called for every power IRP on the filter (before passing it down).
pub unsafe fn observe_power(irp: PIRP) {
    unsafe {
        let st = wdm::current_stack(irp);
        if (*st).MinorFunction as u32 == IRP_MN_SET_POWER {
            let p = &(*st).Parameters.Power;
            if p.Type == _POWER_STATE_TYPE::DevicePowerState {
                DEVICE_POWER.store(p.State.DeviceState as u32, Ordering::Release);
            } else if p.Type == _POWER_STATE_TYPE::SystemPowerState && p.State.SystemState as u32 > 1 {
                SLEPT.store(true, Ordering::Release);
            }
        }
    }
}

/// Whether a system sleep happened since the last call (clears the flag).
pub fn take_slept() -> bool {
    SLEPT.swap(false, Ordering::AcqRel)
}

/// BTHUSB's event and bulk-OUT pipes, once it has selected its configuration.
pub fn bthusb_pipes() -> Option<crate::usb::Pipes> {
    let evt = EVT_PIPE.load(Ordering::Acquire);
    if evt.is_null() {
        return None;
    }
    Some(crate::usb::Pipes { interrupt_in: evt as _, bulk_out: BULK_OUT.load(Ordering::Acquire) as _ })
}

/// Called on IRP_MN_REMOVE_DEVICE of the filter.
pub unsafe fn detach() {
    LOWER.store(null_mut(), Ordering::Release);
    EVT_PIPE.store(null_mut(), Ordering::Release);
    BULK_OUT.store(null_mut(), Ordering::Release);
    let dev = CONTROL.swap(null_mut(), Ordering::AcqRel);
    if !dev.is_null() {
        unsafe {
            let mut link = UString::new(LINK_NAME);
            let mut ul = link.as_unicode();
            let _ = IoDeleteSymbolicLink(&mut ul);
            IoDeleteDevice(dev);
        }
    }
}

/// IRPs addressed to the control device.
pub unsafe fn dispatch_control(irp: PIRP) -> NTSTATUS {
    unsafe {
        let st = wdm::current_stack(irp);
        let major = (*st).MajorFunction as u32;
        (*irp).IoStatus.Information = 0;
        let s = match major {
            IRP_MJ_CREATE | IRP_MJ_CLOSE | IRP_MJ_CLEANUP => STATUS_SUCCESS,
            IRP_MJ_DEVICE_CONTROL => {
                let p = &(*st).Parameters.DeviceIoControl;
                if p.IoControlCode == IOCTL_BCBTUMS_SET_LOG_ALL {
                    let buf = (*irp).AssociatedIrp.SystemBuffer as *const u8;
                    if buf.is_null() || p.InputBufferLength < 1 {
                        STATUS_INVALID_PARAMETER
                    } else {
                        LOG_ALL.store(buf.read() != 0, Ordering::Release);
                        STATUS_SUCCESS
                    }
                } else if p.IoControlCode == IOCTL_BCBTUMS_READ_EVENTS {
                    let buf = (*irp).AssociatedIrp.SystemBuffer as *mut u8;
                    let n = take_log(buf, p.OutputBufferLength as usize);
                    (*irp).IoStatus.Information = n as u64;
                    STATUS_SUCCESS
                } else if p.IoControlCode != IOCTL_BCBTUMS_HCI_COMMAND {
                    STATUS_INVALID_DEVICE_REQUEST
                } else {
                    let buf = (*irp).AssociatedIrp.SystemBuffer as *mut u8;
                    let in_len = p.InputBufferLength as usize;
                    let out_len = p.OutputBufferLength as usize;
                    match hci_command(buf, in_len, out_len) {
                        Ok(n) => {
                            (*irp).IoStatus.Information = n as u64;
                            STATUS_SUCCESS
                        }
                        Err(s) => s,
                    }
                }
            }
            _ => STATUS_INVALID_DEVICE_REQUEST,
        };
        wdm::complete(irp, s)
    }
}

unsafe fn hci_command(buf: *mut u8, in_len: usize, out_len: usize) -> Result<usize, NTSTATUS> {
    if buf.is_null() || in_len < 3 || in_len > 258 || out_len < 3 {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let cmd = unsafe { core::slice::from_raw_parts(buf, in_len) };
    if cmd[2] as usize + 3 != in_len {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let lower = LOWER.load(Ordering::Acquire);
    if lower.is_null() || EVT_PIPE.load(Ordering::Acquire).is_null() {
        return Err(STATUS_DEVICE_NOT_READY);
    }
    if DEVICE_POWER.load(Ordering::Acquire) != 1 {
        return Err(STATUS_DEVICE_POWERED_OFF);
    }
    if STATE.compare_exchange(IDLE, ARMING, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return Err(STATUS_DEVICE_BUSY);
    }
    let cmd = cmd.to_vec(); // SystemBuffer is reused for the answer
    unsafe {
        OPCODE.store(u16::from_le_bytes([cmd[0], cmd[1]]) as u32, Ordering::Release);
        RESULT_LEN.store(0, Ordering::Release);
        KeClearEvent(DONE_EVENT.get());
        STATE.store(ARMED, Ordering::Release);

        let s = usb::send_control(lower, &cmd);
        if !wdm::nt_success(s) {
            disarm();
            return Err(s);
        }
        let mut t = wdm::relative_ms(WAIT_MS);
        let w = KeWaitForSingleObject(
            DONE_EVENT.get() as PVOID,
            _KWAIT_REASON::Executive,
            _MODE::KernelMode as i8,
            0,
            &mut t,
        );
        if w == STATUS_TIMEOUT && disarm() {
            return Err(STATUS_IO_TIMEOUT);
        }
        // completion claimed it (or finished): wait for DONE
        while STATE.load(Ordering::Acquire) != DONE {
            wdm::sleep_ms(1);
        }
        let n = (RESULT_LEN.load(Ordering::Acquire) as usize).min(out_len);
        core::ptr::copy_nonoverlapping(RESULT.get().cast::<u8>(), buf, n);
        STATE.store(IDLE, Ordering::Release);
        Ok(n)
    }
}

/// ARMED -> IDLE; false if the completion routine already claimed the event.
fn disarm() -> bool {
    STATE.compare_exchange(ARMED, IDLE, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

/// IRP_MJ_INTERNAL_DEVICE_CONTROL on the filter: watch the URBs we care
/// about, pass everything down.
pub unsafe fn dispatch_internal(lower: PDEVICE_OBJECT, irp: PIRP) -> NTSTATUS {
    unsafe {
        let st = wdm::current_stack(irp);
        let p = &(*st).Parameters.DeviceIoControl;
        if p.IoControlCode == IOCTL_INTERNAL_USB_SUBMIT_URB {
            let urb = (*st).Parameters.Others.Argument1 as *mut URB;
            if !urb.is_null() && (*urb).__bindgen_anon_1.UrbHeader.Function as u32 == URB_FUNCTION_CLASS_DEVICE {
                log_command(urb);
            }
            if !urb.is_null() && wants(urb) {
                wdm::copy_current_to_next(irp);
                wdm::set_completion(irp, Some(on_urb_complete), urb as PVOID);
                return IofCallDriver(lower, irp);
            }
        }
        wdm::skip_current(irp);
        IofCallDriver(lower, irp)
    }
}

unsafe fn wants(urb: *mut URB) -> bool {
    unsafe {
        match (*urb).__bindgen_anon_1.UrbHeader.Function as u32 {
            URB_FUNCTION_SELECT_CONFIGURATION => true,
            URB_FUNCTION_BULK_OR_INTERRUPT_TRANSFER => {
                let r = &(*urb).__bindgen_anon_1.UrbBulkOrInterruptTransfer;
                r.TransferFlags & USBD_TRANSFER_DIRECTION_IN != 0
            }
            _ => false,
        }
    }
}

unsafe extern "C" fn on_urb_complete(_dev: PDEVICE_OBJECT, irp: PIRP, ctx: PVOID) -> NTSTATUS {
    unsafe {
        if (*irp).PendingReturned != 0 {
            // IoMarkIrpPending
            (*wdm::current_stack(irp)).Control |= SL_PENDING_RETURNED as u8;
        }
        let urb = ctx as *mut URB;
        if wdm::nt_success((*irp).IoStatus.__bindgen_anon_1.Status) {
            match (*urb).__bindgen_anon_1.UrbHeader.Function as u32 {
                URB_FUNCTION_SELECT_CONFIGURATION => learn_pipes(urb),
                _ => inspect_event(urb),
            }
        }
    }
    STATUS_SUCCESS // == STATUS_CONTINUE_COMPLETION
}

unsafe fn learn_pipes(urb: *mut URB) {
    unsafe {
        let r = &(*urb).__bindgen_anon_1.UrbSelectConfiguration;
        if r.ConfigurationDescriptor.is_null() {
            return; // unconfigure
        }
        let info = &r.Interface;
        if (info.Length as usize) < size_of::<USBD_INTERFACE_INFORMATION>() {
            return;
        }
        let base = info.Pipes.as_ptr();
        for i in 0..info.NumberOfPipes as usize {
            let pi = &*base.add(i);
            if pi.PipeType as i32 == PIPE_TYPE_INTERRUPT && pi.EndpointAddress & 0x80 != 0 {
                EVT_PIPE.store(pi.PipeHandle as *mut c_void, Ordering::Release);
            }
            if pi.PipeType as i32 == PIPE_TYPE_BULK && pi.EndpointAddress & 0x80 == 0 {
                BULK_OUT.store(pi.PipeHandle as *mut c_void, Ordering::Release);
            }
        }
    }
}

fn lock_log() -> KIRQL {
    unsafe { KeAcquireSpinLockRaiseToDpc(LOG_LOCK.get()) }
}

fn unlock_log(irql: KIRQL) {
    unsafe { KeReleaseSpinLock(LOG_LOCK.get(), irql) }
}

/// Append one captured event (runs in completion context, <= DISPATCH_LEVEL;
/// the critical section is a short copy).
/// Milliseconds since boot (KUSER_SHARED_DATA.InterruptTime, 100 ns units).
fn now_ms() -> u32 {
    unsafe { ((0xFFFF_F780_0000_0008usize as *const u64).read_volatile() / 10_000) as u32 }
}

fn log_entry(kind: u8, data: &[u8]) {
    let t = now_ms().to_le_bytes();
    let irql = lock_log();
    let used = LOG_LEN.load(Ordering::Relaxed) as usize;
    if used + 5 + data.len() <= LOG_SIZE {
        unsafe {
            let base = LOG.get().cast::<u8>().add(used);
            base.write(kind);
            core::ptr::copy_nonoverlapping(t.as_ptr(), base.add(1), 4);
            core::ptr::copy_nonoverlapping(data.as_ptr(), base.add(5), data.len());
        }
        LOG_LEN.store((used + 5 + data.len()) as u32, Ordering::Relaxed);
    }
    unlock_log(irql);
}

/// MSFT command on its way down (class control request from BTHUSB).
unsafe fn log_command(urb: *mut URB) {
    unsafe {
        let r = &(*urb).__bindgen_anon_1.UrbControlVendorClassRequest;
        if r.TransferFlags & USBD_TRANSFER_DIRECTION_IN != 0 {
            return;
        }
        let n = r.TransferBufferLength as usize;
        if n < 3 {
            return;
        }
        let buf = transfer_buffer(r.TransferBuffer, r.TransferBufferMDL);
        if buf.is_null() {
            return;
        }
        let c = core::slice::from_raw_parts(buf, n);
        if LOG_ALL.load(Ordering::Relaxed) || (c[0] == 0x78 && c[1] == 0xFD) {
            log_entry(0x01, &c[..n.min(3 + c[2] as usize)]);
        }
    }
}

/// Called at PASSIVE_LEVEL from the IOCTL path.
unsafe fn take_log(out: *mut u8, cap: usize) -> usize {
    if out.is_null() {
        return 0;
    }
    unsafe {
        let irql = lock_log();
        let used = LOG_LEN.load(Ordering::Relaxed) as usize;
        let n = used.min(cap);
        core::ptr::copy_nonoverlapping(LOG.get().cast::<u8>(), out, n);
        // keep whatever didn't fit
        core::ptr::copy(LOG.get().cast::<u8>().add(n), LOG.get().cast::<u8>(), used - n);
        LOG_LEN.store((used - n) as u32, Ordering::Relaxed);
        unlock_log(irql);
        n
    }
}

unsafe fn inspect_event(urb: *mut URB) {
    unsafe {
        let r = &(*urb).__bindgen_anon_1.UrbBulkOrInterruptTransfer;
        if r.PipeHandle as *mut c_void != EVT_PIPE.load(Ordering::Acquire) {
            return;
        }
        let n = r.TransferBufferLength as usize;
        if n < 2 {
            return;
        }
        let buf = transfer_buffer(r.TransferBuffer, r.TransferBufferMDL);
        if buf.is_null() {
            return;
        }
        let ev = core::slice::from_raw_parts_mut(buf, n);
        let whole = &ev[..n.min(2 + ev[1] as usize)];
        if LOG_ALL.load(Ordering::Relaxed) {
            log_entry(0x04, whole);
        } else if (n >= 4 && ev[0] == 0xFF && ev[2..4] == MSFT_PREFIX)
            || (ev[0] == EVT_COMMAND_COMPLETE && n >= 6 && ev[3] == 0x78 && ev[4] == 0xFD)
        {
            log_entry(0x04, whole);
        }
        if n >= 4 && ev[0] == 0xFF && ev[2..4] == MSFT_PREFIX {
            return;
        }
        if STATE.load(Ordering::Acquire) != ARMED || n < 6 {
            return;
        }
        let op_at = match ev[0] {
            EVT_COMMAND_COMPLETE => 3,
            EVT_COMMAND_STATUS => 4,
            _ => return,
        };
        if n < op_at + 2 {
            return;
        }
        let want = OPCODE.load(Ordering::Acquire) as u16;
        if u16::from_le_bytes([ev[op_at], ev[op_at + 1]]) != want {
            return;
        }
        if STATE.compare_exchange(ARMED, CAPTURING, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return;
        }
        let len = n.min(2 + ev[1] as usize).min(258);
        core::ptr::copy_nonoverlapping(ev.as_ptr(), RESULT.get().cast::<u8>(), len);
        RESULT_LEN.store(len as u32, Ordering::Release);
        // Hide it from BTHUSB: Command Complete/Status for opcode 0 only
        // updates the command credit count.
        ev[op_at] = 0;
        ev[op_at + 1] = 0;
        STATE.store(DONE, Ordering::Release);
        KeSetEvent(DONE_EVENT.get(), IO_NO_INCREMENT as i32, 0);
    }
}

/// System address of a transfer buffer given either directly or as an MDL.
unsafe fn transfer_buffer(buf: PVOID, mdl: PMDL) -> *mut u8 {
    unsafe {
        if !buf.is_null() {
            return buf as *mut u8;
        }
        if mdl.is_null() {
            return null_mut();
        }
        if (*mdl).MdlFlags & (MDL_MAPPED_TO_SYSTEM_VA | MDL_SOURCE_IS_NONPAGED_POOL) != 0 {
            return (*mdl).MappedSystemVa as *mut u8;
        }
        MmMapLockedPagesSpecifyCache(
            mdl,
            _MODE::KernelMode as i8,
            _MEMORY_CACHING_TYPE::MmCached,
            null_mut(),
            0,
            NORMAL_PAGE_PRIORITY_NX,
        ) as *mut u8
    }
}
