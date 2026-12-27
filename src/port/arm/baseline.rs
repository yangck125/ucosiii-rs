//! ARMv6-M and ARMv8-M Baseline.
//!
//! These have fewer instructions, most of which can only use the registers r0 to r7. There is no FPU,
//! no BASEPRI, and nothing that tells the reason for a fault.

use core::{
    arch::{asm, naked_asm},
    mem::offset_of,
};

use super::{CANARY_OFFSET, stack_overflow};
use crate::{
    config::IRQ_CEILING,
    kernel::{SWITCH, Switch},
    task::STACK_PAINT,
    tcb::Tcb,
};

const _: () = assert!(
    IRQ_CEILING.is_none(),
    "UCOSIII_IRQ_CEILING requires a processor that can mask only some interrupts, unlike Cortex-M0"
);

// ---- Interrupts ----

/// The previous value of PRIMASK.
#[derive(Clone, Copy)]
pub(crate) struct Mask(u32);

impl Mask {
    /// Whether this kept PendSV from running.
    #[inline]
    pub fn is_masked(self) -> bool {
        self.0 != 0
    }
}

#[inline]
pub(crate) fn mask() -> Mask {
    let outer;
    // SAFETY: masking interrupts is always sound. As the assembly is not declared `nomem`, the
    // compiler does not move memory accesses across it.
    unsafe {
        asm!("mrs {}, PRIMASK", "cpsid i", out(reg) outer, options(nostack, preserves_flags));
    }
    Mask(outer)
}

/// # Safety
/// Ends the critical section begun by the `mask` call that returned `outer`.
#[inline]
pub(crate) unsafe fn unmask(outer: Mask) {
    // SAFETY: up to the caller.
    unsafe { asm!("msr PRIMASK, {}", in(reg) outer.0, options(nostack, preserves_flags)) };
}

// ---- Context switch ----

/// r4 to r11. The exception return value is the same for all tasks.
pub(super) const CORE_REGISTERS: usize = 8;

/// What [`PendSV`] restores when it switches to a new task.
pub(super) fn initial_registers() -> [u32; CORE_REGISTERS] {
    [0; CORE_REGISTERS]
}

/// Saves the context of `SWITCH.current`, makes `SWITCH.next` the current task, and restores the
/// context of that. The processor itself saves r0 to r3, r12, lr, pc and xpsr.
///
/// # Safety
/// Only to be called by the processor.
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn PendSV() {
    naked_asm!(
        "mrs    r0, psp",
        "ldr    r3, 4f",
        "ldr    r2, [r3, #{current}]",

        // Make sure that the registers fit on the stack before writing to it.
        "ldr    r1, [r2, #{stack_limit}]",
        "cmp    r0, r1",
        "blo    3f",

        "subs   r0, #32",
        "str    r0, [r2, #{sp}]",
        "stmia  r0!, {{r4-r7}}",
        "mov    r4, r8",
        "mov    r5, r9",
        "mov    r6, r10",
        "mov    r7, r11",
        "stmia  r0!, {{r4-r7}}",

        "subs   r1, #{canary_offset}",
        "ldr    r1, [r1]",
        "ldr    r4, 5f",
        "cmp    r1, r4",
        "bne    3f",

        // An interrupt handler that changes `next` compares it with `current`, so it must not
        // get to see one without the other. The same applies to `current` and the stack pointer,
        // see `is_switching`.
        "cpsid  i",
        "ldr    r2, [r3, #{next}]",
        "str    r2, [r3, #{current}]",
        "ldr    r0, [r2, #{sp}]",
        "adds   r0, #16",
        "ldmia  r0!, {{r4-r7}}",
        "mov    r8, r4",
        "mov    r9, r5",
        "mov    r10, r6",
        "mov    r11, r7",
        "msr    psp, r0",
        "cpsie  i",

        "subs   r0, #32",
        "ldmia  r0!, {{r4-r7}}",
        "bx     lr",

        "3:",
        "mov    r0, r2",
        "bl     {overflow}",

        ".p2align 2",
        "4:",
        ".word  {switch}",
        "5:",
        ".word  {paint}",

        switch = sym SWITCH,
        current = const offset_of!(Switch, current),
        next = const offset_of!(Switch, next),
        sp = const offset_of!(Tcb, sp),
        stack_limit = const offset_of!(Tcb, stack_limit),
        canary_offset = const CANARY_OFFSET,
        paint = const STACK_PAINT,
        overflow = sym stack_overflow,
    )
}

/// Whether an interrupt handler that calls this has interrupted the context switch. There is no way to
/// find out, but interrupts are masked while it would matter.
pub(super) fn is_switching() -> bool {
    false
}

/// # Safety
/// There are no requirements here.
pub(super) unsafe fn prepare_for_switches(_idle: &'static Tcb) {}

// ---- Faults ----

pub(super) fn overflow_caused_fault(_base: usize) -> bool {
    false
}

/// All faults lead here.
///
/// # Safety
/// Only to be called by the processor.
#[cfg(feature = "fault-handler")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn HardFault() -> ! {
    naked_asm!(
        // Find out on which stack the processor has saved the registers.
        "mrs    r0, msp",
        "movs   r1, #4",
        "mov    r2, lr",
        "tst    r1, r2",
        "beq    1f",
        "mrs    r0, psp",
        "1:",
        "bl     {report}",
        report = sym super::report_fault,
    )
}

#[cfg(feature = "fault-handler")]
pub(super) fn fault(pc: u32) -> ! {
    panic!("fault at {pc:#010x}");
}
