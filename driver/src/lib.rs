//! bcbtums_rs – open-source Rust replacement for Broadcom's `bcbtums.sys`.
//!
//! A WDM lower filter that sits between Microsoft's `BTHUSB` function driver
//! and the USB hub PDO of a Broadcom BCM20702 controller. When the device
//! starts it downloads the patchram file named by the `RAMPatchFileName`
//! device-registry value (just like bcbtums), then lets the start IRP complete
//! so BTHUSB comes up on the patched firmware. All other IRPs pass through,
//! except that a development tap (`tap.rs`, `\\.\bcbtums_rs`) can inject
//! HCI commands at runtime.

#![no_std]

extern crate alloc;

#[cfg(not(test))]
extern crate wdk_panic;

#[cfg(not(test))]
use wdk_alloc::WdkAllocator;

#[cfg(not(test))]
#[global_allocator]
static GLOBAL_ALLOCATOR: WdkAllocator = WdkAllocator;

mod firmware;
mod tap;
mod usb;
mod wdm;

use core::mem::size_of;
use core::ptr::null_mut;

use wdk::println;
use wdk_sys::ntddk::*;
use wdk_sys::*;

#[repr(C)]
struct DeviceExtension {
    pdo: PDEVICE_OBJECT,
    lower: PDEVICE_OBJECT,
    started_once: bool,
}

unsafe fn ext(dev: PDEVICE_OBJECT) -> &'static mut DeviceExtension {
    unsafe { &mut *((*dev).DeviceExtension as *mut DeviceExtension) }
}

#[unsafe(export_name = "DriverEntry")]
pub unsafe extern "system" fn driver_entry(
    driver: &mut DRIVER_OBJECT,
    registry_path: PCUNICODE_STRING,
) -> NTSTATUS {
    println!("bcbtums_rs: DriverEntry");
    for f in driver.MajorFunction.iter_mut() {
        *f = Some(dispatch_passthrough);
    }
    driver.MajorFunction[IRP_MJ_PNP as usize] = Some(dispatch_pnp);
    driver.MajorFunction[IRP_MJ_POWER as usize] = Some(dispatch_power);
    driver.MajorFunction[IRP_MJ_INTERNAL_DEVICE_CONTROL as usize] = Some(dispatch_internal);
    unsafe { tap::init() };
    unsafe {
        (*driver.DriverExtension).AddDevice = Some(add_device);
    }
    driver.DriverUnload = Some(driver_unload);
    unsafe { firmware::init_driver_dir(registry_path) };
    STATUS_SUCCESS
}

unsafe extern "C" fn driver_unload(_driver: PDRIVER_OBJECT) {
    println!("bcbtums_rs: unload");
}

unsafe extern "C" fn add_device(driver: PDRIVER_OBJECT, pdo: PDEVICE_OBJECT) -> NTSTATUS {
    unsafe {
        let mut fido: PDEVICE_OBJECT = null_mut();
        let s = IoCreateDevice(
            driver,
            size_of::<DeviceExtension>() as u32,
            null_mut(),
            FILE_DEVICE_UNKNOWN,
            FILE_DEVICE_SECURE_OPEN,
            0,
            &mut fido,
        );
        if !wdm::nt_success(s) {
            return s;
        }
        let lower = IoAttachDeviceToDeviceStack(fido, pdo);
        if lower.is_null() {
            IoDeleteDevice(fido);
            return STATUS_NO_SUCH_DEVICE;
        }
        let e = ext(fido);
        e.pdo = pdo;
        e.lower = lower;
        e.started_once = false;

        (*fido).Flags |= (*lower).Flags & (DO_BUFFERED_IO | DO_DIRECT_IO | DO_POWER_PAGABLE);
        (*fido).DeviceType = (*lower).DeviceType;
        (*fido).Characteristics = (*lower).Characteristics;
        (*fido).Flags &= !DO_DEVICE_INITIALIZING;
        tap::attach(driver, lower);
        println!("bcbtums_rs: attached filter above PDO {:p}", pdo);
        STATUS_SUCCESS
    }
}

unsafe extern "C" fn dispatch_passthrough(dev: PDEVICE_OBJECT, irp: PIRP) -> NTSTATUS {
    unsafe {
        if tap::is_control(dev) {
            return tap::dispatch_control(irp);
        }
        wdm::skip_current(irp);
        IofCallDriver(ext(dev).lower, irp)
    }
}

unsafe extern "C" fn dispatch_internal(dev: PDEVICE_OBJECT, irp: PIRP) -> NTSTATUS {
    unsafe {
        if tap::is_control(dev) {
            return tap::dispatch_control(irp);
        }
        tap::dispatch_internal(ext(dev).lower, irp)
    }
}

unsafe extern "C" fn dispatch_power(dev: PDEVICE_OBJECT, irp: PIRP) -> NTSTATUS {
    unsafe {
        if tap::is_control(dev) {
            return wdm::complete(irp, STATUS_SUCCESS);
        }
        tap::observe_power(irp);
        wdm::skip_current(irp);
        PoCallDriver(ext(dev).lower, irp)
    }
}

unsafe extern "C" fn on_start_complete(_dev: PDEVICE_OBJECT, irp: PIRP, ctx: PVOID) -> NTSTATUS {
    unsafe {
        if (*irp).PendingReturned != 0 {
            KeSetEvent(ctx as PKEVENT, IO_NO_INCREMENT as i32, 0);
        }
    }
    STATUS_MORE_PROCESSING_REQUIRED
}

/// Forward `irp` to the lower driver and wait for it (start-device pattern).
unsafe fn forward_and_wait(lower: PDEVICE_OBJECT, irp: PIRP) -> NTSTATUS {
    unsafe {
        let mut ev = wdm::Event::new();
        wdm::copy_current_to_next(irp);
        wdm::set_completion(irp, Some(on_start_complete), ev.as_ptr() as PVOID);
        let mut s = IofCallDriver(lower, irp);
        if s == STATUS_PENDING {
            ev.wait();
            s = (*irp).IoStatus.__bindgen_anon_1.Status;
        }
        s
    }
}

unsafe extern "C" fn dispatch_pnp(dev: PDEVICE_OBJECT, irp: PIRP) -> NTSTATUS {
    unsafe {
        if tap::is_control(dev) {
            return wdm::complete(irp, STATUS_NOT_SUPPORTED);
        }
        let e = ext(dev);
        let minor = (*wdm::current_stack(irp)).MinorFunction as u32;
        match minor {
            IRP_MN_START_DEVICE => {
                let s = forward_and_wait(e.lower, irp);
                if wdm::nt_success(s) {
                    // PASSIVE_LEVEL, system thread: safe to do blocking USB I/O.
                    firmware::download(e.pdo, e.lower);
                    e.started_once = true;
                } else {
                    println!("bcbtums_rs: lower start failed {:#x}", s);
                }
                wdm::complete(irp, s)
            }
            IRP_MN_REMOVE_DEVICE => {
                tap::detach();
                wdm::skip_current(irp);
                let s = IofCallDriver(e.lower, irp);
                let lower = e.lower;
                IoDetachDevice(lower);
                IoDeleteDevice(dev);
                println!("bcbtums_rs: removed");
                s
            }
            _ => {
                wdm::skip_current(irp);
                IofCallDriver(e.lower, irp)
            }
        }
    }
}
