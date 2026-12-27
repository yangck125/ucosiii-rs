//! Preemption, time slicing and the scheduler lock.

use std::sync::{
    Mutex as StdMutex,
    atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};

use ucosiii::{
    config::{PRIORITY_LEVELS, TIME_SLICE},
    sched, sim,
    sync::Semaphore,
    task::{self, Task},
    time::{delay, now},
};

type Log<T> = StdMutex<Vec<T>>;

/// Records which task is running at each tick.
fn spin(log: &'static Log<usize>, id: usize) -> ! {
    loop {
        log.lock().unwrap().push(id);
        sim::tick();
    }
}

/// Combines equal neighbours: `[1, 1, 2]` becomes `[(1, 2), (2, 1)]`.
fn run_lengths(log: &Log<usize>) -> Vec<(usize, u32)> {
    let log = log.lock().unwrap();
    log.chunk_by(|a, b| a == b).map(|run| (run[0], run.len() as u32)).collect()
}

#[test]
fn most_urgent_task_runs_first() {
    static TASKS: [Task<256>; PRIORITY_LEVELS] = [const { Task::new() }; PRIORITY_LEVELS];
    static ORDER: Log<usize> = Log::new(vec![]);
    sim::run(0, || {
        let lock = sched::lock().unwrap();
        // In an order that has nothing to do with the priorities: 37 and 64 have no common factor.
        for priority in (0..PRIORITY_LEVELS).map(|i| i * 37 % PRIORITY_LEVELS) {
            TASKS[priority]
                .spawn("t", priority as u8, move || ORDER.lock().unwrap().push(priority))
                .unwrap();
        }
        drop(lock);
        delay(1).unwrap();
        assert!(ORDER.lock().unwrap().iter().copied().eq(0..PRIORITY_LEVELS));
    });
}

#[test]
fn time_slices_alternate() {
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static LOG: Log<usize> = Log::new(vec![]);
    sim::run(0, || {
        for (id, task) in TASKS.iter().enumerate() {
            task.spawn("spins", 10, move || spin(&LOG, id)).unwrap();
        }
        TASKS[0].spawn("still running", 10, || {}).unwrap_err();
        let slice = u32::from(TIME_SLICE);
        delay(6 * slice).unwrap();
        let expected = [0, 1, 2, 0, 1, 2].map(|id| (id, slice));
        assert_eq!(run_lengths(&LOG), expected);
    });
}

#[test]
fn time_slices_can_be_changed() {
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    static LOG: Log<usize> = Log::new(vec![]);
    sim::run(0, || {
        let tasks = [0, 1].map(|id| TASKS[id].spawn("spins", 10, move || spin(&LOG, id)).unwrap());
        tasks[0].set_time_slice(2);
        tasks[1].set_time_slice(5);
        delay(14).unwrap();
        assert_eq!(run_lengths(&LOG), [(0, 2), (1, 5), (0, 2), (1, 5)]);

        // Without a limit, the second task does not get to run any more.
        tasks[0].set_time_slice(0);
        LOG.lock().unwrap().clear();
        delay(100).unwrap();
        assert_eq!(run_lengths(&LOG), [(0, 100)]);
    });
}

#[test]
fn time_slice_can_end_during_scheduler_lock() {
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    static LOG: Log<&str> = Log::new(vec![]);
    sim::run(0, || {
        TASKS[0]
            .spawn("locks", 10, || {
                task::current().unwrap().set_time_slice(3);
                let lock = sched::lock().unwrap();
                for _ in 0..4 {
                    sim::tick();
                }
                LOG.lock().unwrap().push("unlock");
                drop(lock);
                LOG.lock().unwrap().push("continue");
            })
            .unwrap();
        TASKS[1].spawn("peer", 10, || LOG.lock().unwrap().push("peer")).unwrap();
        delay(10).unwrap();
        assert_eq!(*LOG.lock().unwrap(), ["unlock", "peer", "continue"]);
    });
}

/// Being preempted is not the fault of a task, so it keeps its place and the rest of its slice.
#[test]
fn preempted_task_continues_before_its_peers() {
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    static LOG: Log<usize> = Log::new(vec![]);
    sim::run(0, || {
        for (id, task) in TASKS.iter().enumerate() {
            task.spawn("spins", 10, move || spin(&LOG, id)).unwrap().set_time_slice(10);
        }
        for _ in 0..5 {
            delay(4).unwrap();
        }
        assert_eq!(run_lengths(&LOG), [(0, 10), (1, 10)]);
    });
}

