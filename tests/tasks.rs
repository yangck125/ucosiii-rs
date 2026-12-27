//! Spawning, ending, suspending and deleting tasks.

use std::{
    mem,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
};

use ucosiii::{
    Error,
    config::PRIORITY_LEVELS,
    sched, sim,
    sync::Semaphore,
    task::{self, Task, TaskState},
    time::{delay, now},
};

type Log<T> = StdMutex<Vec<T>>;

#[test]
fn spawn_checks_its_arguments() {
    static TASK: Task<256> = Task::new();
    sim::run(10, || {
        if let Ok(too_high) = u8::try_from(PRIORITY_LEVELS) {
            assert_eq!(TASK.spawn("t", too_high, || {}).err(), Some(Error::InvalidPriority));
        }
        sim::interrupt(|| assert_eq!(TASK.spawn("t", 5, || {}).err(), Some(Error::InIsr)));
        let lowest = (PRIORITY_LEVELS - 1) as u8;
        let task = TASK.spawn("t", lowest, || {}).unwrap();
        assert_eq!((task.name(), task.priority()), ("t", lowest));
        assert_eq!(TASK.spawn("t", 5, || {}).err(), Some(Error::InUse));

        let me = task::current().unwrap();
        assert!(me == me && me != task);
        assert_eq!(format!("{me:?}, {task:?}"), r#"TaskHandle("main"), TaskHandle("t")"#);
    });
}

/// Values move into the task and are dropped when it ends, and then its storage is free again.
#[test]
fn storage_can_be_reused_after_return() {
    static TASK: Task<256> = Task::new();
    static SUM: AtomicU32 = AtomicU32::new(0);
    sim::run(10, || {
        let value = Arc::new(5);
        for i in 0..20 {
            let value = value.clone();
            let task = TASK
                .spawn("adds", 5, move || {
                    SUM.fetch_add(*value + i, Relaxed);
                    delay(3).unwrap();
                })
                .unwrap();
            assert_eq!(TASK.spawn("t", 5, || {}).err(), Some(Error::InUse));
            delay(3 + i % 2).unwrap();
            assert_eq!(task.state(), TaskState::Dormant);
            for result in [task.suspend(), task.resume(), task.delete()] {
                assert_eq!(result, Err(Error::NotActive));
            }
        }
        assert_eq!(SUM.load(Relaxed), 20 * 5 + 190);
        assert_eq!(Arc::strong_count(&value), 1);
    });
}

#[test]
fn large_and_aligned_closures() {
    #[repr(align(64))]
    struct Aligned([u8; 100]);
    // Their addresses differ by 8 modulo 64, so at most one of them is suitably aligned already.
    static TASKS: [Task<500>; 8] = [const { Task::new() }; 8];
    static SUM: AtomicU32 = AtomicU32::new(0);
    sim::run(10, || {
        for task in &TASKS {
            let data = Aligned([3; 100]);
            task.spawn("t", 5, move || {
                let data = data;
                SUM.fetch_add(data.0.iter().map(|&b| u32::from(b)).sum(), Relaxed);
            })
            .unwrap();
        }
        assert_eq!(SUM.load(Relaxed), 8 * 300);
    });
}

#[test]
fn more_urgent_task_starts_immediately() {
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    static LOG: Log<&str> = Log::new(vec![]);
    sim::run(10, || {
        TASKS[0].spawn("same", 10, || LOG.lock().unwrap().push("same")).unwrap();
        TASKS[1].spawn("urgent", 9, || LOG.lock().unwrap().push("urgent")).unwrap();
        LOG.lock().unwrap().push("main");
        delay(1).unwrap();
        assert_eq!(*LOG.lock().unwrap(), ["urgent", "main", "same"]);
    });
}

/// Whoever changes a priority, the task that is the most urgent one from then on runs.
#[test]
fn priority_can_be_changed() {
    static WORKER: Task<256> = Task::new();
    static LOG: Log<&str> = Log::new(vec![]);
    fn log(entry: &'static str) {
        LOG.lock().unwrap().push(entry);
    }
    sim::run(10, || {
        let main = task::current().unwrap();
        let worker = WORKER
            .spawn("worker", 15, || {
                log("worker, now more urgent");
                assert_eq!(task::current().unwrap().set_priority(12), Ok(5));
                log("worker, after main has changed its own");
            })
            .unwrap();
        assert_eq!(worker.set_priority(11), Ok(15));
        log("main, still more urgent");
        sim::interrupt(|| {
            assert_eq!(worker.set_priority(5), Ok(11));
            log("interrupt");
        });
        log("main, after the worker has changed its own");
        assert_eq!(worker.priority(), 12);
        assert_eq!(main.set_priority(13), Ok(10));

        let expected = [
            "main, still more urgent",
            "interrupt",
            "worker, now more urgent",
            "main, after the worker has changed its own",
            "worker, after main has changed its own",
        ];
        assert_eq!(*LOG.lock().unwrap(), expected);
        assert_eq!(worker.state(), TaskState::Dormant);
        assert_eq!(worker.set_priority(5), Err(Error::NotActive));
        if let Ok(too_high) = u8::try_from(PRIORITY_LEVELS) {
            assert_eq!(main.set_priority(too_high), Err(Error::InvalidPriority));
        }
        assert_eq!(main.priority(), 13);
    });
}

/// A task that becomes as urgent as others comes after them, whatever it is doing at that time.
#[test]
fn task_that_becomes_more_urgent_queues_up() {
    static SEM: Semaphore = Semaphore::new(0);
    static TASKS: [Task<256>; 4] = [const { Task::new() }; 4];
    static LOG: Log<usize> = Log::new(vec![]);
    let activities: [(&str, fn()); 4] = [
        ("ready", || {}),
        ("waiting", || SEM.wait().unwrap()),
        ("delayed", || delay(5).unwrap()),
        ("suspended", || task::current().unwrap().suspend().unwrap()),
    ];
    for (name, activity) in activities {
        LOG.lock().unwrap().clear();
        sim::run(1, move || {
            let tasks = [0, 1, 2, 3].map(|id| {
                let entry = move || {
                    activity();
                    LOG.lock().unwrap().push(id);
                };
                TASKS[id].spawn("t", 5 + id as u8, entry).unwrap()
            });
            if name != "ready" {
                delay(1).unwrap();
            }
            assert_eq!(tasks[2].set_priority(6), Ok(7));
            assert_eq!(tasks[3].set_priority(4), Ok(8));
            assert_eq!(tasks.map(|task| task.priority()), [5, 6, 6, 4]);
            sim::audit(&tasks);

            // Let them continue, all at the same time.
            for task in tasks {
                SEM.signal().unwrap();
                let _ = task.resume();
            }
            delay(10).unwrap();
            assert_eq!(*LOG.lock().unwrap(), [3, 0, 1, 2], "{name}");
            SEM.set(0).unwrap();
        });
    }
}

/// A task that becomes less urgent, but not less than others, continues to run.
#[test]
fn running_task_can_become_less_urgent() {
    static OTHER: Task<256> = Task::new();
    static OTHER_RAN: AtomicBool = AtomicBool::new(false);
    sim::run(5, || {
        let me = task::current().unwrap();
        OTHER.spawn("other", 10, || OTHER_RAN.store(true, Relaxed)).unwrap();
        assert_eq!(me.set_priority(10), Ok(5));
        assert!(!OTHER_RAN.load(Relaxed));
        assert_eq!(me.set_priority(11), Ok(10));
        assert!(OTHER_RAN.load(Relaxed));
    });
}

/// Deleting a task must leave no trace of it in any queue, and not harm others in there.
#[test]
fn delete_in_every_state() {
    static SEM: Semaphore = Semaphore::new(0);
    static VICTIMS: [Task<256>; 4] = [const { Task::new() }; 4];
    static PEERS: [Task<256>; 3] = [const { Task::new() }; 3];
    static PROGRESS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
    sim::run(5, || {
        let peers = [0, 1, 2].map(|i| {
            PEERS[i]
                .spawn("peer", 10, move || {
                    loop {
                        match i {
                            0 => task::yield_now().unwrap(),
                            1 => delay(1).unwrap(),
                            _ => SEM.wait().unwrap(),
                        }
                        PROGRESS[i].fetch_add(1, Relaxed);
                        sim::tick();
                    }
                })
                .unwrap()
        });
        let ready = VICTIMS[0]
            .spawn("ready", 10, || {
                loop {
                    sim::tick()
                }
            })
            .unwrap();
        let sleeping = VICTIMS[1].spawn("sleeping", 10, || delay(1000)).unwrap();
        let waiting = VICTIMS[2].spawn("waiting", 10, || SEM.wait()).unwrap();
        let timed = VICTIMS[3].spawn("timed", 10, || SEM.wait_timeout(1000)).unwrap();
        delay(100).unwrap();

        let victims = [ready, sleeping, waiting, timed];
        for task in victims {
            task.delete().unwrap();
            assert_eq!(task.state(), TaskState::Dormant);
            sim::audit(&[&victims[..], &peers[..]].concat());
        }
        let before = [0, 1, 2].map(|i| PROGRESS[i].load(Relaxed));
        SEM.signal().unwrap();
        delay(100).unwrap();
        for i in 0..3 {
            assert!(PROGRESS[i].load(Relaxed) > before[i], "peer {i} is stuck");
        }
        assert_eq!(SEM.count(), 0);
        // What is on the stack was not dropped, so nobody else may have it.
        assert_eq!(VICTIMS[0].spawn("again", 10, || {}).err(), Some(Error::InUse));
    });
}

#[test]
fn task_can_delete_itself() {
    static TASK: Task<256> = Task::new();
    static REFUSED: Log<Error> = Log::new(vec![]);
    sim::run(10, || {
        let task = TASK
            .spawn("t", 5, || {
                let me = task::current().unwrap();
                let refused = sim::with_interrupts_masked(|| me.delete());
                REFUSED.lock().unwrap().push(refused.unwrap_err());
                let lock = sched::lock().unwrap();
                let refused = me.delete();
                drop(lock);
                REFUSED.lock().unwrap().push(refused.unwrap_err());
                me.delete().unwrap();
                unreachable!();
            })
            .unwrap();
        assert_eq!(task.state(), TaskState::Dormant);
        // Not checked by the task itself, as it would be gone if it was not refused.
        assert_eq!(*REFUSED.lock().unwrap(), [Error::InCriticalSection, Error::SchedulerLocked]);
        sim::interrupt(|| assert_eq!(task.delete(), Err(Error::InIsr)));
    });
}

#[test]
fn suspension_nests() {
    static TASK: Task<256> = Task::new();
    static RUNS: AtomicU32 = AtomicU32::new(0);
    sim::run(10, || {
        let task = TASK
            .spawn("t", 5, || {
                loop {
                    RUNS.fetch_add(1, Relaxed);
                    delay(1).unwrap();
                }
            })
            .unwrap();
        assert_eq!(task.resume(), Err(Error::NotSuspended));
        task.suspend().unwrap();
        task.suspend().unwrap();
        let runs = RUNS.load(Relaxed);
        delay(10).unwrap();
        task.resume().unwrap();
        delay(10).unwrap();
        assert_eq!((RUNS.load(Relaxed), task.state()), (runs, TaskState::Suspended));
        task.resume().unwrap();
        assert_eq!(RUNS.load(Relaxed), runs + 1);
    });
}

#[test]
fn suspension_depth_is_limited() {
    static TASK: Task<256> = Task::new();
    sim::run(10, || {
        let task = TASK.spawn("t", 20, || {}).unwrap();
        for _ in 0..255 {
            task.suspend().unwrap();
        }
        assert_eq!(task.suspend(), Err(Error::Overflow));
        sim::audit(&[task]);
        for _ in 0..255 {
            task.resume().unwrap();
        }
        delay(1).unwrap();
        assert_eq!(task.state(), TaskState::Dormant);
    });
}

/// Delays and timeouts continue while a task is suspended.
#[test]
fn waits_end_while_suspended() {
    static SEM: Semaphore = Semaphore::new(0);
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static LOG: Log<(&str, u32)> = Log::new(vec![]);
    sim::run(10, || {
        let tasks = [
            TASKS[0].spawn("signalled", 4, || {
                assert_eq!(SEM.wait_timeout(50), Ok(()));
                LOG.lock().unwrap().push(("signalled", now()));
            }),
            TASKS[1].spawn("timed out", 5, || {
                assert_eq!(SEM.wait_timeout(10), Err(Error::Timeout));
                LOG.lock().unwrap().push(("timed out", now()));
            }),
            TASKS[2].spawn("delayed", 6, || {
                delay(100).unwrap();
                LOG.lock().unwrap().push(("delayed", now()));
            }),
        ]
        .map(Result::unwrap);
        for task in tasks {
            task.suspend().unwrap();
        }
        SEM.signal().unwrap();
        delay(30).unwrap();
        assert_eq!(*LOG.lock().unwrap(), []);
        sim::audit(&tasks);
        for task in tasks {
            task.resume().unwrap();
        }
        delay(200).unwrap();
        assert_eq!(*LOG.lock().unwrap(), [("signalled", 30), ("timed out", 30), ("delayed", 100)]);
    });
}

#[test]
fn task_can_suspend_itself() {
    static TASK: Task<256> = Task::new();
    static RESUMED_AT: AtomicU32 = AtomicU32::new(0);
    sim::run(10, || {
        let task = TASK
            .spawn("t", 5, || {
                let me = task::current().unwrap();
                {
                    let _lock = sched::lock().unwrap();
                    assert_eq!(me.suspend(), Err(Error::SchedulerLocked));
                }
                me.suspend().unwrap();
                RESUMED_AT.store(now(), Relaxed);
            })
            .unwrap();
        delay(8).unwrap();
        assert_eq!(task.state(), TaskState::Suspended);
        sim::interrupt(|| task.resume().unwrap());
        assert_eq!(RESUMED_AT.load(Relaxed), 8);
    });
}

/// An interrupt handler can stop the task that it has interrupted.
#[test]
fn interrupt_can_suspend_current_task() {
    static TASK: Task<256> = Task::new();
    static STEP: AtomicU32 = AtomicU32::new(0);
    sim::run(10, || {
        let task = TASK
            .spawn("t", 5, || {
                let me = task::current().unwrap();
                sim::interrupt(|| me.suspend().unwrap());
                STEP.store(1, Relaxed);
            })
            .unwrap();
        delay(5).unwrap();
        assert_eq!((STEP.load(Relaxed), task.state()), (0, TaskState::Suspended));
        task.resume().unwrap();
        assert_eq!(STEP.load(Relaxed), 1);
    });
}

/// It would not be running any more if it had not locked the scheduler.
#[test]
fn task_can_end_while_suspended() {
    static TASK: Task<256> = Task::new();
    static RUNS: AtomicU32 = AtomicU32::new(0);
    sim::run(10, || {
        for i in 1..=2 {
            let task = TASK.spawn("t", 5, || {
                let me = task::current().unwrap();
                mem::forget(sched::lock());
                sim::interrupt(|| me.suspend().unwrap());
                RUNS.fetch_add(1, Relaxed);
            });
            assert_eq!(task.unwrap().state(), TaskState::Dormant);
            assert_eq!(RUNS.load(Relaxed), i);
        }
    });
}

#[test]
fn reports_unused_stack() {
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    sim::run(10, || {
        // Tasks run on a separate stack here, so only the closure takes up space.
        let data = [1u32; 50];
        let task = TASKS[0].spawn("t", 20, move || assert_eq!(data[0], 1)).unwrap();
        assert!((190..=206).contains(&task.stack_unused()), "{}", task.stack_unused());
        let task = TASKS[1].spawn("t", 20, || {}).unwrap();
        assert!((250..=255).contains(&task.stack_unused()), "{}", task.stack_unused());
    });
}
