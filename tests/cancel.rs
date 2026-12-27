//! Cancelling what a task is waiting for.

use std::{
    future,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
};

use ucosiii::{
    Error, Result,
    pool::Pool,
    sched, sim,
    sync::{EventFlags, Mutex, Queue, Semaphore, Until},
    task::{self, Task, TaskState},
    time::{delay, delay_until, now},
    timer::{self, Timer},
};

type Log<T> = StdMutex<Vec<T>>;

static NEVER: Semaphore = Semaphore::new(0);

#[test]
fn every_wait_can_be_cancelled() {
    static LOCKED: Mutex<()> = Mutex::new(());
    static EMPTY: Queue<u32, 1> = Queue::new();
    static FULL: Queue<u32, 1> = Queue::new();
    static FLAGS: EventFlags = EventFlags::new(0);
    static POOL: Pool<u32, 1> = Pool::new([0]);
    static TIMER: Timer = Timer::new(|| {});
    static TASK: Task<256> = Task::new();
    static RESULT: StdMutex<Option<Result<()>>> = StdMutex::new(None);

    let waits: [fn() -> Result<()>; 18] = [
        || delay(100),
        || delay_until(now() + 100),
        task::wait_signal,
        || task::wait_signal_timeout(100),
        || task::block_on(future::pending()),
        || task::block_on_timeout(future::pending(), 100),
        || NEVER.wait(),
        || NEVER.wait_timeout(100),
        || LOCKED.lock().map(drop),
        || LOCKED.lock_timeout(100).map(drop),
        || EMPTY.recv().map(drop),
        || EMPTY.recv_timeout(100).map(drop),
        || {
            let error = FULL.send(7).unwrap_err();
            assert_eq!(error.message, 7);
            Err(error.error)
        },
        || FLAGS.wait(Until::any(1)).map(drop),
        || POOL.get().map(drop),
        timer::run,
        || {
            TIMER.start_once(100);
            timer::run()
        },
        || {
            TIMER.stop();
            timer::run()
        },
    ];
    sim::run(10, move || {
        let _guard = LOCKED.lock().unwrap();
        let _taken = POOL.get().unwrap();
        FULL.send(1).unwrap();
        for (i, wait) in waits.into_iter().enumerate() {
            let entry = move || *RESULT.lock().unwrap() = Some(wait());
            for waits_already in [true, false] {
                let priority = if waits_already { 5 } else { 15 };
                let task = TASK.spawn("waits", priority, entry).unwrap();
                sim::interrupt(|| task.cancel_wait().unwrap());
                sim::audit(&[task, task::current().unwrap()]);
                if !waits_already {
                    assert_eq!(task.state(), TaskState::Ready);
                    delay(1).unwrap();
                }
                assert_eq!(task.state(), TaskState::Dormant, "wait {i}");
                assert_eq!(RESULT.lock().unwrap().take(), Some(Err(Error::Cancelled)), "wait {i}");
                assert_eq!(task.cancel_wait(), Err(Error::NotActive));
            }
        }
        // Nothing is left of the waits.
        assert_eq!(FULL.try_recv(), Ok(1));
        assert!(FULL.is_empty());
        NEVER.signal().unwrap();
        assert_eq!(NEVER.try_wait(), Ok(()));
        assert_eq!(task::current().unwrap().priority(), 10);
    });
}

/// It only affects a single call, and no call that does not have to wait.
#[test]
fn cancels_the_next_wait_only() {
    static ITEMS: Semaphore = Semaphore::new(2);
    static TASK: Task<256> = Task::new();
    static LOG: Log<(Result<()>, u32)> = Log::new(vec![]);
    sim::run(10, || {
        let task = TASK
            .spawn("waits", 15, || {
                let log = |result| LOG.lock().unwrap().push((result, now()));
                log(ITEMS.wait());
                log(delay(0));
                log(ITEMS.wait_timeout(5));
                log(ITEMS.try_wait());
                {
                    let _lock = sched::lock().unwrap();
                    log(ITEMS.wait());
                }
                log(ITEMS.wait_timeout(5));
                log(ITEMS.wait_timeout(5));
                log(delay(5));
            })
            .unwrap();
        // Several of them count as one.
        task.cancel_wait().unwrap();
        task.cancel_wait().unwrap();
        delay(100).unwrap();
        let expected = [
            (Ok(()), 0),
            (Ok(()), 0),
            (Ok(()), 0),
            (Err(Error::WouldBlock), 0),
            (Err(Error::SchedulerLocked), 0),
            (Err(Error::Cancelled), 0),
            (Err(Error::Timeout), 5),
            (Ok(()), 10),
        ];
        assert_eq!(*LOG.lock().unwrap(), expected);
    });
}

