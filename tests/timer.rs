//! Software timers.

use std::sync::{
    Mutex as StdMutex,
    atomic::{AtomicU32, Ordering::Relaxed},
};

use ucosiii::{
    Error, sched, sim,
    sync::Semaphore,
    task::{self, Task, TaskState},
    time::{Ticks, delay, now},
    timer::{self, Timer},
};

type Log<T> = StdMutex<Vec<T>>;

/// Starts a task that runs the timers, with a priority more urgent than that of the main task.
macro_rules! spawn_service {
    ($priority:expr) => {{
        static SERVICE: Task<256> = Task::new();
        SERVICE.spawn("timers", $priority, timer::run).unwrap()
    }};
}

#[test]
fn calls_once() {
    static CALLS: Log<Ticks> = Log::new(vec![]);
    static TIMER: Timer = Timer::new(|| CALLS.lock().unwrap().push(now()));
    sim::run(10, || {
        // Can be started before the service.
        TIMER.start_once(5);
        assert_eq!(TIMER.remaining(), Some(5));
        spawn_service!(5);
        delay(3).unwrap();
        assert_eq!(TIMER.remaining(), Some(2));
        delay(10).unwrap();
        assert_eq!(*CALLS.lock().unwrap(), [5]);
        assert_eq!((TIMER.remaining(), TIMER.stop()), (None, false));

        TIMER.start_once(7);
        delay(100).unwrap();
        assert_eq!(*CALLS.lock().unwrap(), [5, 20]);

        // Must not be mistaken for a call that is late.
        TIMER.start_once(u32::MAX);
        delay(10).unwrap();
        assert_eq!(TIMER.remaining(), Some(u32::MAX - 10));
        assert_eq!(CALLS.lock().unwrap().len(), 2);
    });
}

#[test]
fn calls_periodically() {
    static CALLS: Log<Ticks> = Log::new(vec![]);
    static TIMER: Timer = Timer::new(|| CALLS.lock().unwrap().push(now()));
    sim::run(10, || {
        spawn_service!(5);
        TIMER.start_periodic(3, 10);
        delay(40).unwrap();
        assert_eq!(*CALLS.lock().unwrap(), [3, 13, 23, 33]);
        assert_eq!(TIMER.remaining(), Some(3));
        assert!(TIMER.stop());
        assert_eq!((TIMER.remaining(), TIMER.stop()), (None, false));
        delay(40).unwrap();
        assert_eq!(CALLS.lock().unwrap().len(), 4);

        // Changes from one kind to the other, and back.
        CALLS.lock().unwrap().clear();
        TIMER.start_periodic(1, 0);
        delay(3).unwrap();
        TIMER.start_once(2);
        delay(10).unwrap();
        TIMER.start_periodic(2, 4);
        delay(10).unwrap();
        assert_eq!(*CALLS.lock().unwrap(), [81, 82, 83, 85, 95, 99, 103]);
    });
}

/// A delay of 0 is over as soon as the service gets to run.
#[test]
fn can_call_immediately() {
    static CALLS: Log<Ticks> = Log::new(vec![]);
    static TIMER: Timer = Timer::new(|| CALLS.lock().unwrap().push(now()));
    sim::run(10, || {
        let service = spawn_service!(5);
        TIMER.start_once(0);
        assert_eq!(*CALLS.lock().unwrap(), [0]);
        sim::interrupt(|| {
            TIMER.start_periodic(0, 5);
            assert_eq!(TIMER.remaining(), Some(0));
        });
        assert_eq!(*CALLS.lock().unwrap(), [0, 0]);
        delay(5).unwrap();
        assert_eq!(*CALLS.lock().unwrap(), [0, 0, 5]);
        sim::audit(&[service]);
    });
}

