//! The scheduler: which task runs, and every change of task state.
//!
//! These hold whenever the kernel lock is free; [`audit`] checks them in the host tests:
//!
//! 1. A task is in the ready queue, under its effective priority, iff it is ready and not
//!    suspended.
//! 2. A task is in the wait queue that its state names, and in no other. Wait queues are sorted
//!    by effective priority.
//! 3. The timeout queue holds the sleeping tasks and those waiting with a timeout, sorted by
//!    deadline.
//! 4. The effective priority of a task is the most urgent among its base priority and the
//!    effective priorities of the tasks waiting for mutexes it owns.
//! 5. `SWITCH.next` is the most urgent ready task, or idle if there is none. While the scheduler
//!    is locked it is the current task. Only [`advance`] lets this lag behind until it has dealt
//!    with all timeouts, which goes unnoticed because no task can run before it returns.

use core::{
    ptr,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

use crate::{
    config::TIME_SLICE,
    critical::{self, Cs, CsCell},
    error::{Error, Result},
    list::List,
    port::{self, Mask},
    ready::ReadyQueue,
    sync::RawMutex,
    tcb::{Outcome, State, TaskRef, Tcb, Timed, WaitQueue, Wake},
    time::Ticks,
};

/// The interface to the context switch, which copies `next` to `current`.
#[repr(C)]
pub(crate) struct Switch {
    /// The running task, or the interrupted one if this is an interrupt handler.
    pub current: CsCell<TaskRef>,
    /// The task that should be running.
    pub next: CsCell<TaskRef>,
    /// Scheduler lock depth. Starts at 1, so that nothing is scheduled before [`start`].
    locks: CsCell<u8>,
}

pub(crate) static SWITCH: Switch =
    Switch { current: CsCell::new(&IDLE), next: CsCell::new(&IDLE), locks: CsCell::new(1) };

/// Runs when nothing is ready, and is therefore never queued anywhere. The context that starts
/// the kernel turns into the idle task, which is why this is the initial `current`.
pub(crate) static IDLE: Tcb = Tcb::new();

static READY: ReadyQueue = ReadyQueue::new();
static TIMEOUTS: List<Timed> = List::new();

/// The current tick.
static NOW: AtomicU32 = AtomicU32::new(0);
/// All timeouts up to this tick have expired. Lags behind `NOW` only within `advance`.
static EXPIRED: CsCell<Ticks> = CsCell::new(0);

/// Begins scheduling. The caller becomes the idle task.
pub(crate) fn start(cs: Cs<'_>) {
    SWITCH.locks.set(cs, 0);
    reschedule(cs);
}

#[inline]
pub(crate) fn current(cs: Cs<'_>) -> TaskRef {
    SWITCH.current.get(cs)
}

#[inline]
pub(crate) fn now() -> Ticks {
    NOW.load(Relaxed)
}

/// Determines who should run now and requests a context switch if it is not the current task.
/// Must follow every change to the ready queue before the kernel lock is released.
pub(crate) fn reschedule(cs: Cs<'_>) {
    if SWITCH.locks.get(cs) != 0 {
        return;
    }
    let next = READY.front(cs).unwrap_or(&IDLE);
    SWITCH.next.set(cs, next);
    if !ptr::eq(next, SWITCH.current.get(cs)) {
        port::pend_switch();
    }
}

// ---- State changes ----

/// Moves `task` from one state to another, and with it from the queues of the old state to those
/// of the new one. Nothing else changes what a task is doing.
///
/// Each caller knows at least one of the states, which leaves little of this after inlining.
#[inline(always)]
fn transition(cs: Cs<'_>, task: TaskRef, from: State, to: State) {
    match from {
        State::Vacant | State::Dormant => {}
        State::Ready => {
            if task.suspended.get(cs) == 0 {
                READY.remove(cs, task);
            }
        }
        State::Sleeping | State::WaitingForSignal | State::WaitingForWaker => {
            TIMEOUTS.remove(cs, task);
        }
        State::WaitingForMutex(RawMutex { waiters, .. }) | State::Waiting(waiters) => {
            waiters.remove(cs, task);
            TIMEOUTS.remove(cs, task);
        }
    }
    task.state.set(cs, to);
    match to {
        State::Ready => {
            if task.suspended.get(cs) == 0 {
                make_runnable(cs, task);
            }
        }
        State::WaitingForMutex(RawMutex { waiters, .. }) | State::Waiting(waiters) => {
            enqueue_waiter(cs, waiters, task);
        }
        _ => {}
    }
    // The owner of a mutex inherits from its waiters, one of which has just left or joined.
    if let State::WaitingForMutex(mutex) = from {
        update_owner(cs, mutex);
    }
    if let State::WaitingForMutex(mutex) = to {
        update_owner(cs, mutex);
    }
}

#[inline]
fn update_owner(cs: Cs<'_>, mutex: &RawMutex) {
    if let Some(owner) = mutex.owner.get(cs) {
        update_priority(cs, owner);
    }
}

fn make_runnable(cs: Cs<'_>, task: TaskRef) {
    task.slice_left.set(cs, task.time_slice.get(cs));
    READY.push_back(cs, task);
}

fn enqueue_waiter(cs: Cs<'_>, waiters: &WaitQueue, task: TaskRef) {
    let priority = task.priority.get(cs);
    waiters.insert_sorted(cs, task, |other| priority < other.priority.get(cs));
}

/// Recomputes the effective priority of `task`. If it changed and the task is itself waiting for
/// a mutex, continues with the owner of that one, and so on.
pub(crate) fn update_priority(cs: Cs<'_>, task: TaskRef) {
    let mut task = task;
    loop {
        let old = task.priority.get(cs);
        let new = task.effective_priority(cs);
        // Also what ends the loop if tasks are deadlocked in a cycle.
        if new == old {
            return;
        }
        if task.is_runnable(cs) {
            READY.remove(cs, task);
            task.priority.set(cs, new);
            // A task that returns to its own priority resumes where it was preempted: first.
            if new < old {
                READY.push_back(cs, task)
            } else {
                READY.push_front(cs, task)
            }
            return;
        }
        let state = task.state.get(cs);
        let Some(waiters) = state.wait_queue() else { return task.priority.set(cs, new) };
        waiters.remove(cs, task);
        task.priority.set(cs, new);
        enqueue_waiter(cs, waiters, task);

        let State::WaitingForMutex(mutex) = state else { return };
        let Some(owner) = mutex.owner.get(cs) else { return };
        task = owner;
    }
}

// ---- Waiting ----

/// Runs `attempt`. If that reports `false`, puts the calling task into `state` until it gets
/// woken with [`end_wait`]; if `timeout` expires, that happens by itself. A timeout of `None`
/// means to wait forever, and 0 not at all.
#[inline]
pub(crate) fn wait(
    state: State,
    timeout: Option<Ticks>,
    attempt: impl FnOnce(Cs<'_>) -> Result<bool>,
) -> Result<()> {
    let waiting = critical::with_mask(|cs, outer| {
        if attempt(cs)? { Ok(None) } else { begin_wait(cs, outer, state, timeout).map(Some) }
    })?;
    waiting.map_or(Ok(()), Tcb::outcome)
}

/// Puts the calling task into `state`, provided that it can wait here. As soon as the critical
/// section ends, it has to call [`Tcb::outcome`], which is where it stops.
#[inline(never)]
pub(crate) fn begin_wait(
    cs: Cs<'_>,
    outer: Mask,
    state: State,
    timeout: Option<Ticks>,
) -> Result<TaskRef> {
    if timeout == Some(0) {
        return Err(Error::WouldBlock);
    }
    let task = caller_may_wait(cs, outer)?;
    if task.cancelled.replace(cs, false) {
        return Err(Error::Cancelled);
    }
    task.set_outcome(Outcome::Pending);
    transition(cs, task, State::Ready, state);
    if let Some(ticks) = timeout {
        add_timeout(cs, task, now().wrapping_add(ticks));
    }
    reschedule(cs);
    Ok(task)
}

fn add_timeout(cs: Cs<'_>, task: TaskRef, deadline: Ticks) {
    task.deadline.set(cs, deadline);
    // Relative to `base`, so that the order survives the tick counter wrapping around.
    let base = EXPIRED.get(cs);
    TIMEOUTS.insert_sorted(cs, task, |other| {
        deadline.wrapping_sub(base) < other.deadline.get(cs).wrapping_sub(base)
    });
}

/// Changes when the wait that `task` is in times out; `None` means never.
pub(crate) fn change_timeout(cs: Cs<'_>, task: TaskRef, deadline: Option<Ticks>) {
    let current = task.timed.is_linked(cs).then(|| task.deadline.get(cs));
    if deadline != current {
        TIMEOUTS.remove(cs, task);
        if let Some(deadline) = deadline {
            add_timeout(cs, task, deadline);
        }
    }
}

/// Returns the calling task, provided that it can give up the CPU here.
fn caller_may_wait(cs: Cs<'_>, outer: Mask) -> Result<TaskRef> {
    let task = current(cs);
    if port::in_isr() {
        Err(Error::InIsr)
    } else if ptr::eq(task, &IDLE) {
        Err(Error::NotStarted)
    } else if SWITCH.locks.get(cs) != 0 {
        Err(Error::SchedulerLocked)
    } else if outer.is_masked() {
        Err(Error::InCriticalSection)
    } else {
        Ok(task)
    }
}

/// Ends the wait of `task` and tells it how. The caller must [`reschedule`].
pub(crate) fn end_wait(cs: Cs<'_>, task: TaskRef, outcome: Outcome) {
    task.set_outcome(outcome);
    transition(cs, task, task.state.get(cs), State::Ready);
}

/// Cuts the delay of `task` short.
pub(crate) fn cancel_delay(task: TaskRef) -> Result<()> {
    critical::with(|cs| {
        let State::Sleeping = task.state.get(cs) else { return Err(Error::NotDelayed) };
        end_wait(cs, task, Outcome::Done);
        reschedule(cs);
        Ok(())
    })
}

/// Makes the wait of `task` fail, or the next one if it is not waiting at the moment.
pub(crate) fn cancel_wait(task: TaskRef) -> Result<()> {
    critical::with(|cs| {
        check_active(cs, task)?;
        if let State::Ready = task.state.get(cs) {
            task.cancelled.set(cs, true);
        } else {
            end_wait(cs, task, Outcome::Cancelled);
            reschedule(cs);
        }
        Ok(())
    })
}

// ---- What only concerns a single task ----

/// Ends the wait of `task` for a signal, or lets its next one succeed.
pub(crate) fn signal(task: TaskRef) -> Result<()> {
    critical::with(|cs| {
        check_active(cs, task)?;
        if let State::WaitingForSignal = task.state.get(cs) {
            end_wait(cs, task, Outcome::Done);
            reschedule(cs);
        } else {
            let signals = task.signals.get(cs).checked_add(1).ok_or(Error::Overflow)?;
            task.signals.set(cs, signals);
        }
        Ok(())
    })
}

pub(crate) fn wait_signal(timeout: Option<Ticks>) -> Result<()> {
    wait(State::WaitingForSignal, timeout, |cs| {
        // These would be the signals of the task that was interrupted.
        if port::in_isr() {
            return Err(Error::InIsr);
        }
        let task = current(cs);
        let signals = task.signals.get(cs);
        if signals > 0 {
            task.signals.set(cs, signals - 1);
        }
        Ok(signals > 0)
    })
}

/// Tells `task` that the future it is running can make progress.
pub(crate) fn wake(task: TaskRef) {
    critical::with(|cs| {
        if let State::WaitingForWaker = task.state.get(cs) {
            end_wait(cs, task, Outcome::Done);
            reschedule(cs);
        } else if let Wake::No = task.wake.get(cs) {
            task.wake.set(cs, Wake::Yes);
        }
    });
}

/// Waits for a [`wake`], unless there has been one since the last call.
pub(crate) fn wait_for_waker(timeout: Option<Ticks>) -> Result<()> {
    wait(State::WaitingForWaker, timeout, |cs| {
        Ok(matches!(current(cs).wake.replace(cs, Wake::No), Wake::Yes))
    })
}

// ---- Time ----

/// Advances time by `ticks`. No task must be able to run before this returns.
pub(crate) fn advance(ticks: Ticks) {
    let mut elapsed = ticks;
    // One timeout per critical section keeps the time with interrupts masked short.
    while critical::with(|cs| expire_timeout(cs, core::mem::take(&mut elapsed))) {}
}

/// Advances time by `elapsed` ticks and ends one wait whose timeout has expired. If there was none,
/// does the rest of the work and returns `false`.
fn expire_timeout(cs: Cs<'_>, elapsed: Ticks) -> bool {
    let now = now().wrapping_add(elapsed);
    NOW.store(now, Relaxed);

    let base = EXPIRED.get(cs);
    if let Some(task) = TIMEOUTS.front(cs)
        && task.deadline.get(cs).wrapping_sub(base) <= now.wrapping_sub(base)
    {
        end_wait(cs, task, Outcome::TimedOut);
        return true;
    }

    EXPIRED.set(cs, now);
    charge_time_slice(cs);
    reschedule(cs);
    false
}

/// Returns the time until the first timeout expires.
pub(crate) fn until_next_timeout() -> Option<Ticks> {
    critical::with(|cs| {
        let base = EXPIRED.get(cs);
        let first = TIMEOUTS.front(cs)?.deadline.get(cs).wrapping_sub(base);
        Some(first.saturating_sub(now().wrapping_sub(base)))
    })
}

/// Charges the running task for one tick. When its time slice is used up, the next task of the
/// same priority gets its turn, or if the scheduler is locked, as soon as it no longer is.
fn charge_time_slice(cs: Cs<'_>) {
    let task = current(cs);
    // If a switch is pending, the turn of this task is over already. It may not even be ready.
    if !ptr::eq(task, SWITCH.next.get(cs)) {
        return;
    }
    match task.slice_left.get(cs) {
        0 => {}
        1 => end_turn(cs, task),
        left => task.slice_left.set(cs, left - 1),
    }
}

/// Moves `task` behind the others of its priority. Its next turn will be a full time slice.
fn end_turn(cs: Cs<'_>, task: TaskRef) {
    task.slice_left.set(cs, task.time_slice.get(cs));
    READY.rotate(cs, task);
}

pub(crate) fn set_time_slice(task: TaskRef, ticks: u16) {
    critical::with(|cs| {
        task.time_slice.set(cs, ticks);
        task.slice_left.set(cs, ticks);
    });
}

/// Lets the other ready tasks of the caller's priority run first.
pub(crate) fn yield_now() -> Result<()> {
    critical::with_mask(|cs, outer| -> Result<()> {
        end_turn(cs, caller_may_wait(cs, outer)?);
        reschedule(cs);
        Ok(())
    })?;
    port::barrier();
    Ok(())
}

// ---- Task control ----

/// Occupies the storage of `task`, so that only the caller can prepare and [`activate`] it.
pub(crate) fn reserve(task: TaskRef) -> Result<()> {
    critical::with(|cs| {
        let State::Vacant = task.state.get(cs) else { return Err(Error::InUse) };
        task.state.set(cs, State::Dormant);
        Ok(())
    })
}

/// Makes a task whose stack is prepared ready for the first time.
pub(crate) fn activate(cs: Cs<'_>, task: TaskRef, name: &'static str, priority: u8) {
    task.name.set(cs, Some(name));
    task.base_priority.set(cs, priority);
    task.priority.set(cs, priority);
    task.time_slice.set(cs, TIME_SLICE);
    task.signals.set(cs, 0);
    task.cancelled.set(cs, false);
    task.wake.set(cs, Wake::Irrelevant);
    transition(cs, task, State::Dormant, State::Ready);
    reschedule(cs);
}

/// Returns the previous base priority. The caller must make sure that the new one is valid.
pub(crate) fn set_priority(task: TaskRef, priority: u8) -> Result<u8> {
    critical::with(|cs| {
        check_active(cs, task)?;
        let previous = task.base_priority.replace(cs, priority);
        update_priority(cs, task);
        reschedule(cs);
        Ok(previous)
    })
}

pub(crate) fn suspend(task: TaskRef) -> Result<()> {
    critical::with_mask(|cs, outer| -> Result<()> {
        check_active(cs, task)?;
        if ptr::eq(task, current(cs)) && !port::in_isr() {
            caller_may_wait(cs, outer)?;
        }
        let depth = task.suspended.get(cs).checked_add(1).ok_or(Error::Overflow)?;
        if task.is_runnable(cs) {
            READY.remove(cs, task);
        }
        task.suspended.set(cs, depth);
        reschedule(cs);
        Ok(())
    })?;
    // If the caller suspended itself, it stops here.
    port::barrier();
    Ok(())
}

pub(crate) fn resume(task: TaskRef) -> Result<()> {
    critical::with(|cs| {
        check_active(cs, task)?;
        let depth = task.suspended.get(cs).checked_sub(1).ok_or(Error::NotSuspended)?;
        task.suspended.set(cs, depth);
        if task.is_runnable(cs) {
            make_runnable(cs, task);
            reschedule(cs);
        }
        Ok(())
    })
}

/// Stops `task` for good. Its storage stays in use, because the values on its stack are never
/// dropped and may still be referred to.
pub(crate) fn delete(task: TaskRef) -> Result<()> {
    critical::with_mask(|cs, outer| {
        if port::in_isr() {
            return Err(Error::InIsr);
        }
        check_active(cs, task)?;
        // The data behind the mutex may be half updated, so nobody else must get to see it.
        if task.owned.get(cs).is_some() {
            return Err(Error::OwnsMutex);
        }
        if ptr::eq(task, current(cs)) {
            caller_may_wait(cs, outer)?;
        }
        retire(cs, task, State::Dormant);
        Ok(())
    })?;
    // If the caller deleted itself, it stops here.
    port::barrier();
    Ok(())
}

/// Ends the calling task, whose stack no longer holds any values.
pub(crate) fn exit() -> ! {
    critical::with(|cs| {
        let task = current(cs);
        // A scheduler lock leaked by the task must not outlive it.
        SWITCH.locks.set(cs, 0);
        // A leaked mutex guard keeps its mutex locked, and the owner must remain identifiable.
        let leaked = task.owned.get(cs).is_some();
        retire(cs, task, if leaked { State::Dormant } else { State::Vacant });
    });
    loop {
        port::barrier();
    }
}

fn retire(cs: Cs<'_>, task: TaskRef, to: State) {
    transition(cs, task, task.state.get(cs), to);
    task.suspended.set(cs, 0);
    reschedule(cs);
}

fn check_active(cs: Cs<'_>, task: TaskRef) -> Result<()> {
    if task.state.get(cs).is_active() { Ok(()) } else { Err(Error::NotActive) }
}

// ---- Scheduler lock ----

pub(crate) fn lock() -> Result<()> {
    critical::with(|cs| {
        if port::in_isr() {
            return Err(Error::InIsr);
        }
        let depth = SWITCH.locks.get(cs).checked_add(1).ok_or(Error::Overflow)?;
        SWITCH.locks.set(cs, depth);
        // A switch may have been requested just now without having happened yet. This turns it
        // into a switch to the current task; `unlock` decides anew.
        SWITCH.next.set(cs, current(cs));
        Ok(())
    })
}

pub(crate) fn unlock() {
    critical::with(|cs| {
        SWITCH.locks.set(cs, SWITCH.locks.get(cs).saturating_sub(1));
        reschedule(cs);
    });
}

// ---- Host tests ----

/// Panics unless the invariants listed at the top hold for `tasks`.
#[cfg(not(target_os = "none"))]
pub(crate) fn audit(cs: Cs<'_>, tasks: &[TaskRef]) {
    use std::vec::Vec;

    let contains = |list: &[TaskRef], task: TaskRef| list.iter().any(|t| ptr::eq(*t, task));

    let mut ready = Vec::new();
    READY.audit(cs, |task, priority| {
        assert_eq!(usize::from(task.priority.get(cs)), priority, "queued under wrong priority");
        assert!(task.is_runnable(cs), "task in ready queue is not runnable");
        ready.push(task);
    });

    let mut timeouts = Vec::new();
    let mut last = 0;
    TIMEOUTS.audit(cs, |task| {
        let remaining = task.deadline.get(cs).wrapping_sub(now());
        assert!(remaining >= last, "timeout queue is not sorted");
        last = remaining;
        let state = task.state.get(cs);
        assert!(state.is_active() && !matches!(state, State::Ready), "stray timeout");
        timeouts.push(task);
    });

    for &task in tasks {
        let state = task.state.get(cs);
        assert_eq!(task.is_runnable(cs), contains(&ready, task), "ready queue is incomplete");
        if let State::Sleeping = state {
            assert!(contains(&timeouts, task), "sleeping task without timeout");
        }
        match state.wait_queue() {
            Some(waiters) => {
                let mut queue = Vec::new();
                waiters.audit(cs, |waiter| queue.push(waiter));
                assert!(contains(&queue, task), "waiting task is not in the wait queue");
                assert!(
                    queue.is_sorted_by_key(|waiter| waiter.priority.get(cs)),
                    "wait queue is not sorted",
                );
            }
            None => assert_eq!(task.queued.is_linked(cs), task.is_runnable(cs), "stray link"),
        }

        // Not based on `Tcb::owned` like the kernel, but on what the other tasks are waiting for.
        let mut priority = task.base_priority.get(cs);
        for waiter in tasks {
            if let State::WaitingForMutex(mutex) = waiter.state.get(cs) {
                let owner = mutex.owner.get(cs).expect("task waits for a free mutex");
                if ptr::eq(owner, task) {
                    priority = priority.min(waiter.priority.get(cs));
                }
            }
        }
        assert_eq!(task.priority.get(cs), priority, "wrong effective priority");
        let mut owned = task.owned.get(cs);
        while let Some(mutex) = owned {
            assert!(
                mutex.owner.get(cs).is_some_and(|owner| ptr::eq(owner, task)),
                "mutex is in the list of a task that does not own it",
            );
            owned = mutex.next_owned.get(cs);
        }
    }

    let expected = if SWITCH.locks.get(cs) != 0 { None } else { READY.front(cs).or(Some(&IDLE)) };
    let next = SWITCH.next.get(cs);
    assert!(expected.is_none_or(|task| ptr::eq(task, next)), "wrong task is scheduled");
}

/// Returns the kernel to its initial state. There must not be any tasks.
#[cfg(not(target_os = "none"))]
pub(crate) fn reset(cs: Cs<'_>, first_tick: Ticks) {
    SWITCH.current.set(cs, &IDLE);
    SWITCH.next.set(cs, &IDLE);
    SWITCH.locks.set(cs, 1);
    NOW.store(first_tick, Relaxed);
    EXPIRED.set(cs, first_tick);
}

/// Takes `task` out of all queues, whatever it is doing.
#[cfg(not(target_os = "none"))]
pub(crate) fn evict(cs: Cs<'_>, task: TaskRef) {
    transition(cs, task, task.state.get(cs), State::Dormant);
    task.suspended.set(cs, 0);
}

/// Makes the storage of an evicted task available again, and the mutexes that it still owns.
#[cfg(not(target_os = "none"))]
pub(crate) fn release(cs: Cs<'_>, task: TaskRef) {
    // It has not got around to creating the guard if it was stopped right after becoming the owner.
    let mut owned = task.owned.replace(cs, None);
    while let Some(mutex) = owned {
        mutex.owner.set(cs, None);
        owned = mutex.next_owned.replace(cs, None);
    }
    task.state.set(cs, State::Vacant);
}
