//! The MPS2 boards: FPGAs with processors and peripherals by Arm.

use core::ptr;

/// Those with a Cortex-M33 have other addresses, interrupts and clocks. There, the address also
/// tells whether an access is secure.
const TRUSTZONE: bool = !cfg!(chip = "mps2");

pub const CORE_CLOCK_HZ: u32 = if TRUSTZONE { 20_000_000 } else { 25_000_000 };
pub const TIMER_CLOCK_HZ: u32 = CORE_CLOCK_HZ;

/// Three which only occur when triggered by software, and that of TIMER0.
pub const IRQ_NUMBERS: [u16; 4] = [20, 21, 22, if TRUSTZONE { 3 } else { 8 }];

const TIMERS: usize = if cfg!(chip = "mps2_secure") { 0x5000_0000 } else { 0x4000_0000 };
/// Raises interrupts.
const TIMER0: usize = TIMERS;
/// Serves as a clock.
const TIMER1: usize = TIMERS + 0x1000;

const CONTROL: usize = 0x0;
const VALUE: usize = 0x4;
const RELOAD: usize = 0x8;
const INTERRUPT_CLEAR: usize = 0xC;

fn write(address: usize, value: u32) {
    // SAFETY: these registers exist, and none of them affects memory.
    unsafe { ptr::with_exposed_provenance_mut::<u32>(address).write_volatile(value) }
}

pub fn start_clock() {
    write(TIMER1 + RELOAD, u32::MAX);
    write(TIMER1 + CONTROL, 1);
}

pub fn clock() -> u32 {
    // SAFETY: as above.
    !unsafe { ptr::with_exposed_provenance::<u32>(TIMER1 + VALUE).read_volatile() }
}

pub fn interrupt_after(time: u32) {
    write(TIMER0 + INTERRUPT_CLEAR, 1);
    write(TIMER0 + RELOAD, time);
    write(TIMER0 + CONTROL, 1 | 1 << 3);
}
