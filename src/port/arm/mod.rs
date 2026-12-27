//! Port for Cortex-M.
//!
//! Tasks run on the process stack, interrupt handlers on the main stack. All context switches
//! are made by PendSV, which has the lowest priority and so never interrupts a handler. This is
//! why interrupt handlers do not need to announce themselves to the kernel.
//!
//! The architectures differ in how they mask interrupts, in the instructions that are available to
//! the context switch, and in what they do about stack overflows:
//!
//! | | cfg | mask | overflows are noticed by |
//! |---|---|---|---|
//! | ARMv6-M (Cortex-M0, M0+) | | PRIMASK | the next context switch |
//! | ARMv7-M (M3, M4, M7) | `mainline` | PRIMASK or BASEPRI | the MPU, if there is one |
//! | ARMv8-M Baseline (M23) | `armv8m` | PRIMASK | the next context switch |
//! | ARMv8-M Mainline (M33, M35P, M55, M85) | `armv8m`, `mainline` | PRIMASK or BASEPRI | the processor |

#![allow(unsafe_code)]

#[cfg_attr(mainline, path = "mainline.rs")]
#[cfg_attr(not(mainline), path = "baseline.rs")]
mod arch;

#[cfg(all(feature = "systick", feature = "embedded-hal"))]
use core::sync::atomic::AtomicU32;
use core::{arch::asm, ptr, sync::atomic::Ordering::Relaxed};

#[cfg(feature = "systick")]
use cortex_m::peripheral::{SYST, syst::SystClkSource};
use cortex_m::{peripheral::SCB, register::psp};

use self::arch::CORE_REGISTERS;
pub(crate) use self::arch::{Mask, mask, unmask};
use super::Entry;
#[cfg(feature = "systick")]
use crate::config::TICK_HZ;
use crate::{
    config::STACK_GUARD,
    critical::{self, Cs, CsCell},
    kernel::{self, IDLE, SWITCH},
    task::{STACK_PAINT, Stack},
    tcb::TaskRef,
};

// ---- Interrupts ----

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

/// Whether the word in front of the space reserved by [`RESERVED_WORDS`] shows if the stack has
/// overflowed. It never gets overwritten otherwise. This is the last word of the stack guard if
/// there is one, and takes up space on the stack if there is none. It is not necessary where the
/// processor checks the stack pointer itself.
const CANARY: bool = cfg!(not(all(mainline, armv8m)));

/// What has to be left of a stack before a context switch: space for the registers that it saves.
pub(crate) const RESERVED_WORDS: usize = CORE_REGISTERS + (CANARY && STACK_GUARD == 0) as usize;

/// Position of the canary, to be subtracted from `Tcb::stack_limit`.
const CANARY_OFFSET: usize = 4 * (CORE_REGISTERS + 1);

/// Gives `task` the context of one that was interrupted right before calling `entry(arg)`.
///
/// # Safety
/// `end` must be aligned to 8 bytes and preceded by enough free stack.
pub(crate) unsafe fn init_context(task: TaskRef, end: *mut u32, entry: Entry, arg: *mut ()) {
    /// Thumb state.
    const XPSR: u32 = 1 << 24;
    /// Marks the outermost frame for debuggers.
    const NO_RETURN: u32 = 0xFFFF_FFFF;

    /// What PendSV restores, followed by what the exception return does.
    #[repr(C)]
    struct Context {
        core_registers: [u32; CORE_REGISTERS],
        /// r0 to r3, r12, lr, pc, xpsr
        frame: [u32; 8],
    }

    let context = Context {
        core_registers: arch::initial_registers(),
        frame: [arg as u32, 0, 0, 0, 0, NO_RETURN, entry as usize as u32 & !1, XPSR],
    };
    let sp = end.cast::<Context>().wrapping_sub(1);
    // SAFETY: up to the caller.
    unsafe { sp.write(context) };
    task.sp.store(sp.cast(), Relaxed);
}

// ---- Stack overflows and other faults ----

extern "C" fn stack_overflow(task: TaskRef) -> ! {
    panic!("stack overflow in task '{}'", peek(&task.name).unwrap_or_default());
}

/// Returns the content of `cell`. Unlike [`critical::with`], this is also possible in the handlers
/// of faults, which are more urgent than any [`IRQ_CEILING`](crate::config::IRQ_CEILING).
fn peek<T: Copy>(cell: &CsCell<T>) -> T {
    // SAFETY: interrupts are masked, and code that was interrupted by a fault does not continue
    // before the handler returns.
    cortex_m::interrupt::free(|_| cell.get(unsafe { Cs::new() }))
}

/// Panics if the stack of the running task has overflowed.
///
/// The kernel does this by itself at every context switch. Where the processor can tell that a stack
/// overflows, because it has an MPU or is a Cortex-M33 or similar, it raises a fault. The handler that
/// the default feature `fault-handler` provides then does the same. Without it, the handler of the
/// application should call this function:
///
/// ```ignore
/// #[exception]
/// unsafe fn HardFault(frame: &ExceptionFrame) -> ! {
///     ucosiii::check_stack();
///     panic!("{frame:?}")
/// }
/// ```
#[doc(alias = "OSRedzoneHitHook")]
pub fn check_stack() {
    let task = peek(&SWITCH.current);
    let limit = task.stack_limit.load(Relaxed);
    if limit.is_null() {
        // The kernel has not been started yet.
        return;
    }
    let base = limit.wrapping_sub(RESERVED_WORDS) as usize;
    // During a context switch, which includes a check of its own, the stack pointer may still be that
    // of the previous task.
    let too_low = !arch::is_switching() && (psp::read() as usize) < base;
    // SAFETY: the canary is part of the task's memory.
    let canary = || unsafe { limit.wrapping_byte_sub(CANARY_OFFSET).read_volatile() };
    if too_low || CANARY && canary() != STACK_PAINT || arch::overflow_caused_fault(base) {
        stack_overflow(task);
    }
}

