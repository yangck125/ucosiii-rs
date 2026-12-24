//! Port for ARMv7-M and ARMv7E-M: Cortex-M3, M4 and M7, with or without FPU.
//!
//! Tasks run on the process stack, interrupt handlers on the main stack. All context switches
//! are made by PendSV, which has the lowest priority and so never interrupts a handler. This is
//! why interrupt handlers do not need to announce themselves to the kernel.

#![allow(unsafe_code)]

use core::{
    arch::{asm, naked_asm},
    mem::offset_of,
    num::NonZeroU8,
    ptr,
    sync::atomic::Ordering::Relaxed,
};

#[cfg(feature = "systick")]
use cortex_m::peripheral::{SYST, syst::SystClkSource};
use cortex_m::{
    peripheral::{NVIC, SCB, scb::SystemHandler},
    register::{basepri, primask},
};

use super::Entry;
#[cfg(feature = "systick")]
use crate::config::TICK_HZ;
use crate::{
    config::IRQ_CEILING,
    critical,
    kernel::{self, IDLE, SWITCH, Switch},
    task::{STACK_PAINT, Stack, TaskHandle},
    tcb::{TaskRef, Tcb},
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

/// Number of the active exception, 0 if there is none.
#[inline]
fn active_exception() -> usize {
    let number;
    // SAFETY: only reads a register.
    unsafe { asm!("mrs {}, IPSR", out(reg) number, options(nomem, nostack, preserves_flags)) };
    number
}

#[inline]
pub(crate) fn in_isr() -> bool {
    active_exception() != 0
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

#[inline]
pub(crate) fn pend_switch() {
    SCB::set_pendsv();
}

#[inline]
pub(crate) fn barrier() {
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
}

/// r4 to r11 and the exception return value.
const CORE_REGISTERS: usize = 9;

/// What has to be left of a stack before a context switch: space for the core registers, and a
/// word that never gets overwritten unless the stack overflows.
pub(crate) const GUARD_WORDS: usize = CORE_REGISTERS + 1;

/// Gives `task` the context of one that was interrupted right before calling `entry(arg)`.
///
/// # Safety
/// `end` must be aligned to 8 bytes and preceded by enough free stack.
pub(crate) unsafe fn init_context(task: TaskRef, end: *mut u32, entry: Entry, arg: *mut ()) {
    /// Return to thread mode and the process stack, without floating-point registers.
    const EXC_RETURN: u32 = 0xFFFF_FFFD;
    /// Thumb state.
    const XPSR: u32 = 1 << 24;
    /// Marks the outermost frame for debuggers.
    const NO_RETURN: u32 = 0xFFFF_FFFF;

    #[rustfmt::skip]
    let context: [u32; CORE_REGISTERS + 8] = [
        // Restored by PendSV: r4 to r11, lr
        0, 0, 0, 0, 0, 0, 0, 0, EXC_RETURN,
        // Restored by the exception return: r0 to r3, r12, lr, pc, xpsr
        arg as u32, 0, 0, 0, 0, NO_RETURN, entry as usize as u32 & !1, XPSR,
    ];
    let sp = end.wrapping_sub(context.len());
    // SAFETY: up to the caller.
    unsafe { sp.cast::<[u32; CORE_REGISTERS + 8]>().write(context) };
    task.sp.store(sp, Relaxed);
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
        "ldr    r12, [r1, #-{guard}]",
        "cmp    r12, #{paint}",
        "bne    3f",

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
        guard = const GUARD_WORDS * 4,
        paint = const STACK_PAINT,
        overflow = sym stack_overflow,
    )
}

extern "C" fn stack_overflow(task: TaskRef) -> ! {
    panic!("stack overflow in task '{}'", TaskHandle(task).name());
}

// ---- Startup ----

/// The idle task runs nothing but the loop in [`start_without_tick`], so its stack only has to
/// hold its context, of which the processor saves 8 words.
static IDLE_STACK: Stack<{ GUARD_WORDS + 8 }> = Stack::new();

/// Starts multitasking, with SysTick providing [`TICK_HZ`] ticks per second.
///
/// `core_clock_hz` is the frequency of the processor clock. Panics if it cannot be divided down
/// to the tick rate.
#[doc(alias = "OSStart")]
#[cfg(feature = "systick")]
pub fn start(mut syst: SYST, core_clock_hz: u32) -> ! {
    let reload = (core_clock_hz / TICK_HZ).wrapping_sub(1);
    assert!((1..1 << 24).contains(&reload), "SysTick cannot provide TICK_HZ from this clock");

    cortex_m::interrupt::disable();
    // SAFETY: only the kernel uses this exception.
    unsafe { cortex_m::Peripherals::steal().SCB.set_priority(SystemHandler::SysTick, 0xFF) };
    syst.set_clock_source(SystClkSource::Core);
    syst.set_reload(reload);
    syst.clear_current();
    syst.enable_interrupt();
    syst.enable_counter();
    start_without_tick()
}

#[cfg(feature = "systick")]
#[unsafe(no_mangle)]
extern "C" fn SysTick() {
    kernel::tick();
}

/// Starts multitasking without a source of ticks.
///
/// The application must call [`time::tick`](crate::time::tick) from the interrupt handler of a
/// timer. Until it does, delays and timeouts do not end.
///
/// Panics if the kernel has been started already.
pub fn start_without_tick() -> ! {
    // PendSV must not run before the process stack is set up. The idle loop unmasks interrupts.
    cortex_m::interrupt::disable();

    // The idle task is the current one before the kernel is started. Later, it is only while the
    // loop below or an interrupt handler is running.
    let started = !ptr::eq(critical::with(kernel::current), &IDLE) || in_isr();
    assert!(!started, "the kernel can only be started once, from main");
    if let Some(ceiling) = IRQ_CEILING {
        // Bits that the chip does not implement read as zero. With these, critical sections would
        // not mask everything that they should, and possibly nothing at all.
        let effective = critical::with(|_| basepri::read());
        assert!(effective == ceiling.get(), "UCOSIII_IRQ_CEILING uses bits that the chip ignores");
    }

    // SAFETY: only the kernel uses this exception.
    unsafe { cortex_m::Peripherals::steal().SCB.set_priority(SystemHandler::PendSV, 0xFF) };
    // SAFETY: this happens only once, as checked above.
    let idle_stack = unsafe { IDLE_STACK.prepare(&IDLE) };
    critical::with(kernel::start);

    // From here on, this is the idle task. Interrupt handlers continue on the stack used so far,
    // below what is already there. The variables of the caller, which never returns, stay valid.
    //
    // SAFETY: the loop does not use the stack, and the context switch preserves its registers.
    unsafe {
        asm!(
            "msr  PSP, {stack}",
            // Selects the process stack, and clears the flag which says that the FPU is in use.
            "msr  CONTROL, {control}",
            "isb",
            "cpsie i",
            "2:",
            "dsb",
            "wfi",
            "b    2b",
            stack = in(reg) idle_stack,
            control = in(reg) 2,
            options(noreturn),
        )
    }
}
