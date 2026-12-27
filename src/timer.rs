//! Software timers: functions that are called later, or periodically.
//!
//! A task of the application has to run the timers. Its priority and its stack have to suit the
//! functions that they call:
//!
//! ```no_run
//! use ucosiii::{sync::EventFlags, task::Task, time::ms, timer::{self, Timer}};
//!
//! static TIMER_TASK: Task<256> = Task::new();
//! static EVENTS: EventFlags = EventFlags::new(0);
//! static SAMPLE: Timer = Timer::new(|| EVENTS.set(1 << 0));
//! static GIVE_UP: Timer = Timer::new(|| EVENTS.set(1 << 1));
//!
//! TIMER_TASK.spawn("timers", 3, timer::run).unwrap();
//! SAMPLE.start_periodic(0, ms(10));
//! GIVE_UP.start_once(ms(500));
//! ```

use core::fmt;

use crate::{
    critical::{self, Cs, CsCell},
    error::{Error, Result},
    kernel,
    list::{Link, Linked, List},
    tcb::{Outcome, State, TaskRef, WaitQueue},
    time::Ticks,
};

/// Calls a function at a later time, once or periodically. See the [module](self).
///
/// Timers can be started and stopped by tasks, by interrupt handlers and by the functions that
/// they call. How long that takes depends on the number of running timers, as these are in a
/// sorted list.
pub struct Timer {
    link: Link<Timer>,
    /// When to call the function. Only meaningful while the timer is running.
    deadline: CsCell<Ticks>,
    /// Time between two calls, or 0 if there is only one.
    period: CsCell<Ticks>,
    callback: fn(),
}

struct ByDeadline;

impl Linked for ByDeadline {
    type Item = Timer;

    #[inline]
    fn link(timer: &Timer) -> &Link<Timer> {
        &timer.link
    }
}

/// Timers that are running, sorted by deadline.
static RUNNING: List<ByDeadline> = List::new();
/// The tasks that are waiting in [`run`], all of them for the next deadline.
static SERVICES: WaitQueue = WaitQueue::new();
/// Deadlines are compared relative to this, so that their order survives the tick counter wrapping
/// around. No running timer has an earlier one.
static BASE: CsCell<Ticks> = CsCell::new(0);

impl Timer {
    /// Creates a timer that calls `callback`. It does not do so until it is started.
    ///
    /// The functions of all timers are called one after the other by the task in [`run`], so none
    /// of them should take long. They can do everything that tasks can.
    #[doc(alias = "OSTmrCreate")]
    pub const fn new(callback: fn()) -> Self {
        Timer { link: Link::new(), deadline: CsCell::new(0), period: CsCell::new(0), callback }
    }

    /// Calls the function once, when the tick counter has advanced by `delay`.
    ///
    /// If the timer is running already, this starts it anew.
    #[doc(alias = "OSTmrStart")]
    pub fn start_once(&'static self, delay: Ticks) {
        self.start(delay, 0);
    }

    /// Calls the function when the tick counter has advanced by `delay`, and from then on every
    /// `period` ticks. A `period` of 0 is taken as 1.
    ///
    /// Calls that are late do not delay those that follow. If the task is kept from running for
    /// more than a period, it makes up for the calls that it has missed.
    ///
    /// If the timer is running already, this starts it anew.
    #[doc(alias = "OSTmrStart")]
    pub fn start_periodic(&'static self, delay: Ticks, period: Ticks) {
        self.start(delay, period.max(1));
    }

    fn start(&'static self, delay: Ticks, period: Ticks) {
        critical::with(|cs| {
            RUNNING.remove(cs, self);
            self.period.set(cs, period);
            let base = advance_base(cs);
            // Counts from now, even if the service is late.
            let late = kernel::now().wrapping_sub(base);
            self.schedule(cs, base, late.saturating_add(delay));
            update_services(cs);
        });
    }

    /// Stops the timer. Returns whether it was running.
    ///
    /// If this returns `true`, a timer that was started with [`start_once`](Self::start_once) will
    /// not call its function. A call that has begun already, or is just about to, is not affected.
    #[doc(alias = "OSTmrStop")]
    pub fn stop(&'static self) -> bool {
        critical::with(|cs| {
            let running = self.link.is_linked(cs);
            RUNNING.remove(cs, self);
            update_services(cs);
            running
        })
    }

