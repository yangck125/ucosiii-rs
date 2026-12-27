//! Protection from stack overflows by the MPU of ARMv7-M.

#[cfg(feature = "fault-handler")]
use core::arch::naked_asm;
use core::{
    ptr,
    sync::atomic::{AtomicPtr, AtomicU32, Ordering::Relaxed},
};

use cortex_m::peripheral::{MPU, SCB, scb::Exception};

use crate::{config::STACK_GUARD, port::RESERVED_WORDS};

/// What the processor raises when a stack overflows.
pub(super) const OVERFLOW_EXCEPTION: Exception = Exception::MemoryManagement;

/// The region of the MPU that keeps the running task from writing to its stack guard. Of all that
/// overlap, the one with the highest number counts, and no Cortex-M has less than 8 or none.
const GUARD_REGION: u8 = 7;

/// Selects [`GUARD_REGION`] when written to `MPU_RBAR` together with the address.
const SELECT_REGION: usize = 1 << 4 | GUARD_REGION as usize;

/// What to subtract from `Tcb::stack_limit` to get the value of `MPU_RBAR` for the task.
pub(super) const GUARD_OFFSET: usize = 4 * RESERVED_WORDS + STACK_GUARD - SELECT_REGION;

/// Where the context switch writes the position of the stack guard: `MPU_RBAR`, or if the chip has
/// no MPU, and therefore no such register either, a variable that serves no other purpose.
pub(super) static GUARD_REGISTER: AtomicPtr<u32> = {
    static UNUSED: AtomicU32 = AtomicU32::new(0);
    AtomicPtr::new(UNUSED.as_ptr())
};

/// Makes the MPU protect the stack guard of the running task, beginning with the task that has the
/// given `stack_limit`. Returns whether there is an MPU to do that.
///
/// # Safety
/// The process stack must not be in use yet.
pub(super) unsafe fn enable_stack_guard(stack_limit: *mut u32) -> bool {
    const ENABLE: u32 = 1;
    const USE_DEFAULT_MAP: u32 = 1 << 2;
    /// Read-only (AP) and not executable (XN), but otherwise like the RAM around it: normal memory,
    /// write-back, write and read allocate (TEX, C and B).
    const ATTRIBUTES: u32 = 1 << 28 | 0b101 << 24 | 0b001 << 19 | 1 << 17 | 1 << 16;

    // SAFETY: the type register always exists, and the others if it is not 0. The new region does
    // not affect anything but the stack guards. Apart from that, everything can still be accessed
    // as before.
    unsafe {
        let mpu = &*MPU::PTR;
        let regions = mpu._type.read() >> 8 & 0xFF;
        if STACK_GUARD == 0 || regions <= GUARD_REGION.into() {
            return false;
        }
        let size = STACK_GUARD.trailing_zeros() - 1;
        let in_use = mpu.ctrl.read() & ENABLE != 0;
        if in_use {
            mpu.rnr.write(GUARD_REGION.into());
            assert!(mpu.rasr.read() & ENABLE == 0, "the kernel needs region 7 of the MPU");
        } else {
            // They contain arbitrary values after a reset.
            for region in 0..regions {
                mpu.rnr.write(region);
                mpu.rasr.write(0);
            }
        }
        mpu.rbar.write(stack_limit.wrapping_byte_sub(GUARD_OFFSET) as u32);
        mpu.rasr.write(ATTRIBUTES | size << 1 | ENABLE);
        if !in_use {
            mpu.ctrl.write(USE_DEFAULT_MAP | ENABLE);
        }
        GUARD_REGISTER.store(ptr::from_ref(&mpu.rbar).cast_mut().cast(), Relaxed);
    }
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
    true
}

/// Whether the fault that is being handled is due to an overflow of the stack that begins at `base`.
///
/// There is no address if the processor itself failed to save registers for an exception, but the
/// stack pointer has moved nevertheless.
pub(crate) fn overflow_caused_fault(base: usize) -> bool {
    /// Set in CFSR if MMFAR contains the address that caused the fault.
    const ADDRESS_VALID: u32 = 1 << 7;
    // SAFETY: these registers can be read at any time without side effects.
    let (status, address) = unsafe { ((*SCB::PTR).cfsr.read(), (*SCB::PTR).mmfar.read() as usize) };
    status & ADDRESS_VALID != 0 && (base - STACK_GUARD..base).contains(&address)
}

/// # Safety
/// Only to be called by the processor.
#[cfg(feature = "fault-handler")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn MemoryManagement() -> ! {
    naked_asm!("b {}", sym super::HardFault)
}
