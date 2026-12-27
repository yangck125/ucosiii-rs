//! What the examples have in common: logging over RTT, the interrupt vectors of the chip, and the
//! clock of the board.

#![no_std]

use defmt_rtt as _;
use panic_probe as _;
use stm32_metapac as _;

/// The STM32F401 runs from its 16 MHz internal oscillator after a reset.
pub const CORE_CLOCK_HZ: u32 = 16_000_000;

defmt::timestamp!("{=u32:ms}", ucosiii::time::now());
