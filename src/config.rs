//! Build-time configuration.
//!
//! Each setting can be overridden with an environment variable at compile time, so that an
//! application does not have to fork the kernel to change one. Cargo can provide them:
//!
//! ```toml
//! # .cargo/config.toml of the application
//! [env]
//! UCOSIII_TICK_HZ = "100"
//! ```

use core::num::NonZeroU8;

/// Frequency of the system tick in Hz. `UCOSIII_TICK_HZ`, default 1000.
pub const TICK_HZ: u32 = setting(option_env!("UCOSIII_TICK_HZ"), 1000, 1, u32::MAX);

/// Number of task priorities, from 1 to 256. `UCOSIII_PRIORITY_LEVELS`, default 64.
pub const PRIORITY_LEVELS: usize =
    setting(option_env!("UCOSIII_PRIORITY_LEVELS"), 64, 1, 256) as usize;

/// How many ticks a task runs before a ready task of the same priority gets its turn; 0 turns
/// time slicing off. `UCOSIII_TIME_SLICE`, default 10.
///
/// This is the initial value for every task, see
/// [`TaskHandle::set_time_slice`](crate::task::TaskHandle::set_time_slice).
pub const TIME_SLICE: u16 =
    setting(option_env!("UCOSIII_TIME_SLICE"), 10, 0, u16::MAX as u32) as u16;

/// Lets urgent interrupts preempt the kernel itself. `UCOSIII_IRQ_CEILING`, default 0, meaning
/// `None`.
///
/// With `None`, critical sections of the kernel mask all interrupts. With a value, they only mask
/// interrupts whose NVIC priority register is numerically greater than or equal to it. The kernel
/// then delays more urgent ones by no more than three instructions, in the context switch. In
/// exchange, those must not make kernel calls; doing so panics.
///
/// The value is written to `BASEPRI`, so it has to be shifted into the priority bits which the
/// chip implements: on an STM32F4, `64` (0x40) exempts priorities 0 to 3. Starting the kernel
/// panics if other bits are set.
///
/// Do not set this for a Cortex-M7 of revision r0p1, for example an STM32F74x or STM32F75x. There,
/// raising `BASEPRI` takes effect too late (Arm erratum 837070).
pub const IRQ_CEILING: Option<NonZeroU8> =
    NonZeroU8::new(setting(option_env!("UCOSIII_IRQ_CEILING"), 0, 0, u8::MAX as u32) as u8);

/// Smallest stack, in 32-bit words, that [`Task`](crate::task::Task) accepts.
///
/// This only catches mistakes. A task that does nothing but wait uses about 30 words, plus another
/// 34 if it uses the FPU, but six times as much if the kernel is compiled without optimisation.
pub const MIN_STACK_WORDS: usize = 64;

/// Returns the number that `value` stands for, which must be at least `min` and at most `max`.
const fn setting(value: Option<&str>, default: u32, min: u32, max: u32) -> u32 {
    let Some(text) = value else { return default };
    match u32::from_str_radix(text, 10) {
        Ok(number) if min <= number && number <= max => number,
        _ => panic!("the setting is not a decimal number in the permitted range"),
    }
}

#[cfg(test)]
mod tests {
    use super::setting;

    #[test]
    fn settings_must_be_in_range() {
        assert_eq!(setting(None, 5, 1, 9), 5);
        assert_eq!(setting(Some("1"), 5, 1, 9), 1);
        assert_eq!(setting(Some("9"), 5, 1, 9), 9);
        for wrong in ["0", "10", "0x5", "-5", "", "9999999999"] {
            let result = std::panic::catch_unwind(|| setting(Some(wrong), 5, 1, 9));
            assert!(result.is_err(), "{wrong} was accepted");
        }
    }
}
