//! Memory pools.

use std::{
    ptr,
    sync::{Arc, Mutex as StdMutex},
};

use ucosiii::{
    Error,
    pool::{Pool, Pooled},
    sim,
    sync::Queue,
    task::{Task, TaskState},
    time::{delay, now},
};

type Log<T> = StdMutex<Vec<T>>;

#[test]
fn gives_out_each_value_once() {
    static POOL: Pool<u32, 3> = Pool::new([10, 20, 30]);
    sim::run(10, || {
        for round in 0..5 {
            assert_eq!(POOL.available(), 3);
            let mut values = [(); 3].map(|()| POOL.get().unwrap());
            assert_eq!(POOL.available(), 0);
            assert_eq!(POOL.try_get().err(), Some(Error::WouldBlock));

            // Nobody has changed them since the previous round.
            let mut sorted = values.each_ref().map(|value| **value);
            sorted.sort();
            assert_eq!(sorted, [10 + round, 20 + round, 30 + round]);
            values.iter_mut().for_each(|value| **value += 1);

            // In a different order each time.
            values.rotate_left(round as usize % 3);
            let addresses = values.each_ref().map(|value| ptr::from_ref(&**value));
            assert!(addresses[0] != addresses[1] && addresses[1] != addresses[2]);
            drop(values);
        }
    });
}

#[test]
fn values_need_not_be_copy() {
    #[repr(align(32))]
    struct Buffer(Vec<u8>, Option<Arc<()>>);
    static POOL: Pool<Buffer, 2> = Pool::new([Buffer(Vec::new(), None), Buffer(Vec::new(), None)]);
    let shared = Arc::new(());
    let copy = shared.clone();
    sim::run(10, move || {
        for i in 0..4 {
            let mut first = POOL.get().unwrap();
            let mut second = POOL.get().unwrap();
            assert!(ptr::from_ref(&*first).is_aligned() && ptr::from_ref(&*second).is_aligned());
            assert_eq!((first.0.len(), second.0.len()), (i, i));
            first.0.push(1);
            second.0.push(2);
            // Drops what was there before, which returning a value does not. Being the one that
            // was returned last, `first` is the same value each time.
            assert_eq!(first.1.is_some(), i > 0);
            first.1 = Some(copy.clone());
            assert_eq!(Arc::strong_count(&copy), 3);
        }
    });
    assert_eq!(Arc::strong_count(&shared), 2);
}

#[test]
fn returned_value_is_handed_to_the_waiting_task() {
    static POOL: Pool<&str, 1> = Pool::new([""]);
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static LOG: Log<(&str, &str, u32)> = Log::new(vec![]);
    sim::run(10, || {
        let mut value = POOL.get().unwrap();
        *value = "main";
        for (task, (name, priority)) in TASKS.iter().zip([("b", 7), ("a", 6), ("c", 15)]) {
            task.spawn(name, priority, move || {
                let mut value = POOL.get().unwrap();
                LOG.lock().unwrap().push((name, *value, now()));
                *value = name;
                delay(1).unwrap();
            })
            .unwrap();
        }
        delay(5).unwrap();
        assert_eq!(*LOG.lock().unwrap(), []);
        drop(value);
        // It belongs to somebody else all the time.
        assert_eq!((POOL.available(), POOL.try_get().err()), (0, Some(Error::WouldBlock)));
        delay(5).unwrap();
        assert_eq!(*LOG.lock().unwrap(), [("a", "main", 5), ("b", "a", 6), ("c", "b", 7)]);
        assert_eq!((POOL.available(), *POOL.get().unwrap()), (1, "c"));
    });
}

#[test]
fn timeout_expires() {
    static POOL: Pool<u32, 1> = Pool::new([0]);
    static WAITER: Task<256> = Task::new();
    sim::run(10, || {
        let value = POOL.get().unwrap();
        let waiter = WAITER
            .spawn("waiter", 5, || {
                assert_eq!(POOL.get_timeout(10).err(), Some(Error::Timeout));
                assert_eq!(now(), 10);
                delay(100).unwrap();
            })
            .unwrap();
        delay(20).unwrap();
        // The task has given up, so it must not get the value any more.
        drop(value);
        assert_eq!((POOL.available(), waiter.state()), (1, TaskState::Delayed));
        assert_eq!(POOL.get_timeout(10).map(|value| *value).ok(), Some(0));
    });
}

/// The combination that the pool is made for.
#[test]
fn values_travel_through_queues() {
    static POOL: Pool<[u32; 100], 2> = Pool::new([[0; 100]; 2]);
    static QUEUE: Queue<Pooled<[u32; 100]>, 2> = Queue::new();
    static RECEIVER: Task<256> = Task::new();
    static SUMS: Log<u32> = Log::new(vec![]);
    sim::run(10, || {
        RECEIVER
            .spawn("receiver", 15, || {
                loop {
                    let buffer = QUEUE.recv().unwrap();
                    let sum = buffer.iter().sum();
                    drop(buffer);
                    SUMS.lock().unwrap().push(sum);
                }
            })
            .unwrap();
        for i in 1..=5 {
            let mut buffer = POOL.get().unwrap();
            buffer.fill(i);
            // As long as the pool is, so there is always space.
            assert!(QUEUE.try_send(buffer).is_ok());
        }
        delay(1).unwrap();
        assert_eq!(*SUMS.lock().unwrap(), [100, 200, 300, 400, 500]);

        // An interrupt handler can do the same, and drop what it cannot send.
        sim::interrupt(|| {
            assert_eq!(POOL.get().map(|_| ()), Ok(()));
            let first = POOL.try_get().unwrap();
            let second = POOL.try_get().unwrap();
            assert_eq!(POOL.get().err(), Some(Error::InIsr));
            drop(first);
            QUEUE.try_send(second).unwrap();
        });
        delay(1).unwrap();
        assert_eq!((SUMS.lock().unwrap().len(), POOL.available()), (6, 2));
    });
}

/// Tasks that are stopped at the end of a simulation return what they have, even if they have not
/// had a chance to look at it.
#[test]
fn pool_is_complete_in_the_next_simulation() {
    static POOL: Pool<u32, 2> = Pool::new([0; 2]);
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    for _ in 0..3 {
        sim::run(10, || {
            assert_eq!(POOL.available(), 2);
            let first = POOL.get().unwrap();
            TASKS[0]
                .spawn("owns", 5, || {
                    let _value = POOL.get().unwrap();
                    delay(100).unwrap();
                })
                .unwrap();
            let waits = TASKS[1].spawn("waits", 5, || drop(POOL.get())).unwrap();
            waits.suspend().unwrap();
            drop(first);
            assert_eq!(POOL.available(), 0);
        });
    }
}
