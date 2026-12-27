//! Ticks, delays, and conversion of times to ticks.

#[cfg(feature = "embedded-hal")]
pub use crate::delay::Delay;
use crate::{
    config::TICK_HZ,
    critical,
    error::{Error, Result},
    kernel,
    tcb::{State, Tcb},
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
    sleep(|| ticks)
}

/// Stops the calling task until the tick counter reaches `deadline`.
///
/// This is how to do something periodically. With [`delay`], the time that it takes would add to the
/// period every time.
///
/// ```no_run
/// use ucosiii::time::{delay_until, ms, now};
///
/// fn sample() -> ucosiii::Result<()> {
///     let mut next = now();
///     loop {
///         // read the sensor
///         next = next.wrapping_add(ms(10));
///         delay_until(next)?;
///     }
/// }
/// ```
///
/// If the deadline has passed, this returns immediately. So a task that was kept from running for a
/// while makes up for what it has missed. As the counter wraps around, a deadline that is more than
/// `Ticks::MAX / 2` ahead counts as one that has passed.
///
/// Other tasks can end this in the same ways as [`delay`].
#[doc(alias = "OS_OPT_TIME_PERIODIC")]
#[doc(alias = "OS_OPT_TIME_MATCH")]
pub fn delay_until(deadline: Ticks) -> Result<()> {
    sleep(|| {
        let left = deadline.wrapping_sub(now());
        if left <= Ticks::MAX / 2 { left } else { 0 }
    })
}

/// Stops the calling task for as many ticks as `left` returns. Time stands still from the moment
/// when that is called until the task sleeps.
#[inline]
fn sleep(left: impl FnOnce() -> Ticks) -> Result<()> {
    let sleeping = critical::with_mask(|cs, outer| match left() {
        0 => Ok(None),
        ticks => kernel::begin_wait(cs, outer, State::Sleeping, Some(ticks)).map(Some),
    })?;
    match sleeping.map_or(Ok(()), Tcb::outcome) {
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
/// Only for applications that start the kernel with `start_without_tick`. They must call this
/// `TICK_HZ` times per second from the interrupt handler of a timer.
#[doc(alias = "OSTimeTick")]
pub fn tick() {
    advance(1);
}

/// Advances the time by several ticks at once.
///
/// This lets the processor sleep for longer than a tick: as long as all tasks are waiting, nothing
/// has to happen before [`until_next_timeout`]. A task of the lowest priority, which only runs in
/// this case, can stop the periodic interrupt and make up for it afterwards:
///
/// ```no_run
/// use ucosiii::time;
///
/// # fn sleep_for(ticks: Option<time::Ticks>) -> time::Ticks { 0 }
/// fn save_power() -> ! {
///     loop {
///         // Interrupts end the sleep, but their handlers must not run before the time is right.
///         critical_section::with(|_| {
///             // Stops the timer that calls `time::tick`, sets another one, and waits for an
///             // interrupt. Returns how many ticks this has taken.
///             let ticks = sleep_for(time::until_next_timeout());
///             time::advance(ticks);
///         });
///     }
/// }
/// ```
#[doc(alias = "OSTimeDynTick")]
pub fn advance(ticks: Ticks) {
    if ticks == 0 {
        return;
    }
    // In case this is not an interrupt handler: do not let other tasks run halfway through.
    if crate::port::in_isr() {
        kernel::advance(ticks);
    } else {
        critical::with(|_| kernel::advance(ticks));
    }
}

/// Returns the number of ticks until the first delay or timeout ends, or `None` if there is none.
///
/// Timers count as well if a task is [running](crate::timer::run) them. Time slices do not, as these
/// are of no interest when all tasks are waiting.
pub fn until_next_timeout() -> Option<Ticks> {
    kernel::until_next_timeout()
}
