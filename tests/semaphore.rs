//! Semaphores, and everything about waiting that they have in common with other objects.

use std::sync::Mutex as StdMutex;

use ucosiii::{
    Error, sched, sim,
    sync::Semaphore,
    task::{Task, TaskState},
    time::{delay, now},
};

type Log<T> = StdMutex<Vec<T>>;

#[test]
fn counts() {
    static SEM: Semaphore = Semaphore::new(2);
    sim::run(10, || {
        assert_eq!(SEM.wait(), Ok(()));
        assert_eq!(SEM.try_wait(), Ok(()));
        assert_eq!(SEM.try_wait(), Err(Error::WouldBlock));
        assert_eq!(SEM.signal(), Ok(()));
        assert_eq!(SEM.count(), 1);
        assert_eq!(SEM.set(u32::MAX), Ok(()));
        assert_eq!(SEM.signal(), Err(Error::Overflow));
        assert_eq!(SEM.count(), u32::MAX);
    });
}

#[test]
fn timeout_expires() {
    static SEM: Semaphore = Semaphore::new(0);
    sim::run(10, || {
        assert_eq!(SEM.wait_timeout(10), Err(Error::Timeout));
        assert_eq!(now(), 10);
    });
}

/// A waiter that has given up must not swallow a later signal.
#[test]
fn timed_out_task_is_no_longer_waiting() {
    static SEM: Semaphore = Semaphore::new(0);
    static WAITER: Task<256> = Task::new();
    sim::run(10, || {
        let waiter = WAITER
            .spawn("waiter", 5, || {
                assert_eq!(SEM.wait_timeout(5), Err(Error::Timeout));
                delay(100)
            })
            .unwrap();
        delay(10).unwrap();
        SEM.signal().unwrap();
        assert_eq!(SEM.count(), 1);
        assert_eq!(waiter.state(), TaskState::Delayed);
        sim::audit(&[waiter]);
    });
}

/// The timeout of a wait that ended in time must not affect what the task does next.
#[test]
fn signal_cancels_the_timeout() {
    static SEM: Semaphore = Semaphore::new(0);
    static WAITER: Task<256> = Task::new();
    static WOKEN: Log<u32> = Log::new(vec![]);
    sim::run(10, || {
        WAITER
            .spawn("waiter", 5, || {
                SEM.wait_timeout(10).unwrap();
                WOKEN.lock().unwrap().push(now());
                delay(20).unwrap();
                WOKEN.lock().unwrap().push(now());
            })
            .unwrap();
        delay(4).unwrap();
        SEM.signal().unwrap();
        delay(50).unwrap();
        assert_eq!(*WOKEN.lock().unwrap(), [4, 24]);
    });
}

#[test]
fn serves_by_priority_then_in_order() {
    static SEM: Semaphore = Semaphore::new(0);
    static TASKS: [Task<256>; 5] = [const { Task::new() }; 5];
    static ORDER: Log<usize> = Log::new(vec![]);
    sim::run(0, || {
        for (i, priority) in [20, 10, 20, 5, 10].into_iter().enumerate() {
            TASKS[i]
                .spawn("waiter", priority, move || {
                    SEM.wait().unwrap();
                    ORDER.lock().unwrap().push(i);
                })
                .unwrap();
            // Let it start waiting, so that the order of arrival is the order of spawning.
            delay(1).unwrap();
        }
        for _ in 0..5 {
            SEM.signal().unwrap();
            delay(1).unwrap();
        }
        assert_eq!(*ORDER.lock().unwrap(), [3, 1, 4, 0, 2]);
    });
}

