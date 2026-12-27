//! Ticks, delays, and conversion of times to ticks.

use crate::{
    config::TICK_HZ,
    critical,
    error::{Error, Result},
    kernel,
    tcb::State,
};

/// A time span in system ticks, or a point in time. The latter wraps around, so compare two of
/// them with [`wrapping_sub`](u32::wrapping_sub).
pub type Ticks = u32;

/// Returns the number of ticks since the kernel was started.
#[doc(alias = "OSTimeGet")]
#[inline]
pub fn now() -> Ticks {
    kernel::now()
}

/// Stops the calling task until the tick counter has advanced by `ticks`.
///
/// The first of these ticks may be just about to happen, so the delay can be shorter than `ticks`
/// periods by up to one period. A delay of 0 returns immediately.
///
/// Another task can cut the delay short with
/// [`TaskHandle::cancel_delay`](crate::task::TaskHandle::cancel_delay), or make it fail with
/// [`TaskHandle::cancel_wait`](crate::task::TaskHandle::cancel_wait).
#[doc(alias = "OSTimeDly")]
#[doc(alias = "OSTimeDlyHMSM")]
pub fn delay(ticks: Ticks) -> Result<()> {
    if ticks == 0 {
        return Ok(());
    }
    match kernel::wait(State::Sleeping, Some(ticks), |_| Ok(false)) {
        Err(Error::Timeout) => Ok(()),
        result => result,
    }
}

/// Converts milliseconds to ticks. Rounds up and saturates.
pub const fn ms(milliseconds: u32) -> Ticks {
    hmsm(0, 0, 0, milliseconds)
}

/// Converts seconds to ticks. Saturates.
pub const fn secs(seconds: u32) -> Ticks {
    hmsm(0, 0, seconds, 0)
}

/// Converts hours, minutes, seconds and milliseconds to ticks. Rounds up and saturates.
pub const fn hmsm(hours: u32, minutes: u32, seconds: u32, milliseconds: u32) -> Ticks {
    let seconds = hours as u64 * 3600 + minutes as u64 * 60 + seconds as u64;
    let ticks = seconds
        .saturating_mul(TICK_HZ as u64)
        .saturating_add((milliseconds as u64 * TICK_HZ as u64).div_ceil(1000));
    if ticks > Ticks::MAX as u64 { Ticks::MAX } else { ticks as Ticks }
}

/// Advances the time by one tick.
///
/// Only for applications that do not use the `systick` feature. They must call this `TICK_HZ`
/// times per second from the interrupt handler of a timer.
#[doc(alias = "OSTimeTick")]
pub fn tick() {
    // In case this is not an interrupt handler: do not let other tasks run halfway through.
    if crate::port::in_isr() { kernel::tick() } else { critical::with(|_| kernel::tick()) }
}