#[test]
fn calls_in_order_of_deadline() {
    static LOG: Log<(u32, Ticks)> = Log::new(vec![]);
    fn call<const I: u32>() {
        LOG.lock().unwrap().push((I, now()));
    }
    static TIMERS: [Timer; 5] = [
        Timer::new(call::<0>),
        Timer::new(call::<1>),
        Timer::new(call::<2>),
        Timer::new(call::<3>),
        Timer::new(call::<4>),
    ];
    // The deadlines are on both sides of where the tick counter wraps around.
    sim::run_from(u32::MAX - 20, 10, || {
        spawn_service!(5);
        for (timer, delay) in TIMERS.iter().zip([30, 10, 20, 10, u32::MAX]) {
            timer.start_once(delay);
        }
        delay(5).unwrap();
        TIMERS[2].start_once(20);
        delay(100).unwrap();
        let expected = [(1, u32::MAX - 10), (3, u32::MAX - 10), (2, 4), (0, 9)];
        assert_eq!(*LOG.lock().unwrap(), expected);
        assert_eq!(TIMERS[4].remaining(), Some(u32::MAX - 105));
    });
}

/// Starting and stopping timers changes what the service waits for, but does not wake it up.
#[test]
fn service_wakes_up_only_for_calls() {
    static CALLS: AtomicU32 = AtomicU32::new(0);
    static EARLY: Timer = Timer::new(|| _ = CALLS.fetch_add(1, Relaxed));
    static LATE: Timer = Timer::new(|| _ = CALLS.fetch_add(100, Relaxed));
    sim::run(10, || {
        let service = spawn_service!(5);
        // If it was ready at some time, it could not run and would still be.
        let _lock = sched::lock().unwrap();
        let tick = |n: u32| (0..n).for_each(|_| sim::tick());
        assert_eq!(service.state(), TaskState::Waiting);
        LATE.start_once(20);
        for _ in 0..5 {
            EARLY.start_once(10);
            tick(3);
        }
        assert_eq!((EARLY.remaining(), LATE.remaining()), (Some(7), Some(5)));
        EARLY.start_once(3);
        assert!(EARLY.stop());
        tick(4);
        assert_eq!(service.state(), TaskState::Waiting);
        assert!(LATE.stop());
        assert!(!EARLY.stop());
        tick(100);
        assert_eq!(service.state(), TaskState::Waiting);
        EARLY.start_once(1);
        tick(1);
        assert_eq!(service.state(), TaskState::Ready);
        sim::audit(&[service, task::current().unwrap()]);
        drop(_lock);
        assert_eq!(CALLS.load(Relaxed), 1);
    });
}

/// Calls can be late, but none is lost, and those that follow are on time again.
#[test]
fn late_service_catches_up() {
    static CALLS: Log<(&str, Ticks)> = Log::new(vec![]);
    static FAST: Timer = Timer::new(|| CALLS.lock().unwrap().push(("fast", now())));
    static SLOW: Timer = Timer::new(|| CALLS.lock().unwrap().push(("slow", now())));
    sim::run(10, || {
        let service = spawn_service!(5);
        FAST.start_periodic(10, 10);
        service.suspend().unwrap();
        delay(35).unwrap();
        assert_eq!(FAST.remaining(), Some(0));
        // Counts from now, not from when the service should have run.
        SLOW.start_once(1);
        assert_eq!(SLOW.remaining(), Some(1));
        service.resume().unwrap();
        assert_eq!(*CALLS.lock().unwrap(), [("fast", 35); 3]);
        assert_eq!((FAST.remaining(), SLOW.remaining()), (Some(5), Some(1)));
        delay(10).unwrap();
        assert_eq!(CALLS.lock().unwrap()[3..], [("slow", 36), ("fast", 40)]);

        // The longest delay does not become a short one because the service is late.
        service.suspend().unwrap();
        delay(12).unwrap();
        SLOW.start_once(u32::MAX);
        assert!(SLOW.remaining().unwrap() > u32::MAX - 10);
        service.resume().unwrap();
        assert_eq!(CALLS.lock().unwrap()[5..], [("fast", 57)]);
        assert!(SLOW.remaining().unwrap() > u32::MAX - 10);
    });
}