#[test]
fn signal_preempts_only_for_a_more_urgent_task() {
    static URGENT: Semaphore = Semaphore::new(0);
    static RELAXED: Semaphore = Semaphore::new(0);
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    static LOG: Log<&str> = Log::new(vec![]);
    sim::run(10, || {
        TASKS[0]
            .spawn("urgent", 5, || {
                URGENT.wait().unwrap();
                LOG.lock().unwrap().push("urgent");
            })
            .unwrap();
        TASKS[1]
            .spawn("relaxed", 15, || {
                RELAXED.wait().unwrap();
                LOG.lock().unwrap().push("relaxed");
            })
            .unwrap();
        delay(1).unwrap();
        RELAXED.signal().unwrap();
        LOG.lock().unwrap().push("main 1");
        URGENT.signal().unwrap();
        LOG.lock().unwrap().push("main 2");
        delay(1).unwrap();
        assert_eq!(*LOG.lock().unwrap(), ["main 1", "urgent", "main 2", "relaxed"]);
    });
}

/// A task woken by an interrupt handler runs when the handler returns, not at the next tick.
#[test]
fn signal_from_interrupt_switches_on_return() {
    static SEM: Semaphore = Semaphore::new(0);
    static HANDLER_TASK: Task<256> = Task::new();
    static LOG: Log<&str> = Log::new(vec![]);
    sim::run(10, || {
        HANDLER_TASK
            .spawn("urgent", 5, || {
                SEM.wait().unwrap();
                LOG.lock().unwrap().push("task");
            })
            .unwrap();
        sim::interrupt(|| {
            SEM.signal().unwrap();
            LOG.lock().unwrap().push("handler");
        });
        LOG.lock().unwrap().push("interrupted");
        assert_eq!(*LOG.lock().unwrap(), ["handler", "task", "interrupted"]);
        assert_eq!(now(), 0);
    });
}

#[test]
fn set_does_not_pass_over_waiters() {
    static SEM: Semaphore = Semaphore::new(0);
    static WAITER: Task<256> = Task::new();
    sim::run(10, || {
        WAITER.spawn("waiter", 5, || SEM.wait()).unwrap();
        assert_eq!(SEM.set(3), Err(Error::HasWaiters));
        SEM.signal().unwrap();
        assert_eq!(SEM.set(3), Ok(()));
    });
}

/// Where a call cannot wait it fails, and leaves no trace. Where it need not wait it succeeds.
#[test]
fn waiting_is_refused_where_it_is_impossible() {
    static EMPTY: Semaphore = Semaphore::new(0);
    static FULL: Semaphore = Semaphore::new(3);
    sim::run(10, || {
        sim::interrupt(|| {
            assert_eq!(EMPTY.wait(), Err(Error::InIsr));
            assert_eq!(EMPTY.try_wait(), Err(Error::WouldBlock));
            assert_eq!(FULL.try_wait(), Ok(()));
        });
        {
            let _lock = sched::lock().unwrap();
            assert_eq!(EMPTY.wait(), Err(Error::SchedulerLocked));
            assert_eq!(FULL.wait(), Ok(()));
        }
        sim::with_interrupts_masked(|| {
            assert_eq!(EMPTY.wait_timeout(5), Err(Error::InCriticalSection));
            assert_eq!(FULL.wait(), Ok(()));
        });
        sim::audit(&[ucosiii::task::current().unwrap()]);
        EMPTY.signal().unwrap();
        assert_eq!(EMPTY.count(), 1);
    });
}

/// A kernel call inside a critical section must not end it.
#[test]
fn critical_sections_nest() {
    static SEM: Semaphore = Semaphore::new(0);
    static URGENT: Task<256> = Task::new();
    static LOG: Log<&str> = Log::new(vec![]);
    sim::run(10, || {
        URGENT
            .spawn("urgent", 5, || {
                SEM.wait().unwrap();
                LOG.lock().unwrap().push("urgent");
            })
            .unwrap();
        sim::with_interrupts_masked(|| {
            SEM.signal().unwrap();
            LOG.lock().unwrap().push("still masked");
        });
        assert_eq!(*LOG.lock().unwrap(), ["still masked", "urgent"]);
    });
}
