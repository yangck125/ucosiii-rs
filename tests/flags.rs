//! Event flags.

use std::sync::Mutex as StdMutex;

use ucosiii::{
    Error, sched, sim,
    sync::{EventFlags, Until},
    task::{self, Task, TaskState},
    time::{delay, now},
};

type Log<T> = StdMutex<Vec<T>>;

#[test]
fn flags_are_set_and_cleared() {
    static FLAGS: EventFlags = EventFlags::new(0b0001);
    sim::run(10, || {
        FLAGS.set(0b0110);
        assert_eq!(FLAGS.get(), 0b0111);
        FLAGS.clear(0b1011);
        assert_eq!(FLAGS.get(), 0b0100);
        sim::interrupt(|| {
            FLAGS.set(1 << 31);
            FLAGS.clear(0b0100);
        });
        assert_eq!(FLAGS.get(), 1 << 31);
    });
}

/// Every condition, on every state of the flags that makes a difference.
#[test]
fn conditions() {
    static FLAGS: EventFlags = EventFlags::new(0);
    const MASK: u32 = 0b0110;
    sim::run(10, || {
        for flags in 0..16 {
            FLAGS.clear(u32::MAX);
            FLAGS.set(flags);
            let (set, clear) = (flags & MASK, !flags & MASK);
            let expected = [
                (Until::any(MASK), set, set != 0),
                (Until::all(MASK), set, set == MASK),
                (Until::any_clear(MASK), clear, clear != 0),
                (Until::all_clear(MASK), clear, clear == MASK),
            ];
            for (until, matching, met) in expected {
                let expected = if met { Ok(matching) } else { Err(Error::WouldBlock) };
                assert_eq!(FLAGS.try_wait(until), expected, "{until:?} with {flags:#b}");
                assert_eq!(FLAGS.get(), flags);
                assert_eq!(FLAGS.try_wait(until.consume()), expected);
                assert_eq!(FLAGS.get(), if met { flags ^ matching } else { flags });
                FLAGS.set(flags);
                FLAGS.clear(!flags);
            }
        }
    });
}

#[test]
fn waits_until_the_condition_is_met() {
    static FLAGS: EventFlags = EventFlags::new(0b1000);
    static TASKS: [Task<256>; 4] = [const { Task::new() }; 4];
    static LOG: Log<(&str, u32, u32)> = Log::new(vec![]);
    sim::run(10, || {
        let waits = [
            ("any", Until::any(0b0011)),
            ("all", Until::all(0b0011)),
            ("any clear", Until::any_clear(0b1010)),
            ("all clear", Until::all_clear(0b1010)),
        ];
        // The second flag is set, so that "any clear" has to wait as well.
        FLAGS.set(0b0010);
        FLAGS.clear(0b0001);
        for (task, (name, until)) in TASKS.iter().zip(waits) {
            task.spawn(name, 5, move || {
                let met_by = FLAGS.wait(until).unwrap();
                LOG.lock().unwrap().push((name, met_by, now()));
            })
            .unwrap();
        }
        // This one did not have to.
        assert_eq!(*LOG.lock().unwrap(), [("any", 0b0010, 0)]);
        delay(1).unwrap();
        FLAGS.set(0b0001);
        delay(1).unwrap();
        FLAGS.clear(0b0010);
        delay(1).unwrap();
        FLAGS.clear(0b1000);
        assert_eq!(
            LOG.lock().unwrap()[1..],
            [("all", 0b0011, 1), ("any clear", 0b0010, 2), ("all clear", 0b1010, 3)]
        );
        assert_eq!(FLAGS.get(), 0b0001);
    });
}

