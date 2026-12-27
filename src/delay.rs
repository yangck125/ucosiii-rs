//! Delays for drivers that are based on `embedded-hal`.

use embedded_hal::delay::DelayNs;

use crate::{
    config::TICK_HZ,
    error::Error,
    port,
    task::current,
    time::{Ticks, delay, now},
};

/// The delays that drivers based on [`embedded_hal`] ask for.
///
/// Other tasks can run in the meantime, unless the delay is shorter than a tick. Then the processor
/// stays busy, so that it does not take much longer than required:
///
/// ```no_run
/// use embedded_hal::delay::DelayNs;
/// use ucosiii::time::Delay;
///
/// fn reset_display(delay: &mut impl DelayNs) {
///     // set the pin
///     delay.delay_us(10);
///     // clear it again
///     delay.delay_ms(120);
/// }
///
/// reset_display(&mut Delay);
/// ```
///
/// As drivers rely on a delay being long enough, nothing can cut it short. If somebody
/// [cancels](crate::task::TaskHandle::cancel_wait) it, that affects the next call instead.
///
/// Where it is not possible to wait, for example in interrupt handlers, all delays keep the processor
/// busy. This takes the clock that `ucosiii::start` sets up, so before that, and if the kernel is started
/// with `start_without_tick`, it panics.
#[derive(Debug, Clone, Copy, Default)]
pub struct Delay;

impl DelayNs for Delay {
    fn delay_ns(&mut self, ns: u32) {
        wait(ns, 1_000_000_000);
    }

    fn delay_us(&mut self, us: u32) {
        wait(us, 1_000_000);
    }

    fn delay_ms(&mut self, ms: u32) {
        wait(ms, 1000);
    }
}

/// Waits for at least `count` units of time, of which there are `per_second`.
fn wait(count: u32, per_second: u32) {
    let scaled = u64::from(count) * u64::from(TICK_HZ);
    let less_than_a_tick = scaled < per_second.into();
    if count == 0 || less_than_a_tick && port::busy_wait(count, per_second) {
        return;
    }
    // One more, as the first of them may be just about to happen.
    let mut ticks = scaled.div_ceil(per_second.into()) + 1;
    let mut cancelled = false;
    while ticks > 0 {
        let start = now();
        match delay(Ticks::try_from(ticks).unwrap_or(Ticks::MAX)) {
            Ok(()) => {}
            Err(Error::Cancelled) => cancelled = true,
            Err(error) => {
                assert!(port::busy_wait(count, per_second), "no delay possible: {error}");
                return;
            }
        }
        ticks = ticks.saturating_sub(now().wrapping_sub(start).into());
    }
    if cancelled && let Some(task) = current() {
        let _ = task.cancel_wait();
    }
}