/// What a task was given is not taken away again, even if it has not noticed yet.
#[test]
fn does_not_affect_a_wait_that_is_over() {
    static NUMBERS: Queue<u32, 1> = Queue::new();
    static TASK: Task<256> = Task::new();
    static LOG: Log<Result<u32>> = Log::new(vec![]);
    sim::run(10, || {
        let task = TASK
            .spawn("receives", 15, || {
                for _ in 0..3 {
                    let result = NUMBERS.recv_timeout(5);
                    LOG.lock().unwrap().push(result);
                }
            })
            .unwrap();
        delay(1).unwrap();
        NUMBERS.send(1).unwrap();
        task.cancel_wait().unwrap();
        delay(100).unwrap();
        let expected = [Ok(1), Err(Error::Cancelled), Err(Error::Timeout)];
        assert_eq!(*LOG.lock().unwrap(), expected);
    });
}

#[test]
fn suspended_task_notices_when_it_is_resumed() {
    static TASK: Task<256> = Task::new();
    static RESULT: StdMutex<Option<(Result<()>, u32)>> = StdMutex::new(None);
    sim::run(10, || {
        let task = TASK
            .spawn("waits", 5, || {
                let result = NEVER.wait();
                *RESULT.lock().unwrap() = Some((result, now()));
            })
            .unwrap();
        task.suspend().unwrap();
        task.cancel_wait().unwrap();
        delay(7).unwrap();
        assert_eq!((*RESULT.lock().unwrap(), task.state()), (None, TaskState::Suspended));
        task.resume().unwrap();
        assert_eq!(*RESULT.lock().unwrap(), Some((Err(Error::Cancelled), 7)));
    });
}

/// The owner of a mutex loses what it has inherited, as after a timeout.
#[test]
fn ends_inheritance() {
    static DATA: Mutex<()> = Mutex::new(());
    static TASK: Task<256> = Task::new();
    sim::run(10, || {
        let me = task::current().unwrap();
        let guard = DATA.lock().unwrap();
        let task = TASK.spawn("waits", 5, || DATA.lock().map(drop)).unwrap();
        assert_eq!(me.priority(), 5);
        task.cancel_wait().unwrap();
        assert_eq!((me.priority(), task.state()), (10, TaskState::Dormant));
        drop(guard);
        assert_eq!(DATA.owner(), None);
    });
}

/// The way to stop a task without losing what it has on its stack. It can be spawned again, and what
/// was meant for the previous one does not affect the new one.
#[test]
fn stops_a_task_in_an_orderly_way() {
    static KEYS: Queue<u32, 4> = Queue::new();
    static ECHO: Task<256> = Task::new();
    static SUM: AtomicU32 = AtomicU32::new(0);
    sim::run(10, || {
        let value = Arc::new(());
        for _ in 0..3 {
            let on_stack = value.clone();
            let echo = ECHO
                .spawn("echo", 15, move || -> Result<()> {
                    let _on_stack = on_stack;
                    loop {
                        SUM.fetch_add(KEYS.recv()?, Relaxed);
                    }
                })
                .unwrap();
            delay(1).unwrap();
            for key in 1..=4 {
                KEYS.send(key).unwrap();
            }
            echo.cancel_wait().unwrap();
            delay(1).unwrap();
            assert_eq!(echo.state(), TaskState::Dormant);
            assert_eq!(Arc::strong_count(&value), 1);

            // This one does not wait for anything, so the request remains.
            let task = ECHO.spawn("no waits", 15, || {}).unwrap();
            task.cancel_wait().unwrap();
            delay(1).unwrap();
            assert_eq!(task.state(), TaskState::Dormant);
        }
        assert_eq!(SUM.load(Relaxed), 3 * 10);
    });
}
