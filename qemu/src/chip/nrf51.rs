//! The nRF51822 on the BBC micro:bit. A real one has no SysTick, but the one in QEMU does.

use core::ptr;

pub const CORE_CLOCK_HZ: u32 = 16_000_000;
pub const TIMER_CLOCK_HZ: u32 = 16_000_000;

/// Three which only occur when triggered by software, and that of TIMER0.
pub const IRQ_NUMBERS: [u16; 4] = [20, 21, 22, 8];

const TIMER0: usize = 0x4000_8000;
const START: usize = TIMER0;
const CAPTURE: usize = TIMER0 + 0x40;
const COMPARE_EVENT: usize = TIMER0 + 0x140;
const INTERRUPT_ENABLE: usize = TIMER0 + 0x304;
const BIT_MODE: usize = TIMER0 + 0x508;
const PRESCALER: usize = TIMER0 + 0x510;
const COMPARE: usize = TIMER0 + 0x540;

fn write(address: usize, value: u32) {
    // SAFETY: these registers exist, and none of them affects memory.
    unsafe { ptr::with_exposed_provenance_mut::<u32>(address).write_volatile(value) }
}

/// Copies the counter to one of the compare registers and returns it.
fn capture(index: usize) -> u32 {
    write(CAPTURE + 4 * index, 1);
    // SAFETY: as above.
    unsafe { ptr::with_exposed_provenance::<u32>(COMPARE + 4 * index).read_volatile() }
}

pub fn start_clock() {
    write(BIT_MODE, 3); // 32 bits
    write(PRESCALER, 0);
    write(START, 1);
}

pub fn clock() -> u32 {
    capture(1)
}

pub fn interrupt_after(time: u32) {
    write(COMPARE, capture(2).wrapping_add(time));
    // Not before that, as QEMU raises the event again while the counter still has the previous value.
    write(COMPARE_EVENT, 0);
    write(INTERRUPT_ENABLE, 1 << 16);
}
