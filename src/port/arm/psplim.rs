//! Protection from stack overflows by the stack limit register of ARMv8-M Mainline.

#[cfg(feature = "fault-handler")]
use core::arch::naked_asm;

use cortex_m::{
    peripheral::{SCB, scb::Exception},
    register::psplim,
};

/// Not used, but the assembly of the context switch refers to it.
pub(super) use crate::kernel::SWITCH as GUARD_REGISTER;
use crate::port::RESERVED_WORDS;

/// What the processor raises when a stack overflows.
pub(super) const OVERFLOW_EXCEPTION: Exception = Exception::UsageFault;

/// What to subtract from `Tcb::stack_limit` to get the value of `PSPLIM` for the task.
pub(super) const GUARD_OFFSET: usize = 4 * RESERVED_WORDS;

/// Makes the processor check that the process stack does not overflow, beginning with that of the
/// task with the given `stack_limit`. Returns whether it is able to do that.
///
/// # Safety
/// The process stack must not be in use yet.
pub(super) unsafe fn enable_stack_guard(stack_limit: *mut u32) -> bool {
    // SAFETY: up to the caller.
    unsafe { psplim::write(stack_limit.wrapping_byte_sub(GUARD_OFFSET) as u32) };
    true
}

/// Whether the fault that is being handled is due to an overflow of the stack that begins at `base`.
pub(crate) fn overflow_caused_fault(_base: usize) -> bool {
    /// Set in CFSR if a stack pointer was about to go below its limit.
    const STACK_OVERFLOW: u32 = 1 << 20;
    /// Set in ICSR if no other exception is active. Otherwise, it was the stack of an interrupt
    /// handler, for which the application can set a limit.
    const ONLY_EXCEPTION: u32 = 1 << 11;
    // SAFETY: these registers can be read at any time without side effects.
    let (status, control) = unsafe { ((*SCB::PTR).cfsr.read(), (*SCB::PTR).icsr.read()) };
    status & STACK_OVERFLOW != 0 && control & ONLY_EXCEPTION != 0
}

/// # Safety
/// Only to be called by the processor.
#[cfg(feature = "fault-handler")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn UsageFault() -> ! {
    naked_asm!("b {}", sym super::HardFault)
}