/// The functions can do what tasks can, including to wait.
#[test]
fn functions_can_use_the_kernel() {
    static LOG: Log<(&str, Ticks)> = Log::new(vec![]);
    static WAKE: Semaphore = Semaphore::new(0);
    static REPEAT: Timer = Timer::new(|| {
        WAKE.signal().unwrap();
        let count = LOG.lock().unwrap().len();
        LOG.lock().unwrap().push(("repeat", now()));
        // Starts itself again, twice.
        if count < 2 {
            REPEAT.start_once(5);
        }
    });
    static STOPS: Timer = Timer::new(|| {
        assert!(STOPS.stop());
        assert!(OTHER.stop());
        delay(3).unwrap();
        LOG.lock().unwrap().push(("stops", now()));
    });
    static OTHER: Timer = Timer::new(|| unreachable!());
    sim::run(10, || {
        spawn_service!(5);
        REPEAT.start_once(5);
        for _ in 0..3 {
            WAKE.wait_timeout(10).unwrap();
        }
        assert_eq!(WAKE.wait_timeout(50), Err(Error::Timeout));
        assert_eq!(*LOG.lock().unwrap(), [("repeat", 5), ("repeat", 10), ("repeat", 15)]);

        LOG.lock().unwrap().clear();
        OTHER.start_once(5);
        STOPS.start_periodic(4, 4);
        delay(20).unwrap();
        assert_eq!(*LOG.lock().unwrap(), [("stops", 72)]);
    });
}

/// One task is enough. With another one, a function that takes long does not delay the others.
#[test]
fn several_tasks_can_run_timers() {
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    static LOG: Log<(&str, Ticks)> = Log::new(vec![]);
    static LONG: Timer = Timer::new(|| {
        delay(20).unwrap();
        LOG.lock().unwrap().push(("long", now()));
    });
    static SHORT: Timer = Timer::new(|| LOG.lock().unwrap().push(("short", now())));
    sim::run(10, || {
        for (task, priority) in TASKS.iter().zip([5, 6]) {
            task.spawn("timers", priority, timer::run).unwrap();
        }
        LONG.start_once(5);
        SHORT.start_periodic(10, 10);
        delay(35).unwrap();
        let expected = [("short", 10), ("short", 20), ("long", 25), ("short", 30)];
        assert_eq!(*LOG.lock().unwrap(), expected);
    });
}

/// If one of several tasks that run the timers is gone or suspended, the others take over.
#[test]
fn one_of_several_services_stops() {
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static CALLS: Log<(&str, Ticks)> = Log::new(vec![]);
    static TIMER: Timer = Timer::new(|| {
        CALLS.lock().unwrap().push((task::current().unwrap().name(), now()));
    });
    sim::run(10, || {
        let [first, second, _] = [("first", 5), ("second", 6), ("third", 7)].map({
            let mut tasks = TASKS.iter();
            move |(name, priority)| tasks.next().unwrap().spawn(name, priority, timer::run).unwrap()
        });
        TIMER.start_once(5);
        first.delete().unwrap();
        delay(10).unwrap();
        TIMER.start_once(5);
        second.suspend().unwrap();
        delay(10).unwrap();
        assert_eq!(*CALLS.lock().unwrap(), [("second", 5), ("third", 15)]);
    });
}

#[test]
fn service_returns_if_it_cannot_wait() {
    sim::run(10, || {
        sim::interrupt(|| assert_eq!(timer::run(), Err(Error::InIsr)));
        let _lock = sched::lock().unwrap();
        assert_eq!(timer::run(), Err(Error::SchedulerLocked));
    });
}

/// Timers that are still running at the end of a simulation do not go off in the next one.
#[test]
fn timers_end_with_the_simulation() {
    static CALLS: AtomicU32 = AtomicU32::new(0);
    static TIMERS: [Timer; 3] = [const { Timer::new(|| _ = CALLS.fetch_add(1, Relaxed)) }; 3];
    for first_tick in [100, 0, u32::MAX] {
        sim::run_from(first_tick, 10, || {
            spawn_service!(5);
            assert!(TIMERS.iter().all(|timer| timer.remaining().is_none()));
            delay(100).unwrap();
            assert_eq!(CALLS.load(Relaxed), 0);
            TIMERS.iter().for_each(|timer| timer.start_periodic(10, 10));
        });
    }
}