    /// Returns the time until the next call, or `None` if the timer is not running.
    #[doc(alias = "OSTmrRemainGet")]
    pub fn remaining(&self) -> Option<Ticks> {
        critical::with(|cs| {
            if !self.link.is_linked(cs) {
                return None;
            }
            let base = advance_base(cs);
            let late = kernel::now().wrapping_sub(base);
            Some(self.deadline.get(cs).wrapping_sub(base).saturating_sub(late))
        })
    }

    /// Adds the timer to the running ones. The next call is due `offset` ticks after `base`, which
    /// must be the value of [`BASE`].
    fn schedule(&'static self, cs: Cs<'_>, base: Ticks, offset: Ticks) {
        self.deadline.set(cs, base.wrapping_add(offset));
        RUNNING.insert_sorted(cs, self, |other| offset < other.deadline.get(cs).wrapping_sub(base));
    }
}

impl fmt::Debug for Timer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Timer").field("remaining", &self.remaining()).finish_non_exhaustive()
    }
}

/// Moves [`BASE`] forward as far as possible, and returns it: to the present, or to the first
/// deadline if that has passed already. Then, a timer is due if its deadline is equal to it.
fn advance_base(cs: Cs<'_>) -> Ticks {
    let old = BASE.get(cs);
    let elapsed = kernel::now().wrapping_sub(old);
    let until_first = match RUNNING.front(cs) {
        Some(timer) => timer.deadline.get(cs).wrapping_sub(old),
        None => Ticks::MAX,
    };
    let new = old.wrapping_add(elapsed.min(until_first));
    BASE.set(cs, new);
    new
}

/// Makes the waiting services wake up in time for the first timer. The others will see for
/// themselves. Usually there is only one, but if there are more, each of them must be able to do
/// without the others, which may get suspended or deleted.
fn update_services(cs: Cs<'_>) {
    let base = advance_base(cs);
    let deadline = RUNNING.front(cs).map(|timer| timer.deadline.get(cs));
    if deadline == Some(base) {
        SERVICES.for_each(cs, |service| kernel::end_wait(cs, service, Outcome::Done));
        kernel::reschedule(cs);
    } else {
        SERVICES.for_each(cs, |service| kernel::change_timeout(cs, service, deadline));
    }
}

/// Runs the timers. To be called by a task that does nothing else.
///
/// One such task is enough. If there are several, a function that takes long only delays those
/// of other timers when all the tasks are busy.
///
/// This only returns if the calling task cannot wait, for example because it has locked the
/// scheduler, or if somebody [cancels](crate::task::TaskHandle::cancel_wait) that.
#[doc(alias = "OS_TmrTask")]
pub fn run() -> Result<()> {
    enum Next {
        Call(fn()),
        Wait(TaskRef),
    }

    loop {
        let next = critical::with_mask(|cs, outer| {
            let base = advance_base(cs);
            let first = RUNNING.front(cs);
            if let Some(timer) = first
                && timer.deadline.get(cs) == base
            {
                RUNNING.remove(cs, timer);
                let period = timer.period.get(cs);
                if period != 0 {
                    timer.schedule(cs, base, period);
                }
                // If there is another service, it takes over while this one is busy.
                update_services(cs);
                return Ok(Next::Call(timer.callback));
            }
            // Nothing is due, so `base` is the present.
            let timeout = first.map(|timer| timer.deadline.get(cs).wrapping_sub(base));
            kernel::begin_wait(cs, outer, State::Waiting(&SERVICES), timeout).map(Next::Wait)
        })?;
        match next {
            Next::Call(callback) => callback(),
            Next::Wait(task) => match task.outcome() {
                // It does not matter if a timer is due or was started; the next round will tell.
                Ok(()) | Err(Error::Timeout) => {}
                Err(error) => return Err(error),
            },
        }
    }
}

/// Panics unless the timers are sorted, and all waiting services will wake up for the first one.
#[cfg(not(target_os = "none"))]
pub(crate) fn audit(cs: Cs<'_>) {
    let mut last = 0;
    RUNNING.audit(cs, |timer| {
        let offset = timer.deadline.get(cs).wrapping_sub(BASE.get(cs));
        assert!(offset >= last, "timers are not sorted");
        last = offset;
    });
    let deadline = RUNNING.front(cs).map(|timer| timer.deadline.get(cs));
    SERVICES.audit(cs, |service| {
        let timeout = service.timed.is_linked(cs).then(|| service.deadline.get(cs));
        assert_eq!(timeout, deadline, "timer service will not wake up in time");
    });
}

/// Stops all timers.
#[cfg(not(target_os = "none"))]
pub(crate) fn reset(cs: Cs<'_>) {
    RUNNING.for_each(cs, |timer| RUNNING.remove(cs, timer));
}
