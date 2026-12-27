use core::fmt;

use crate::{
    critical::{self, Cs, CsCell},
    error::Result,
    kernel,
    tcb::Outcome,
    time::Ticks,
    waiters::Waiters,
};

/// A group of 32 flags, each of which stands for an event or a condition.
///
/// Tasks can wait for several flags at once, and several tasks can wait for the same flag.
///
/// ```no_run
/// use ucosiii::sync::{EventFlags, Until};
///
/// static EVENTS: EventFlags = EventFlags::new(0);
/// const RECEIVED: u32 = 1 << 0;
/// const FAILED: u32 = 1 << 1;
///
/// fn on_interrupt() {
///     EVENTS.set(RECEIVED);
/// }
///
/// fn receiver() -> ucosiii::Result<()> {
///     loop {
///         let events = EVENTS.wait(Until::any(RECEIVED | FAILED).consume())?;
///         if events & FAILED != 0 {
///             // handle the error
///         }
///     }
/// }
/// ```
pub struct EventFlags {
    waiters: Waiters<Request>,
    flags: CsCell<u32>,
}

/// What a task waits for, and what it gets.
struct Request {
    until: Until,
    /// The flags that have ended the wait.
    met_by: CsCell<u32>,
}

/// The state of an [`EventFlags`] that a task waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Until {
    mask: u32,
    /// All ones if the flags have to be clear, or 0 if they have to be set.
    inverted: u32,
    all: bool,
    consume: bool,
}

impl Until {
    /// At least one of the flags in `mask` is set.
    #[doc(alias = "OS_OPT_PEND_FLAG_SET_ANY")]
    pub const fn any(mask: u32) -> Self {
        Until { mask, inverted: 0, all: false, consume: false }
    }

    /// All flags in `mask` are set.
    #[doc(alias = "OS_OPT_PEND_FLAG_SET_ALL")]
    pub const fn all(mask: u32) -> Self {
        Until { mask, inverted: 0, all: true, consume: false }
    }

    /// At least one of the flags in `mask` is clear.
    #[doc(alias = "OS_OPT_PEND_FLAG_CLR_ANY")]
    pub const fn any_clear(mask: u32) -> Self {
        Until { mask, inverted: u32::MAX, all: false, consume: false }
    }

    /// All flags in `mask` are clear.
    #[doc(alias = "OS_OPT_PEND_FLAG_CLR_ALL")]
    pub const fn all_clear(mask: u32) -> Self {
        Until { mask, inverted: u32::MAX, all: true, consume: false }
    }

    /// Also toggles the flags which end the wait, so that it takes another event to end the next
    /// one: those that were set get cleared, and vice versa.
    ///
    /// If several tasks are waiting for the same event, it still reaches all of them.
    #[doc(alias = "OS_OPT_PEND_FLAG_CONSUME")]
    pub const fn consume(self) -> Self {
        Until { consume: true, ..self }
    }

    /// Returns those of the `flags` that meet the condition, or `None` if it is not met.
    #[inline]
    fn met_by(self, flags: u32) -> Option<u32> {
        let matching = (flags ^ self.inverted) & self.mask;
        let met = if self.all { matching == self.mask } else { matching != 0 };
        met.then_some(matching)
    }
}

impl EventFlags {
    /// Creates a group of flags with the given initial state.
    #[doc(alias = "OSFlagCreate")]
    pub const fn new(flags: u32) -> Self {
        EventFlags { waiters: Waiters::new(), flags: CsCell::new(flags) }
    }

    /// Returns the current state of all flags.
    pub fn get(&self) -> u32 {
        critical::with(|cs| self.flags.get(cs))
    }

    /// Sets the flags in `mask`, and wakes all tasks that have been waiting for this.
    #[doc(alias = "OSFlagPost")]
    pub fn set(&self, mask: u32) {
        critical::with(|cs| self.update(cs, self.flags.get(cs) | mask));
    }

    /// Clears the flags in `mask`, and wakes all tasks that have been waiting for this.
    #[doc(alias = "OSFlagPost")]
    pub fn clear(&self, mask: u32) {
        critical::with(|cs| self.update(cs, self.flags.get(cs) & !mask));
    }

    /// Changes the state to `flags`, and wakes all tasks whose conditions this meets.
    fn update(&self, cs: Cs<'_>, mut flags: u32) {
        let mut woken = false;
        loop {
            let mut consumed = 0;
            self.waiters.for_each(cs, |task, request| {
                let Some(met_by) = request.until.met_by(flags) else { return };
                if request.until.consume {
                    consumed |= met_by;
                }
                request.met_by.set(cs, met_by);
                kernel::end_wait(cs, task, Outcome::Done);
                woken = true;
            });
            // This may be what another task is waiting for. The loop ends because it takes a task
            // out of the queue every time.
            flags ^= consumed;
            if consumed == 0 {
                break;
            }
        }
        self.flags.set(cs, flags);
        if woken {
            kernel::reschedule(cs);
        }
    }

    /// Waits until the flags are in the given state, and returns those which meet the condition.
    #[doc(alias = "OSFlagPend")]
    pub fn wait(&'static self, until: Until) -> Result<u32> {
        self.wait_for(until, None)
    }

    /// Like [`wait`](Self::wait), but waits for at most `ticks`. With 0, this is
    /// [`try_wait`](Self::try_wait).
    pub fn wait_timeout(&'static self, until: Until, ticks: Ticks) -> Result<u32> {
        self.wait_for(until, Some(ticks))
    }

    /// Like [`wait`](Self::wait), but returns [`Error::WouldBlock`](crate::Error::WouldBlock) if
    /// the flags are not in the given state already.
    pub fn try_wait(&'static self, until: Until) -> Result<u32> {
        self.wait_for(until, Some(0))
    }

    fn wait_for(&'static self, until: Until, timeout: Option<Ticks>) -> Result<u32> {
        let request = Request { until, met_by: CsCell::new(0) };
        self.waiters.wait(&request, timeout, |cs| {
            let flags = self.flags.get(cs);
            let Some(met_by) = until.met_by(flags) else { return Ok(false) };
            request.met_by.set(cs, met_by);
            if until.consume {
                self.update(cs, flags ^ met_by);
            }
            Ok(true)
        })?;
        Ok(request.met_by.into_inner())
    }
}

impl fmt::Debug for EventFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let flags = self.get();
        f.debug_struct("EventFlags")
            .field("flags", &format_args!("{flags:#b}"))
            .finish_non_exhaustive()
    }
}