/// Where the handlers of faults end up.
#[cfg(feature = "fault-handler")]
extern "C" fn report_fault(registers: *const [u32; 8]) -> ! {
    check_stack();
    // SAFETY: the processor has saved r0 to r3, r12, lr, pc and xpsr there.
    let [.., pc, _xpsr] = unsafe { registers.read() };
    arch::fault(pc)
}

// ---- Startup ----

/// Positions of the priorities in the register that [`set_lowest_priority`] writes to.
const PENDSV: u32 = 16;
#[cfg(feature = "systick")]
const SYSTICK: u32 = 24;

/// Keeps an exception that the kernel uses from preempting any interrupt handler.
///
/// Interrupts have to be masked. Unlike `cortex_m`, this accesses the register as a whole, because
/// Cortex-M23 does not support anything else.
fn set_lowest_priority(exception: u32) {
    const SHPR3: *mut u32 = 0xE000_ED20 as *mut u32;
    // SAFETY: the register always exists, and only the kernel uses this exception.
    unsafe { SHPR3.write_volatile(SHPR3.read_volatile() | 0xFF << exception) };
}

/// The idle task runs nothing but the loop in [`start_without_tick`], so its stack only has to
/// hold its context, of which the processor saves 8 words.
static IDLE_STACK: Stack<{ (RESERVED_WORDS + 8).next_multiple_of(2) }> = Stack::new();

/// Frequency of the processor clock, which drives SysTick. It is 0 if the kernel has not been started,
/// or only with [`start_without_tick`].
#[cfg(all(feature = "systick", feature = "embedded-hal"))]
static CORE_CLOCK_HZ: AtomicU32 = AtomicU32::new(0);

/// Starts multitasking, with SysTick providing [`TICK_HZ`] ticks per second.
///
/// `core_clock_hz` is the frequency of the processor clock. Panics if it cannot be divided down
/// to the tick rate.
#[doc(alias = "OSStart")]
#[cfg(feature = "systick")]
pub fn start(mut syst: SYST, core_clock_hz: u32) -> ! {
    let reload = (core_clock_hz / TICK_HZ).wrapping_sub(1);
    assert!((1..1 << 24).contains(&reload), "SysTick cannot provide TICK_HZ from this clock");
    #[cfg(feature = "embedded-hal")]
    CORE_CLOCK_HZ.store(core_clock_hz, Relaxed);

    cortex_m::interrupt::disable();
    set_lowest_priority(SYSTICK);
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
    kernel::advance(1);
}

/// Keeps the processor busy for `count / per_second` seconds, or a little longer. Returns `false` if
/// there is no clock to measure this with.
#[cfg(all(feature = "embedded-hal", feature = "systick"))]
pub(crate) fn busy_wait(count: u32, per_second: u32) -> bool {
    let clock = CORE_CLOCK_HZ.load(Relaxed);
    if clock == 0 {
        return false;
    }
    // SAFETY: these registers can be read at any time without side effects.
    let (current, period) = unsafe {
        let syst = &*SYST::PTR;
        (|| syst.cvr.read(), syst.rvr.read() + 1)
    };
    // First of all, as the division takes time as well, on Cortex-M0 even a lot.
    let mut last = current();
    let cycles = (u64::from(count) * u64::from(clock)).div_ceil(per_second.into());
    let mut elapsed = 0;
    // One more, as the first of them may be just about to end.
    while elapsed <= cycles {
        // This counts down. If something else keeps the processor busy for more than a period, the
        // delay gets longer than necessary.
        let now = current();
        elapsed += u64::from(if now <= last { last - now } else { last + period - now });
        last = now;
    }
    true
}

#[cfg(all(feature = "embedded-hal", not(feature = "systick")))]
pub(crate) fn busy_wait(_count: u32, _per_second: u32) -> bool {
    false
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

    set_lowest_priority(PENDSV);
    // SAFETY: this happens only once, as checked above, and the process stack is not in use yet.
    unsafe {
        let end = IDLE_STACK.prepare(&IDLE);
        arch::prepare_for_switches(&IDLE);
        psp::write(end as u32);
    }
    critical::with(kernel::start);

    // From here on, this is the idle task. Interrupt handlers continue on the stack used so far,
    // below what is already there. The variables of the caller, which never returns, stay valid.
    //
    // SAFETY: the loop does not use the stack, and the context switch preserves its registers.
    unsafe {
        asm!(
            // Selects the process stack, and clears the flag which says that the FPU is in use.
            "msr  CONTROL, {control}",
            "isb",
            "cpsie i",
            "2:",
            "dsb",
            "wfi",
            "b    2b",
            control = in(reg) 2,
            options(noreturn),
        )
    }
}
