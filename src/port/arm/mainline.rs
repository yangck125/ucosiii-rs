//! ARMv7-M and ARMv8-M Mainline, with or without FPU.

#[cfg_attr(armv8m, path = "psplim.rs")]
#[cfg_attr(not(armv8m), path = "mpu.rs")]
mod guard;

use core::{
    arch::{asm, naked_asm},
    mem::offset_of,
    num::NonZeroU8,
    sync::atomic::Ordering::Relaxed,
};

use cortex_m::{
    peripheral::{NVIC, SCB},
    register::{basepri, primask},
};

pub(crate) use self::guard::overflow_caused_fault;
use self::guard::{GUARD_OFFSET, GUARD_REGISTER, OVERFLOW_EXCEPTION, enable_stack_guard};
use super::{CANARY, CANARY_OFFSET, active_exception, stack_overflow};
use crate::{
    config::{IRQ_CEILING, STACK_GUARD},
    critical,
    kernel::{SWITCH, Switch},
    task::STACK_PAINT,
    tcb::Tcb,
};

// ---- Interrupts ----

/// The previous value of PRIMASK or, if there is an [`IRQ_CEILING`], of BASEPRI.
#[derive(Clone, Copy)]
pub(crate) struct Mask(u32);

impl Mask {
    /// Whether this kept PendSV from running.
    #[inline]
    pub fn is_masked(self) -> bool {
        self.0 != 0 || (IRQ_CEILING.is_some() && primask::read().is_inactive())
    }
}

#[inline]
pub(crate) fn mask() -> Mask {
    let outer;
    // SAFETY: masking interrupts is always sound. As the assembly is not declared `nomem`, the
    // compiler does not move memory accesses across it.
    unsafe {
        if let Some(ceiling) = IRQ_CEILING {
            check_irq_priority(ceiling);
            // BASEPRI_MAX ignores writes that would unmask anything.
            asm!(
                "mrs {}, BASEPRI",
                "msr BASEPRI_MAX, {}",
                out(reg) outer,
                in(reg) u32::from(ceiling.get()),
                options(nostack, preserves_flags),
            );
        } else {
            asm!("mrs {}, PRIMASK", "cpsid i", out(reg) outer, options(nostack, preserves_flags));
        }
    }
    Mask(outer)
}

/// # Safety
/// Ends the critical section begun by the `mask` call that returned `outer`.
#[inline]
pub(crate) unsafe fn unmask(outer: Mask) {
    // SAFETY: up to the caller.
    unsafe {
        if IRQ_CEILING.is_some() {
            asm!("msr BASEPRI, {}", in(reg) outer.0, options(nostack, preserves_flags));
        } else {
            asm!("msr PRIMASK, {}", in(reg) outer.0, options(nostack, preserves_flags));
        }
    }
}

/// Panics in an interrupt handler that [`IRQ_CEILING`] exempts from masking. Going on would
/// corrupt the kernel data that it may have interrupted the kernel in modifying.
#[inline]
fn check_irq_priority(ceiling: NonZeroU8) {
    #[cold]
    #[inline(never)]
    fn check(exception: usize, ceiling: NonZeroU8) {
        // SAFETY: these registers can be read at any time without side effects.
        let priority = unsafe {
            match exception {
                16.. => (*NVIC::PTR).ipr[exception - 16].read(),
                4.. => (*SCB::PTR).shpr[exception - 4].read(),
                _ => 0,
            }
        };
        assert!(
            priority >= ceiling.get(),
            "kernel call from an interrupt above UCOSIII_IRQ_CEILING"
        );
    }

    let exception = active_exception();
    if exception != 0 {
        check(exception, ceiling);
    }
}

// ---- Context switch ----

/// r4 to r11 and the exception return value.
pub(super) const CORE_REGISTERS: usize = 9;

/// What [`PendSV`] restores when it switches to a new task.
pub(super) fn initial_registers() -> [u32; CORE_REGISTERS] {
    [0, 0, 0, 0, 0, 0, 0, 0, exception_return()]
}

/// The value which makes the processor return to thread mode and the process stack, without
/// floating-point registers.
fn exception_return() -> u32 {
    #[cfg(armv8m)]
    {
        /// Set if the address is in secure memory. In the non-secure state, and on chips that do not
        /// distinguish between the two, this is always 0.
        const SECURE: u32 = 1 << 22;
        let attributes: u32;
        // SAFETY: only looks up the attributes of the address at which it is itself.
        unsafe {
            asm!("mov {0}, pc", "tt {0}, {0}", out(reg) attributes,
                options(nomem, nostack, preserves_flags));
        }
        if attributes & SECURE == 0 {
            return 0xFFFF_FFBC;
        }
    }
    0xFFFF_FFFD
}

