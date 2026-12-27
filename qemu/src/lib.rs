//! Support for programs that run in QEMU: interrupts, a clock, and how to report the result.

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

/// Interrupts of the emulated chips.
#[derive(Clone, Copy)]
pub enum Irq {
    /// Only occurs when triggered by software, like `B` and `C`.
    A,
    B,
    C,
    /// See [`timer`].
    Timer,
}

const IRQ_NUMBERS: [u16; 4] = [20, 21, 22, 8];

// SAFETY: these exist on all the machines.
unsafe impl InterruptNumber for Irq {
    fn number(self) -> u16 {
        IRQ_NUMBERS[self as usize]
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
    let Some(index) = IRQ_NUMBERS.iter().position(|&n| n as i16 == number) else {
        panic!("unexpected interrupt {number}");
    };
    critical_section::with(|cs| HANDLERS[index].borrow(cs).get())();
}

/// Timers of the MPS2 boards. They run at 25 MHz, like the processor, which means that they count
/// once every 40 instructions.
pub mod timer {
    use core::ptr;

    /// Registers of TIMER0, which raises interrupts, and TIMER1, which serves as a clock.
    const TIMERS: [*mut u32; 2] = [0x4000_0000 as _, 0x4000_1000 as _];
    const CONTROL: usize = 0;
    const VALUE: usize = 1;
    const RELOAD: usize = 2;
    const INTERRUPT_CLEAR: usize = 3;

    fn write(timer: usize, register: usize, value: u32) {
        // SAFETY: these registers exist, and none of them affects memory.
        unsafe { ptr::write_volatile(TIMERS[timer].add(register), value) }
    }

    /// Starts the clock.
    pub fn start() {
        write(1, RELOAD, u32::MAX);
        write(1, CONTROL, 1);
    }

    /// Returns the time since [`start`].
    pub fn now() -> u32 {
        // SAFETY: as above.
        !unsafe { ptr::read_volatile(TIMERS[1].add(VALUE)) }
    }

    /// Raises [`Irq::Timer`](super::Irq::Timer) after the given time. Its handler has to call
    /// this again.
    pub fn interrupt_after(time: u32) {
        write(0, INTERRUPT_CLEAR, 1);
        write(0, RELOAD, time);
        write(0, CONTROL, 1 | 1 << 3);
        cortex_m::asm::dsb();
    }
}

/// Whether the processor has an MPU. The script that runs QEMU can remove it.
pub fn has_mpu() -> bool {
    // SAFETY: the register always exists.
    unsafe { (*MPU::PTR)._type.read() != 0 }
}

/// Makes the FPU usable, no matter whether the ABI of the target involves it. Returns `false` if
/// the processor does not have one.
pub fn enable_fpu() -> bool {
    const MVFR0: *const u32 = 0xE000_EF40_u32 as _;
    const CPACR: *mut u32 = 0xE000_ED88_u32 as _;
    // SAFETY: the first register can always be read. The kernel supports use of the FPU.
    unsafe {
        if MVFR0.read_volatile() == 0 {
            return false;
        }
        CPACR.write_volatile(CPACR.read_volatile() | 0xF << 20);
    }
    asm::dsb();
    asm::isb();
    true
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