/// The first version lost ready tasks when a tick occurred between a task leaving the ready queue
/// and the context switch. So let one occur wherever that is possible.
#[test]
fn tick_at_any_point_of_blocking() {
    static SEM: Semaphore = Semaphore::new(0);
    static TASKS: [Task<256>; 4] = [const { Task::new() }; 4];
    static PROGRESS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
    const ROUNDS: u32 = if cfg!(miri) { 2 } else { 100 };
    sim::run(5, || {
        let tasks = [0, 1, 2, 3].map(|id| {
            let task = TASKS[id]
                .spawn("t", 10, move || {
                    loop {
                        match id {
                            0 => delay(3).unwrap(),
                            1 => drop(SEM.wait_timeout(2)),
                            _ => sim::tick(),
                        }
                        PROGRESS[id].fetch_add(1, Relaxed);
                    }
                })
                .unwrap();
            task.set_time_slice(1);
            task
        });
        sim::on_unmask(move || {
            sim::audit(&tasks);
            sim::tick();
        });
        for _ in 0..ROUNDS {
            let before = PROGRESS.each_ref().map(|n| n.load(Relaxed));
            delay(500).unwrap();
            for (id, before) in before.into_iter().enumerate() {
                assert!(PROGRESS[id].load(Relaxed) > before, "task {id} is lost");
            }
        }
    });
}

#[test]
fn yield_lets_peers_run() {
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    static LOG: Log<usize> = Log::new(vec![]);
    sim::run(0, || {
        for (id, task) in TASKS.iter().enumerate() {
            task.spawn("t", 10, move || {
                for _ in 0..3 {
                    LOG.lock().unwrap().push(id);
                    task::yield_now().unwrap();
                }
            })
            .unwrap();
        }
        delay(1).unwrap();
        assert_eq!(*LOG.lock().unwrap(), [0, 1, 0, 1, 0, 1]);
        // Nobody else at this priority.
        task::yield_now().unwrap();
        assert_eq!(now(), 1);
    });
}

/// Every turn is a full time slice, even if the task gave up the rest of the previous one, and a
/// tick occurs before the next task gets to run.
#[test]
fn yielding_does_not_shorten_the_next_turn() {
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    static LOG: Log<usize> = Log::new(vec![]);
    static YIELDING: AtomicBool = AtomicBool::new(false);
    sim::run(0, || {
        sim::on_unmask(|| {
            if YIELDING.swap(false, Relaxed) {
                sim::tick();
            }
        });
        for (id, task) in TASKS.iter().enumerate() {
            let task = task.spawn("t", 10, move || {
                if id == 0 {
                    for _ in 0..3 {
                        LOG.lock().unwrap().push(id);
                        sim::tick();
                    }
                    YIELDING.store(true, Relaxed);
                    task::yield_now().unwrap();
                }
                spin(&LOG, id)
            });
            task.unwrap().set_time_slice(5);
        }
        delay(19).unwrap();
        assert_eq!(run_lengths(&LOG), [(0, 3), (1, 5), (0, 5), (1, 5)]);
    });
}

#[test]
fn scheduler_lock_defers_switches() {
    static SEM: Semaphore = Semaphore::new(0);
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    static LOG: Log<&str> = Log::new(vec![]);
    sim::run(10, || {
        TASKS[0]
            .spawn("woken by signal", 5, || {
                SEM.wait().unwrap();
                LOG.lock().unwrap().push("signal");
            })
            .unwrap();
        TASKS[1]
            .spawn("woken by tick", 4, || {
                delay(2).unwrap();
                LOG.lock().unwrap().push("tick");
            })
            .unwrap();
        let outer = sched::lock().unwrap();
        let inner = sched::lock().unwrap();
        sim::interrupt(|| {
            assert!(sched::lock().is_err());
            SEM.signal().unwrap();
        });
        for _ in 0..30 {
            sim::tick();
        }
        drop(inner);
        LOG.lock().unwrap().push("unlock");
        drop(outer);
        assert_eq!(*LOG.lock().unwrap(), ["unlock", "tick", "signal"]);
    });
}

/// A switch that was requested, but could not happen yet, must not happen after locking either.
#[test]
fn scheduler_lock_cancels_pending_switch() {
    static SEM: Semaphore = Semaphore::new(0);
    static TASK: Task<256> = Task::new();
    static LOG: Log<&str> = Log::new(vec![]);
    sim::run(10, || {
        TASK.spawn("t", 5, || {
            SEM.wait().unwrap();
            LOG.lock().unwrap().push("woken");
        })
        .unwrap();
        let lock = sim::with_interrupts_masked(|| {
            SEM.signal().unwrap();
            sched::lock().unwrap()
        });
        LOG.lock().unwrap().push("locked");
        drop(lock);
        assert_eq!(*LOG.lock().unwrap(), ["locked", "woken"]);
    });
}

/// A lock that a task leaks ends with it.
#[test]
fn scheduler_lock_does_not_outlive_task() {
    static TASK: Task<256> = Task::new();
    sim::run(10, || {
        TASK.spawn("t", 5, || std::mem::forget(sched::lock())).unwrap();
        delay(5).unwrap();
        assert_eq!(now(), 5);
    });
}
