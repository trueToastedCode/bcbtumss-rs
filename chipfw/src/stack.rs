//! A private stack for our heavier work.
//!
//! The ROM's timer callbacks run on the "System Timer Thread", whose stack
//! is created with only 300 bytes (ROM 0x4D370: tx_thread_create(..., stack
//! 0x8CD30, size 0x12C)), and the stacks of the link-layer paths we hook are
//! unknown. Our monitor logic needs ~0.5 KiB, so it runs here instead.
//!
//! Rule: only call `run` with interrupts disabled and never call anything
//! from inside that may block or switch threads (no event sending: queue it
//! and send after `run` returns, on the caller's stack). With IRQs off on a
//! single core, two users can't overlap, so one stack is enough.

use core::arch::naked_asm;

const SIZE: usize = 2048;

#[repr(C, align(8))]
struct Stack([u8; SIZE]);

#[unsafe(no_mangle)]
static mut BCBTUMS_PRIVATE_STACK: Stack = Stack([0; SIZE]);

/// `run(arg, f)`: call `f(arg)` with sp at the top of the private stack.
#[unsafe(naked)]
pub unsafe extern "C" fn run(arg: u32, f: extern "C" fn(u32)) {
    naked_asm!(
        "push {{r4, lr}}",
        "mov r4, sp",
        "ldr r2, ={stk}+{size}",
        "mov sp, r2",
        "bl 2f",
        "mov sp, r4",
        "pop {{r4}}",
        "pop {{r1}}",
        "bx r1",
        "2:",
        "bx r1",
        ".ltorg",
        stk = sym BCBTUMS_PRIVATE_STACK,
        size = const SIZE,
    );
}

const TIMER_SIZE: usize = 1024;

#[unsafe(no_mangle)]
static mut BCBTUMS_TIMER_STACK: Stack1k = Stack1k([0; TIMER_SIZE]);

#[repr(C, align(8))]
struct Stack1k([u8; TIMER_SIZE]);

/// `run_timer(arg, f)`: like `run`, on a stack reserved for our timer
/// callback. Only ever called from the ROM timer thread (not reentrant), so
/// interrupts may stay on and `f` may send events.
#[unsafe(naked)]
pub unsafe extern "C" fn run_timer(arg: u32, f: extern "C" fn(u32)) {
    naked_asm!(
        "push {{r4, lr}}",
        "mov r4, sp",
        "ldr r2, ={stk}+{size}",
        "mov sp, r2",
        "bl 2f",
        "mov sp, r4",
        "pop {{r4}}",
        "pop {{r1}}",
        "bx r1",
        "2:",
        "bx r1",
        ".ltorg",
        stk = sym BCBTUMS_TIMER_STACK,
        size = const TIMER_SIZE,
    );
}