/// Saves the context of `SWITCH.current`, makes `SWITCH.next` the current task, and restores the
/// context of that.
///
/// The processor itself saves r0 to r3, r12, lr, pc and xpsr, and if the task has used the FPU,
/// also s0 to s15 and fpscr. The latter shows in bit 4 of the exception return value being clear.
/// Without an FPU, that bit is always set. This is not decided at compile time because the ABI of
/// the target does not tell whether the program uses the FPU.
///
/// # Safety
/// Only to be called by the processor.
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn PendSV() {
    naked_asm!(
        "mrs    r0, psp",
        "movw   r3, #:lower16:{switch}",
        "movt   r3, #:upper16:{switch}",
        "ldr    r2, [r3, #{current}]",

        // Make sure that the registers fit on the stack before writing to it.
        "ldr    r1, [r2, #{stack_limit}]",
        "tst    lr, #0x10",
        "it     eq",
        "subeq  r0, #64",
        "cmp    r0, r1",
        "blo    3f",
        ".if    {canary}",
        "ldr    r12, [r1, #-{canary_offset}]",
        "cmp    r12, #{paint}",
        "bne    3f",
        ".endif",

        // The assembler rejects the mnemonics of FPU instructions if the target has no FPU, and
        // with LTO also if it has one.
        "tst    lr, #0x10",
        "bne    1f",
        ".inst.w 0xec808a10", // vstmia r0, {{s16-s31}}
        "1:",
        "stmdb  r0!, {{r4-r11, lr}}",
        "str    r0, [r2, #{sp}]",

        // An interrupt handler that changes `next` compares it with `current`, so it must not
        // get to see one without the other.
        "cpsid  i",
        "ldr    r2, [r3, #{next}]",
        "str    r2, [r3, #{current}]",
        "cpsie  i",

        // Protect another stack. This takes effect with the exception return at the latest, and
        // until then, it does not matter which one is protected.
        ".if    {armv8m} || {stack_guard}",
        "ldr    r1, [r2, #{stack_limit}]",
        "sub    r1, #{guard_offset}",
        ".if    {armv8m}",
        "msr    psplim, r1",
        ".else",
        "movw   r3, #:lower16:{guard_register}",
        "movt   r3, #:upper16:{guard_register}",
        "ldr    r3, [r3]",
        "str    r1, [r3]",
        "dsb",
        ".endif",
        ".endif",

        "ldr    r0, [r2, #{sp}]",
        "ldmia  r0!, {{r4-r11, lr}}",
        "tst    lr, #0x10",
        "bne    2f",
        ".inst.w 0xecb08a10", // vldmia r0!, {{s16-s31}}
        "2:",
        "msr    psp, r0",
        "bx     lr",

        "3:",
        "mov    r0, r2",
        "b      {overflow}",

        switch = sym SWITCH,
        current = const offset_of!(Switch, current),
        next = const offset_of!(Switch, next),
        sp = const offset_of!(Tcb, sp),
        stack_limit = const offset_of!(Tcb, stack_limit),
        canary = const CANARY as usize,
        canary_offset = const CANARY_OFFSET,
        paint = const STACK_PAINT,
        overflow = sym stack_overflow,
        armv8m = const cfg!(armv8m) as usize,
        stack_guard = const STACK_GUARD,
        guard_offset = const GUARD_OFFSET,
        guard_register = sym GUARD_REGISTER,
    )
}

/// Whether an interrupt handler that calls this has interrupted the context switch.
pub(super) fn is_switching() -> bool {
    /// Set in SHCSR while PendSV is active.
    const PENDSV_ACTIVE: u32 = 1 << 10;
    // SAFETY: the register can be read at any time.
    unsafe { (*SCB::PTR).shcsr.read() & PENDSV_ACTIVE != 0 }
}

// ---- Startup ----

/// Does what the context switch relies on. The first one will be away from `idle`.
///
/// # Safety
/// The stack of `idle` must be prepared, and the process stack must not be in use yet.
pub(super) unsafe fn prepare_for_switches(idle: &'static Tcb) {
    if let Some(ceiling) = IRQ_CEILING {
        // Bits that the chip does not implement read as zero. With these, critical sections would
        // not mask everything that they should, and possibly nothing at all.
        let effective = critical::with(|_| basepri::read());
        assert!(effective == ceiling.get(), "UCOSIII_IRQ_CEILING uses bits that the chip ignores");
    }

    // SAFETY: up to the caller.
    let guarded = unsafe { enable_stack_guard(idle.stack_limit.load(Relaxed)) };
    if guarded && cfg!(feature = "fault-handler") {
        // An overflow would raise HardFault otherwise, and also does if interrupts are masked, as
        // they are in parts of the kernel. That would do, but debuggers can stop the processor there,
        // before the cause gets reported.
        //
        // SAFETY: the handler of this exception is in the module `guard`.
        unsafe { cortex_m::Peripherals::steal().SCB.enable(OVERFLOW_EXCEPTION) };
    }
}

// ---- Faults ----

/// Handles [`OVERFLOW_EXCEPTION`] and all other faults, unless the application has enabled exceptions
/// for these.
///
/// # Safety
/// Only to be called by the processor.
#[cfg(feature = "fault-handler")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn HardFault() -> ! {
    naked_asm!(
        // Find out on which stack the processor has saved the registers.
        "tst    lr, #4",
        "ite    eq",
        "mrseq  r0, msp",
        "mrsne  r0, psp",
        "b      {report}",
        report = sym super::report_fault,
    )
}

#[cfg(feature = "fault-handler")]
pub(super) fn fault(pc: u32) -> ! {
    // SAFETY: the register can be read at any time.
    let status = unsafe { (*SCB::PTR).cfsr.read() };
    panic!("fault at {pc:#010x}, CFSR {status:#010x}");
}
