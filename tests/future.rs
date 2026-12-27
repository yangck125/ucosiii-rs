//! Running futures in tasks.

use std::{
    future::{self, Future, poll_fn},
    pin::pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    task::{Poll, Waker},
};

use ucosiii::{
    Error, sched, sim,
    task::{self, Task, TaskState, block_on, block_on_timeout},
    time::{delay, now},
};

/// Something that an interrupt handler triggers and a future waits for.
struct Event {
    happened: AtomicBool,
    waker: StdMutex<Option<Waker>>,
    polls: AtomicU32,
}

impl Event {
    const fn new() -> Self {
        Event {
            happened: AtomicBool::new(false),
            waker: StdMutex::new(None),
            polls: AtomicU32::new(0),
        }
    }

    fn trigger(&self) {
        self.happened.store(true, Relaxed);
        self.wake();
    }

    fn wake(&self) {
        let waker = self.waker.lock().unwrap().clone();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn wait(&self) -> impl Future<Output = u32> {
        poll_fn(|context| {
            self.polls.fetch_add(1, Relaxed);
            *self.waker.lock().unwrap() = Some(context.waker().clone());
            if self.happened.swap(false, Relaxed) { Poll::Ready(now()) } else { Poll::Pending }
        })
    }

    fn polls(&self) -> u32 {
        self.polls.swap(0, Relaxed)
    }
}

#[test]
fn ready_future_does_not_wait() {
    sim::run(10, || {
        assert_eq!(block_on(async { 42 }), Ok(42));
        assert_eq!(block_on_timeout(async { 42 }, 0), Ok(42));
        // So this is possible anywhere, except in interrupt handlers.
        let _lock = sched::lock().unwrap();
        sim::with_interrupts_masked(|| assert_eq!(block_on(future::ready(42)), Ok(42)));
        sim::interrupt(|| assert_eq!(block_on(future::ready(42)), Err(Error::InIsr)));
    });
}

#[test]
fn others_run_while_a_future_waits() {
    static EVENT: Event = Event::new();
    static READER: Task<256> = Task::new();
    static RESULTS: StdMutex<Vec<u32>> = StdMutex::new(vec![]);
    sim::run(10, || {
        let reader = READER
            .spawn("reader", 5, || {
                for _ in 0..3 {
                    let result = block_on(EVENT.wait()).unwrap();
                    RESULTS.lock().unwrap().push(result);
                }
            })
            .unwrap();
        for i in 1..=3 {
            assert_eq!(reader.state(), TaskState::Waiting);
            sim::audit(&[reader]);
            delay(10).unwrap();
            // It runs as soon as the handler returns.
            sim::interrupt(|| EVENT.trigger());
            assert_eq!(RESULTS.lock().unwrap().len(), i);
        }
        assert_eq!(*RESULTS.lock().unwrap(), [10, 20, 30]);
        // Each one was polled when it began to wait, and when it was woken.
        assert_eq!(EVENT.polls(), 6);
        assert_eq!(reader.state(), TaskState::Dormant);
        // This waker is of no use any more, but may still be around.
        EVENT.wake();
    });
}

/// The interrupt can occur at any time between polling the future and waiting.
#[test]
fn no_wake_gets_lost() {
    static EVENT: Event = Event::new();
    static POINT: AtomicU32 = AtomicU32::new(0);
    for point in 0..12 {
        sim::run(10, move || {
            POINT.store(point, Relaxed);
            sim::on_unmask(|| {
                if POINT.fetch_sub(1, Relaxed) == 0 {
                    EVENT.trigger();
                }
            });
            // The last points are only reached with the first ticks.
            let end = block_on_timeout(EVENT.wait(), 1000).unwrap();
            assert!(end < 10, "{end}");
        });
    }
}

#[test]
fn future_can_be_woken_for_nothing() {
    static EVENT: Event = Event::new();
    static READER: Task<256> = Task::new();
    sim::run(10, || {
        let reader = READER
            .spawn("reader", 5, || {
                assert_eq!(block_on_timeout(EVENT.wait(), 25), Err(Error::Timeout));
                assert_eq!(now(), 25);
                // The remaining time is what counts, not when the future was woken last.
                assert_eq!(EVENT.polls(), 3);
                assert_eq!(block_on(EVENT.wait()), Ok(40));
            })
            .unwrap();
        for _ in 0..3 {
            delay(10).unwrap();
            EVENT.wake();
        }
        delay(10).unwrap();
        EVENT.trigger();
        assert_eq!(reader.state(), TaskState::Dormant);
    });
}

/// Such futures let others run for a moment. This one never waits, but it must end nevertheless.
#[test]
fn future_can_wake_itself() {
    static POLLS: AtomicU32 = AtomicU32::new(0);
    let restless = || {
        poll_fn(|context| {
            context.waker().wake_by_ref();
            sim::tick();
            if POLLS.fetch_add(1, Relaxed) == 5 { Poll::Ready(()) } else { Poll::Pending }
        })
    };
    sim::run(10, move || {
        assert_eq!(block_on(restless()), Ok(()));
        assert_eq!(POLLS.swap(0, Relaxed), 6);
        assert_eq!(block_on_timeout(restless(), 0), Err(Error::WouldBlock));
        assert_eq!(POLLS.swap(0, Relaxed), 1);
        assert_eq!(block_on_timeout(restless(), 3), Err(Error::Timeout));
        assert_eq!(POLLS.swap(0, Relaxed), 3);
        assert_eq!(block_on_timeout(restless(), 6), Ok(()));
        assert_eq!(now(), 16);
    });
}

#[test]
fn unsuccessful_future_is_dropped() {
    static READER: Task<256> = Task::new();
    static RESULT: StdMutex<Option<Error>> = StdMutex::new(None);
    sim::run(10, || {
        let data = Arc::new(());
        let wait_forever = |timeout: Option<u32>| {
            let data = data.clone();
            let future = async move {
                let _data = data;
                future::pending::<()>().await
            };
            let entry = move || {
                let result = match timeout {
                    Some(ticks) => block_on_timeout(future, ticks),
                    None => block_on(future),
                };
                *RESULT.lock().unwrap() = result.err();
                delay(1000).unwrap();
            };
            READER.spawn("reader", 5, entry).unwrap()
        };
        let finish = |task: task::TaskHandle| {
            assert_eq!(Arc::strong_count(&data), 1);
            task.cancel_delay().unwrap();
            RESULT.lock().unwrap().take()
        };

        let task = wait_forever(Some(0));
        assert_eq!(finish(task), Some(Error::WouldBlock));

        let task = wait_forever(Some(10));
        delay(9).unwrap();
        assert_eq!(Arc::strong_count(&data), 2);
        delay(1).unwrap();
        assert_eq!(finish(task), Some(Error::Timeout));

        let task = wait_forever(None);
        delay(100).unwrap();
        assert_eq!(Arc::strong_count(&data), 2);
        task.cancel_wait().unwrap();
        assert_eq!(finish(task), Some(Error::Cancelled));
    });
}

#[test]
fn waiting_is_refused_where_it_is_impossible() {
    sim::run(10, || {
        sim::with_interrupts_masked(|| {
            assert_eq!(block_on(future::pending::<()>()), Err(Error::InCriticalSection));
        });
        let _lock = sched::lock().unwrap();
        assert_eq!(block_on(future::pending::<()>()), Err(Error::SchedulerLocked));
    });
}

/// While a future calls `block_on` itself, a wake can be meant for either of the two.
#[test]
fn futures_can_be_nested() {
    static OUTER: Event = Event::new();
    static INNER: Event = Event::new();
    static READER: Task<256> = Task::new();
    sim::run(10, || {
        let reader = READER
            .spawn("reader", 5, || {
                let mut outer = pin!(OUTER.wait());
                let mut inner_result = None;
                let result = block_on(poll_fn(|context| {
                    let result = outer.as_mut().poll(context);
                    if inner_result.is_none() {
                        inner_result = Some(block_on(INNER.wait()));
                    }
                    result
                }));
                assert_eq!(inner_result, Some(Ok(20)));
                assert_eq!(result, Ok(20));
            })
            .unwrap();
        delay(10).unwrap();
        OUTER.trigger();
        delay(10).unwrap();
        INNER.trigger();
        assert_eq!(reader.state(), TaskState::Dormant);
    });
}

/// After the task has finished with a future, its wakers must not have any effect.
#[test]
fn stale_waker_is_harmless() {
    static STALE: Event = Event::new();
    static CURRENT: Event = Event::new();
    sim::run(10, || {
        assert_eq!(block_on_timeout(STALE.wait(), 0), Err(Error::WouldBlock));
        STALE.wake();
        assert_eq!(delay(5), Ok(()));
        assert_eq!(block_on_timeout(CURRENT.wait(), 5), Err(Error::Timeout));
        // Once at the beginning, and never again.
        assert_eq!(CURRENT.polls(), 1);
    });
}