/// All tasks that wait for an event get it at the same time, the most urgent one runs first, and
/// then it is over.
#[test]
fn event_reaches_all_waiting_tasks() {
    static FLAGS: EventFlags = EventFlags::new(0);
    static TASKS: [Task<256>; 4] = [const { Task::new() }; 4];
    static LOG: Log<(usize, u32)> = Log::new(vec![]);
    sim::run(10, || {
        let waits = [(8, 0b01), (6, 0b11), (7, 0b10), (5, 0b01)];
        let tasks = [0, 1, 2, 3].map(|i| {
            let (priority, mask) = waits[i];
            let task = TASKS[i].spawn("t", priority, move || {
                let met_by = FLAGS.wait(Until::any(mask).consume()).unwrap();
                LOG.lock().unwrap().push((i, met_by));
            });
            task.unwrap()
        });
        FLAGS.set(0b101);
        assert_eq!(*LOG.lock().unwrap(), [(3, 0b01), (1, 0b01), (0, 0b01)]);
        assert_eq!(FLAGS.get(), 0b100);
        assert_eq!(tasks[2].state(), TaskState::Waiting);
        sim::audit(&tasks);
        FLAGS.set(0b010);
        assert_eq!(LOG.lock().unwrap()[3..], [(2, 0b10)]);
        assert_eq!(FLAGS.get(), 0b100);
    });
}

/// Consuming flags changes them, which can be what somebody else is waiting for.
#[test]
fn consuming_wakes_others() {
    static FLAGS: EventFlags = EventFlags::new(0b001);
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static LOG: Log<(&str, u32)> = Log::new(vec![]);
    sim::run(10, || {
        let waits = [
            ("third", 5, Until::all(0b1100)),
            ("second", 6, Until::any_clear(0b001).consume()),
            ("first", 7, Until::all(0b011).consume()),
        ];
        let tasks = [0, 1, 2].map(|i| {
            let (name, priority, until) = waits[i];
            let task = TASKS[i].spawn(name, priority, move || {
                let met_by = FLAGS.wait(until).unwrap();
                LOG.lock().unwrap().push((name, met_by));
            });
            task.unwrap()
        });
        // Meets the condition of the first task. That clears both flags, which meets the condition
        // of the second one, and that sets the flag again.
        FLAGS.set(0b010);
        assert_eq!(*LOG.lock().unwrap(), [("second", 0b001), ("first", 0b011)]);
        assert_eq!(FLAGS.get(), 0b001);
        sim::audit(&tasks);

        // The same without the first task having to wait.
        TASKS[1].spawn("again", 6, || FLAGS.wait(Until::all_clear(0b011)).unwrap()).unwrap();
        assert_eq!(FLAGS.wait(Until::any(0b001).consume()), Ok(0b001));
        assert_eq!(tasks[1].state(), TaskState::Dormant);
        FLAGS.set(0b1100);
        assert_eq!(LOG.lock().unwrap()[2..], [("third", 0b1100)]);
    });
}

#[test]
fn timeout_expires() {
    static FLAGS: EventFlags = EventFlags::new(0);
    static SETTER: Task<256> = Task::new();
    sim::run(10, || {
        FLAGS.set(0b01);
        assert_eq!(FLAGS.wait_timeout(Until::all(0b11).consume(), 10), Err(Error::Timeout));
        assert_eq!((FLAGS.get(), now()), (0b01, 10));
        SETTER
            .spawn("setter", 15, || {
                delay(5).unwrap();
                FLAGS.set(0b10);
            })
            .unwrap();
        assert_eq!(FLAGS.wait_timeout(Until::all(0b11), 10), Ok(0b11));
        assert_eq!(now(), 15);
    });
}

#[test]
fn waiting_is_refused_where_it_is_impossible() {
    static FLAGS: EventFlags = EventFlags::new(0b01);
    sim::run(10, || {
        sim::interrupt(|| {
            assert_eq!(FLAGS.wait(Until::any(0b10)), Err(Error::InIsr));
            assert_eq!(FLAGS.wait(Until::any(0b01)), Ok(0b01));
        });
        let lock = sched::lock().unwrap();
        assert_eq!(FLAGS.wait(Until::any(0b10)), Err(Error::SchedulerLocked));
        drop(lock);
        sim::with_interrupts_masked(|| {
            assert_eq!(FLAGS.wait(Until::any(0b10)), Err(Error::InCriticalSection));
        });
        sim::audit(&[task::current().unwrap()]);
        assert_eq!(FLAGS.get(), 0b01);
    });
}
