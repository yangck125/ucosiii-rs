//! The semaphore that every task has.

use std::sync::{
    Mutex as StdMutex,
    atomic::{AtomicU32, Ordering::Relaxed},
};

use ucosiii::{
    Error, sched, sim,
    sync::Semaphore,
    task::{self, Task, TaskState, try_wait_signal, wait_signal, wait_signal_timeout},
    time::{delay, now},
};

type Log<T> = StdMutex<Vec<T>>;

#[test]
fn signals_are_counted() {
    sim::run(10, || {
        let me = task::current().unwrap();
        assert_eq!(try_wait_signal(), Err(Error::WouldBlock));
        me.signal().unwrap();
        me.signal().unwrap();
        assert_eq!(wait_signal(), Ok(()));
        assert_eq!(wait_signal_timeout(5), Ok(()));
        assert_eq!(wait_signal_timeout(5), Err(Error::Timeout));
        assert_eq!(now(), 5);
    });
}

#[test]
#[cfg_attr(miri, ignore = "takes minutes")]
fn number_of_signals_is_limited() {
    sim::run(10, || {
        let me = task::current().unwrap();
        for _ in 0..u16::MAX {
            me.signal().unwrap();
        }
        assert_eq!(me.signal(), Err(Error::Overflow));
        for _ in 0..u16::MAX {
            try_wait_signal().unwrap();
        }
        assert_eq!(try_wait_signal(), Err(Error::WouldBlock));
    });
}

#[test]
fn signal_from_interrupt_switches_on_return() {
    static WORKER: Task<256> = Task::new();
    static LOG: Log<&str> = Log::new(vec![]);
    sim::run(10, || {
        let worker = WORKER
            .spawn("worker", 5, || {
                for _ in 0..2 {
                    wait_signal().unwrap();
                    LOG.lock().unwrap().push("worker");
                }
            })
            .unwrap();
        for _ in 0..2 {
            assert_eq!(worker.state(), TaskState::Waiting);
            sim::interrupt(|| {
                worker.signal().unwrap();
                LOG.lock().unwrap().push("handler");
            });
        }
        assert_eq!(*LOG.lock().unwrap(), ["handler", "worker", "handler", "worker"]);
        assert_eq!(worker.signal(), Err(Error::NotActive));
        assert_eq!(now(), 0);
    });
}

/// Only [`wait_signal`] ends with a signal. Everything else is not affected by it, and vice versa.
#[test]
fn signals_do_not_interfere_with_other_waits() {
    static NEVER: Semaphore = Semaphore::new(0);
    static WORKER: Task<256> = Task::new();
    static LOG: Log<u32> = Log::new(vec![]);
    sim::run(10, || {
        let worker = WORKER
            .spawn("worker", 5, || {
                assert_eq!(NEVER.wait_timeout(10), Err(Error::Timeout));
                delay(10).unwrap();
                LOG.lock().unwrap().push(now());
                // The signals have been kept until now.
                wait_signal().unwrap();
                wait_signal().unwrap();
                LOG.lock().unwrap().push(now());
                wait_signal().unwrap();
                LOG.lock().unwrap().push(now());
                delay(10).unwrap();
                LOG.lock().unwrap().push(now());
            })
            .unwrap();
        delay(5).unwrap();
        worker.signal().unwrap();
        delay(10).unwrap();
        worker.signal().unwrap();
        delay(10).unwrap();
        assert_eq!(worker.cancel_delay(), Err(Error::NotDelayed));
        sim::audit(&[worker]);
        worker.signal().unwrap();
        delay(20).unwrap();
        assert_eq!(*LOG.lock().unwrap(), [20, 20, 25, 35]);
    });
}

/// The timeout of a wait that ended in time must not affect what the task does next.
#[test]
fn signal_cancels_the_timeout() {
    static WORKER: Task<256> = Task::new();
    static ENDED: AtomicU32 = AtomicU32::new(0);
    sim::run(10, || {
        let worker = WORKER
            .spawn("worker", 5, || {
                wait_signal_timeout(10).unwrap();
                delay(20).unwrap();
                ENDED.store(now(), Relaxed);
            })
            .unwrap();
        delay(4).unwrap();
        worker.signal().unwrap();
        delay(50).unwrap();
        assert_eq!(ENDED.load(Relaxed), 24);
    });
}

#[test]
fn signals_to_a_task_do_not_outlive_it() {
    static WORKER: Task<256> = Task::new();
    static RESULTS: Log<ucosiii::Result<()>> = Log::new(vec![]);
    sim::run(10, || {
        for _ in 0..2 {
            let worker = WORKER
                .spawn("worker", 15, || RESULTS.lock().unwrap().push(try_wait_signal()))
                .unwrap();
            // The second one does not get any.
            if RESULTS.lock().unwrap().is_empty() {
                worker.signal().unwrap();
                worker.signal().unwrap();
            }
            delay(1).unwrap();
        }
        assert_eq!(*RESULTS.lock().unwrap(), [Ok(()), Err(Error::WouldBlock)]);
    });
}

#[test]
fn waiting_is_refused_where_it_is_impossible() {
    sim::run(10, || {
        let me = task::current().unwrap();
        me.signal().unwrap();
        // The signals are for the interrupted task, not for the handler.
        sim::interrupt(|| {
            assert_eq!(wait_signal(), Err(Error::InIsr));
            assert_eq!(try_wait_signal(), Err(Error::InIsr));
        });
        sim::with_interrupts_masked(|| {
            assert_eq!(wait_signal(), Ok(()));
            assert_eq!(wait_signal(), Err(Error::InCriticalSection));
        });
        let _lock = sched::lock().unwrap();
        assert_eq!(wait_signal(), Err(Error::SchedulerLocked));
        assert_eq!(try_wait_signal(), Err(Error::WouldBlock));
    });
}
