//! Support for programs that test the kernel on a processor, which is usually emulated by QEMU:
//! interrupts, a clock, and how to report the result.

#![no_std]

use core::{
    cell::Cell,
    fmt::{self, Write},
    panic::PanicInfo,
};

use cortex_m::{
    Peripherals, asm,
    interrupt::InterruptNumber,
    peripheral::{MPU, NVIC},
};
use cortex_m_rt::exception;
use cortex_m_semihosting::{
    debug::{self, EXIT_FAILURE, EXIT_SUCCESS},
    hprintln,
};
use critical_section::Mutex;
use ucosiii::config::STACK_GUARD;

/// Ends the program and reports that the test has passed.
pub fn succeed() -> ! {
    debug::exit(EXIT_SUCCESS);
    unreachable!()
}

type Expectation = (&'static str, fn() -> !);
static EXPECTED_PANIC: Mutex<Cell<Option<Expectation>>> = Mutex::new(Cell::new(None));

/// From now on, a panic whose message begins like this means that the test has passed.
pub fn expect_panic(message: &'static str) {
    expect_panic_then(message, succeed);
}

/// From now on, a panic whose message begins like this leads to a call of `then`.
pub fn expect_panic_then(message: &'static str, then: fn() -> !) {
    critical_section::with(|cs| EXPECTED_PANIC.borrow(cs).set(Some((message, then))));
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    /// What is left of the expected beginning of the message.
    struct Expected(&'static str);

    impl Write for Expected {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            self.0 = match self.0.strip_prefix(text) {
                Some(rest) => rest,
                None if text.starts_with(self.0) => "",
                None => return Err(fmt::Error),
            };
            Ok(())
        }
    }

    cortex_m::interrupt::disable();
    let expected = critical_section::with(|cs| EXPECTED_PANIC.borrow(cs).take());
    if let Some((message, then)) = expected {
        let mut rest = Expected(message);
        if write!(rest, "{}", info.message()).is_ok() && rest.0.is_empty() {
            hprintln!("panicked as expected: {}", message);
            then()
        }
    }
    hprintln!("{}", info);
    debug::exit(EXIT_FAILURE);
    loop {}
}

/// What an application needs if it does without the handler of the kernel.
#[cfg(not(feature = "fault-handler"))]
#[exception]
unsafe fn HardFault(frame: &cortex_m_rt::ExceptionFrame) -> ! {
    ucosiii::check_stack();
    panic!("fault at {:#010x}", frame.pc());
}

#[cfg_attr(chip = "nrf51", path = "chip/nrf51.rs")]
#[cfg_attr(any(chip = "stm32f401", chip = "stm32f405"), path = "chip/stm32f4.rs")]
#[cfg_attr(not(any(chip = "nrf51", chip = "stm32f401", chip = "stm32f405")), path = "chip/mps2.rs")]
mod chip;
#[cfg(chip = "mps2_nonsecure")]
mod nonsecure;

pub use chip::{CORE_CLOCK_HZ, TIMER_CLOCK_HZ};

/// How many instructions the processor executes per second. In QEMU, each takes one nanosecond, no
/// matter what clocks the board has. For a real processor, this is a rough estimate.
pub const INSTRUCTIONS_PER_SECOND: u32 =
    if cfg!(chip = "stm32f401") { 10_000_000 } else { 1_000_000_000 };

/// Returns how often a clock ticks while the processor executes this many instructions.
pub const fn duration(instructions: u32, clock_hz: u32) -> u32 {
    (instructions as u64 * clock_hz as u64 / INSTRUCTIONS_PER_SECOND as u64) as u32
}

/// How many times longer the kernel takes, in comparison to optimised code for ARMv7-M.
pub const SLOWDOWN: u32 =
    if cfg!(debug_assertions) { 5 } else { 1 } * if cfg!(mainline) { 1 } else { 2 };

/// Interrupts of the chip.
#[derive(Clone, Copy)]
pub enum Irq {
    /// Only occurs when triggered by software, like `B` and `C`.
    A,
    B,
    C,
    /// See [`timer`].
    Timer,
}

// SAFETY: these exist.
unsafe impl InterruptNumber for Irq {
    fn number(self) -> u16 {
        chip::IRQ_NUMBERS[self as usize]
    }
}

type Handler = Mutex<Cell<fn()>>;
static HANDLERS: [Handler; 4] = [const { Mutex::new(Cell::new(|| {})) }; 4];

impl Irq {
    /// Calls `handler` when the interrupt occurs. Only the upper four bits of `priority` count.
    pub fn enable(self, priority: u8, handler: fn()) {
        critical_section::with(|cs| HANDLERS[self as usize].borrow(cs).set(handler));
        // SAFETY: no critical section relies on the priority.
        unsafe {
            Peripherals::steal().NVIC.set_priority(self, priority);
            NVIC::unmask(self);
        }
    }

    pub fn disable(self) {
        NVIC::mask(self);
        asm::dsb();
        asm::isb();
    }

    /// Unless something keeps it from running, the handler has finished when this returns.
    pub fn trigger(self) {
        NVIC::pend(self);
        asm::dsb();
        asm::isb();
    }
}

#[exception]
unsafe fn DefaultHandler(number: i16) {
    let Some(index) = chip::IRQ_NUMBERS.iter().position(|&n| n as i16 == number) else {
        panic!("unexpected interrupt {number}");
    };
    critical_section::with(|cs| HANDLERS[index].borrow(cs).get())();
}

/// Two timers of the chip.
pub mod timer {
    use crate::{TIMER_CLOCK_HZ, chip, duration};

    /// Prepares both.
    pub fn start() {
        chip::start_clock();
    }

    /// Returns the time since [`start`], in units of 1 / [`TIMER_CLOCK_HZ`] seconds.
    pub fn now() -> u32 {
        chip::clock()
    }

    /// Raises [`Irq::Timer`](super::Irq::Timer) after the processor has executed about this many
    /// instructions. The handler has to call this again.
    pub fn interrupt_after(instructions: u32) {
        chip::interrupt_after(duration(instructions, TIMER_CLOCK_HZ).max(4));
        cortex_m::asm::dsb();
    }
}

/// Whether the processor has an MPU. The script that runs QEMU can remove it.
pub fn has_mpu() -> bool {
    // SAFETY: the register always exists.
    unsafe { (*MPU::PTR)._type.read() != 0 }
}

/// Whether the processor notices at once if the stack of a task overflows. Otherwise, or if something
/// skips the area that the MPU protects, the next context switch does.
pub fn stacks_are_protected() -> bool {
    cfg!(all(mainline, armv8m)) || has_mpu() && STACK_GUARD != 0
}

/// Makes the FPU usable, no matter whether the ABI of the target involves it. Returns `false` if
/// the processor does not have one.
pub fn enable_fpu() -> bool {
    const MVFR0: *const u32 = 0xE000_EF40_u32 as _;
    const CPACR: *mut u32 = 0xE000_ED88_u32 as _;
    // SAFETY: the first register can always be read. The kernel supports use of the FPU.
    unsafe {
        // The kernel for Cortex-M23 also runs on a Cortex-M33, but not if that uses its FPU.
        if !cfg!(mainline) || MVFR0.read_volatile() == 0 {
            return false;
        }
        CPACR.write_volatile(CPACR.read_volatile() | 0xF << 20);
    }
    asm::dsb();
    asm::isb();
    true
}

/// Whether the program runs in the secure state of a chip with TrustZone.
pub fn is_secure() -> bool {
    #[cfg(armv8m)]
    {
        let attributes: u32;
        // SAFETY: only looks up the attributes of the address at which it is itself.
        unsafe { core::arch::asm!("mov {0}, pc", "tt {0}, {0}", out(reg) attributes) };
        attributes & 1 << 22 != 0
    }
    #[cfg(not(armv8m))]
    false
}

/// A sequence of pseudorandom numbers (xorshift).
pub struct Random(pub u32);

impl Random {
    /// Returns a number less than `limit`.
    pub fn below(&mut self, limit: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % limit
    }
}
