//! Minimal synchronous USB I/O for a WDM filter, done with URBs sent to the
//! lower device object (the USB hub PDO) at PASSIVE_LEVEL.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::{size_of, zeroed};
use core::ptr::null_mut;

use bcm_patchram::hci::EventAssembler;
use wdk_sys::ntddk::*;
use wdk_sys::usb::*;
use wdk_sys::*;

use crate::wdm::{self, Event};

/// IOCTL_INTERNAL_USB_SUBMIT_URB = CTL_CODE(FILE_DEVICE_USB, 0, METHOD_NEITHER, FILE_ANY_ACCESS)
const IOCTL_INTERNAL_USB_SUBMIT_URB: u32 = 0x0022_0003;
const PIPE_TYPE_BULK: i32 = 2;
const PIPE_TYPE_INTERRUPT: i32 = 3;

pub struct Pipes {
    pub interrupt_in: USBD_PIPE_HANDLE,
    pub bulk_out: USBD_PIPE_HANDLE,
}

/// Submit `urb` to `lower` and wait (bounded by `timeout_ms`, 0 = forever).
/// On timeout the IRP is cancelled and STATUS_IO_TIMEOUT is returned.
pub unsafe fn submit_urb(lower: PDEVICE_OBJECT, urb: *mut URB, timeout_ms: u32) -> NTSTATUS {
    unsafe {
        let mut ev = Event::new();
        let mut iosb: IO_STATUS_BLOCK = zeroed();
        let irp = IoBuildDeviceIoControlRequest(
            IOCTL_INTERNAL_USB_SUBMIT_URB,
            lower,
            null_mut(),
            0,
            null_mut(),
            0,
            1, // InternalDeviceIoControl
            ev.as_ptr(),
            &mut iosb,
        );
        if irp.is_null() {
            return STATUS_INSUFFICIENT_RESOURCES;
        }
        let next = wdm::next_stack(irp);
        (*next).Parameters.Others.Argument1 = urb as PVOID;

        let mut status = IofCallDriver(lower, irp);
        if status == STATUS_PENDING {
            if timeout_ms == 0 {
                ev.wait();
            } else if !ev.wait_ms(timeout_ms) {
                IoCancelIrp(irp);
                ev.wait();
                return STATUS_IO_TIMEOUT;
            }
            status = iosb.__bindgen_anon_1.Status;
        }
        status
    }
}

unsafe fn get_descriptor(lower: PDEVICE_OBJECT, dtype: u8, buf: &mut [u8]) -> Result<usize, NTSTATUS> {
    unsafe {
        let mut urb: Box<URB> = Box::new(zeroed());
        let r = &mut urb.__bindgen_anon_1.UrbControlDescriptorRequest;
        r.Hdr.Length = size_of::<_URB_CONTROL_DESCRIPTOR_REQUEST>() as u16;
        r.Hdr.Function = URB_FUNCTION_GET_DESCRIPTOR_FROM_DEVICE as u16;
        r.TransferBufferLength = buf.len() as u32;
        r.TransferBuffer = buf.as_mut_ptr() as PVOID;
        r.DescriptorType = dtype;
        r.Index = 0;
        let s = submit_urb(lower, &mut *urb, 5000);
        if !wdm::nt_success(s) {
            return Err(s);
        }
        Ok(urb.__bindgen_anon_1.UrbControlDescriptorRequest.TransferBufferLength as usize)
    }
}

/// Read the configuration descriptor, select configuration 1 with alternate
/// setting 0 on every interface and return the pipes of interface 0.
pub unsafe fn select_configuration(lower: PDEVICE_OBJECT) -> Result<Pipes, NTSTATUS> {
    unsafe {
        let mut head = vec![0u8; size_of::<USB_CONFIGURATION_DESCRIPTOR>()];
        get_descriptor(lower, USB_CONFIGURATION_DESCRIPTOR_TYPE as u8, &mut head)?;
        let total = u16::from_le_bytes([head[2], head[3]]) as usize;
        if total < head.len() || total > 4096 {
            return Err(STATUS_DEVICE_DATA_ERROR);
        }
        let mut cfg = vec![0u8; total];
        get_descriptor(lower, USB_CONFIGURATION_DESCRIPTOR_TYPE as u8, &mut cfg)?;
        let cfg_desc = cfg.as_mut_ptr() as PUSB_CONFIGURATION_DESCRIPTOR;
        let n_if = (*cfg_desc).bNumInterfaces as usize;

        let mut list: Vec<USBD_INTERFACE_LIST_ENTRY> = Vec::with_capacity(n_if + 1);
        for ifnum in 0..n_if {
            let d = USBD_ParseConfigurationDescriptorEx(
                cfg_desc,
                cfg_desc as PVOID,
                ifnum as i32,
                0,
                -1,
                -1,
                -1,
            );
            if !d.is_null() {
                list.push(USBD_INTERFACE_LIST_ENTRY { InterfaceDescriptor: d, Interface: null_mut() });
            }
        }
        if list.is_empty() {
            return Err(STATUS_DEVICE_DATA_ERROR);
        }
        list.push(USBD_INTERFACE_LIST_ENTRY { InterfaceDescriptor: null_mut(), Interface: null_mut() });

        let urb = USBD_CreateConfigurationRequestEx(cfg_desc, list.as_mut_ptr());
        if urb.is_null() {
            return Err(STATUS_INSUFFICIENT_RESOURCES);
        }
        let s = submit_urb(lower, urb, 5000);
        let mut pipes = Pipes { interrupt_in: null_mut(), bulk_out: null_mut() };
        if wdm::nt_success(s) {
            // interface 0 carries HCI events (interrupt IN) and ACL (bulk IN/OUT)
            let info = list[0].Interface;
            if !info.is_null() {
                let n = (*info).NumberOfPipes as usize;
                let base = (*info).Pipes.as_ptr();
                for i in 0..n {
                    let p = &*base.add(i);
                    let is_in = p.EndpointAddress & 0x80 != 0;
                    match (p.PipeType as i32, is_in) {
                        (PIPE_TYPE_INTERRUPT, true) => pipes.interrupt_in = p.PipeHandle,
                        (PIPE_TYPE_BULK, false) => pipes.bulk_out = p.PipeHandle,
                        _ => {}
                    }
                }
            }
        }
        ExFreePoolWithTag(urb as PVOID, 0);
        if !wdm::nt_success(s) {
            return Err(s);
        }
        if pipes.interrupt_in.is_null() || pipes.bulk_out.is_null() {
            return Err(STATUS_DEVICE_CONFIGURATION_ERROR);
        }
        Ok(pipes)
    }
}

/// Send an HCI command as class request (bmRequestType 0x20, bRequest 0).
pub unsafe fn send_control(lower: PDEVICE_OBJECT, cmd: &[u8]) -> NTSTATUS {
    unsafe {
        let mut buf = cmd.to_vec(); // non-paged copy
        let mut urb: Box<URB> = Box::new(zeroed());
        let r = &mut urb.__bindgen_anon_1.UrbControlVendorClassRequest;
        r.Hdr.Length = size_of::<_URB_CONTROL_VENDOR_OR_CLASS_REQUEST>() as u16;
        r.Hdr.Function = URB_FUNCTION_CLASS_DEVICE as u16;
        r.TransferFlags = USBD_TRANSFER_DIRECTION_OUT;
        r.TransferBufferLength = buf.len() as u32;
        r.TransferBuffer = buf.as_mut_ptr() as PVOID;
        r.Request = 0;
        r.Value = 0;
        r.Index = 0;
        submit_urb(lower, &mut *urb, 5000)
    }
}

unsafe fn bulk_or_interrupt(
    lower: PDEVICE_OBJECT,
    pipe: USBD_PIPE_HANDLE,
    buf: &mut [u8],
    dir_in: bool,
    timeout_ms: u32,
) -> Result<usize, NTSTATUS> {
    unsafe {
        let mut urb: Box<URB> = Box::new(zeroed());
        let r = &mut urb.__bindgen_anon_1.UrbBulkOrInterruptTransfer;
        r.Hdr.Length = size_of::<_URB_BULK_OR_INTERRUPT_TRANSFER>() as u16;
        r.Hdr.Function = URB_FUNCTION_BULK_OR_INTERRUPT_TRANSFER as u16;
        r.PipeHandle = pipe;
        r.TransferFlags = if dir_in {
            USBD_TRANSFER_DIRECTION_IN | USBD_SHORT_TRANSFER_OK
        } else {
            USBD_TRANSFER_DIRECTION_OUT
        };
        r.TransferBufferLength = buf.len() as u32;
        r.TransferBuffer = buf.as_mut_ptr() as PVOID;
        let s = submit_urb(lower, &mut *urb, timeout_ms);
        if !wdm::nt_success(s) {
            return Err(s);
        }
        Ok(urb.__bindgen_anon_1.UrbBulkOrInterruptTransfer.TransferBufferLength as usize)
    }
}

/// Write an HCI command to the bulk-OUT pipe (bcbtums does this for Write_RAM
/// once the minidriver is running).
pub unsafe fn send_bulk(lower: PDEVICE_OBJECT, pipes: &Pipes, cmd: &[u8]) -> NTSTATUS {
    let mut buf = cmd.to_vec();
    match unsafe { bulk_or_interrupt(lower, pipes.bulk_out, &mut buf, false, 30_000) } {
        Ok(_) => STATUS_SUCCESS,
        Err(s) => s,
    }
}

/// Read one complete HCI event from the interrupt pipe.
/// Returns Ok(None) on timeout.
pub unsafe fn read_event(
    lower: PDEVICE_OBJECT,
    pipes: &Pipes,
    asm: &mut EventAssembler,
    timeout_ms: u32,
) -> Result<Option<Vec<u8>>, NTSTATUS> {
    let mut buf = vec![0u8; 272];
    loop {
        match unsafe { bulk_or_interrupt(lower, pipes.interrupt_in, &mut buf, true, timeout_ms) } {
            Ok(n) => {
                if let Some(ev) = asm.push(&buf[..n]) {
                    return Ok(Some(ev));
                }
            }
            Err(s) if s == STATUS_IO_TIMEOUT => {
                asm.clear();
                return Ok(None);
            }
            Err(s) => return Err(s),
        }
    }
}
