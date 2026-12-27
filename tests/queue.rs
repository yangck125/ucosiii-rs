//! Message queues.

use std::sync::{Arc, Mutex as StdMutex};

use ucosiii::{
    Error, sched, sim,
    sync::Queue,
    task::{self, Task, TaskState},
    time::{delay, now},
};

type Log<T> = StdMutex<Vec<T>>;

#[test]
fn keeps_messages_in_order() {
    static QUEUE: Queue<u32, 3> = Queue::new();
    sim::run(10, || {
        // More than once around the ring buffer, starting at each of its places.
        for i in 0..10 {
            assert!(QUEUE.is_empty());
            assert_eq!(QUEUE.try_recv(), Err(Error::WouldBlock));
            for n in 0..3 {
                assert_eq!(QUEUE.try_send(i + n), Ok(()));
                assert_eq!((QUEUE.len(), QUEUE.is_empty()), (n as usize + 1, false));
            }
            let error = QUEUE.try_send(99).unwrap_err();
            assert_eq!((error.error, error.message), (Error::WouldBlock, 99));
            for n in 0..3 {
                assert_eq!(QUEUE.recv(), Ok(i + n));
            }
            QUEUE.send(0).unwrap();
            assert_eq!(QUEUE.recv_timeout(5), Ok(0));
        }
        assert_eq!(now(), 0);
    });
}

#[test]
fn message_at_the_front_overtakes() {
    static QUEUE: Queue<u32, 4> = Queue::new();
    sim::run(10, || {
        for _ in 0..5 {
            QUEUE.try_send(1).unwrap();
            QUEUE.try_send(2).unwrap();
            QUEUE.try_send_front(3).unwrap();
            QUEUE.try_send_front(4).unwrap();
            assert_eq!(QUEUE.try_send_front(5).unwrap_err().message, 5);
            let received = [(); 4].map(|()| QUEUE.try_recv().unwrap());
            assert_eq!(received, [4, 3, 1, 2]);
            // So that the next round starts at another place.
            QUEUE.try_send_front(6).unwrap();
            assert_eq!(QUEUE.try_recv(), Ok(6));
            QUEUE.try_send(7).unwrap();
            assert_eq!(QUEUE.try_recv(), Ok(7));
            QUEUE.try_send(8).unwrap();
            assert_eq!(QUEUE.try_recv(), Ok(8));
        }
    });
}

/// The receiver runs before `send` returns if it is more urgent, and nobody can take the message
/// that it was woken for.
#[test]
fn message_is_handed_to_the_waiting_task() {
    static QUEUE: Queue<&str, 1> = Queue::new();
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    static LOG: Log<(&str, &str)> = Log::new(vec![]);
    sim::run(10, || {
        for (task, (name, priority)) in TASKS.iter().zip([("urgent", 5), ("relaxed", 15)]) {
            task.spawn(name, priority, move || {
                let message = QUEUE.recv().unwrap();
                LOG.lock().unwrap().push((name, message));
            })
            .unwrap();
        }
        delay(1).unwrap();
        QUEUE.send("first").unwrap();
        assert_eq!(*LOG.lock().unwrap(), [("urgent", "first")]);
        QUEUE.send("second").unwrap();
        // The task that this belongs to has not run yet.
        assert_eq!(QUEUE.try_recv(), Err(Error::WouldBlock));
        assert!(QUEUE.is_empty());
        QUEUE.send("third").unwrap();
        assert_eq!(QUEUE.len(), 1);
        delay(1).unwrap();
        assert_eq!(LOG.lock().unwrap()[1..], [("relaxed", "second")]);
        assert_eq!(QUEUE.recv(), Ok("third"));
    });
}

#[test]
fn full_queue_makes_senders_wait() {
    static QUEUE: Queue<u32, 2> = Queue::new();
    static SENDERS: [Task<256>; 3] = [const { Task::new() }; 3];
    sim::run(10, || {
        QUEUE.send(1).unwrap();
        QUEUE.send(2).unwrap();
        let senders = [(3, 7), (4, 6), (5, 7)].map(|(message, priority)| {
            let task = &SENDERS[message as usize - 3];
            task.spawn("sender", priority, move || QUEUE.send(message).unwrap()).unwrap()
        });
        assert_eq!((QUEUE.len(), senders[0].state()), (2, TaskState::Waiting));
        // The oldest message comes first, then those of the senders by priority.
        for expected in [1, 2, 4, 3, 5] {
            assert_eq!(QUEUE.recv_timeout(5), Ok(expected));
        }
        assert_eq!((QUEUE.len(), now()), (0, 0));
        sim::audit(&senders);
    });
}

/// If a call fails, the message stays with the sender, and does not turn up in the queue later.
#[test]
fn timeouts_expire() {
    static QUEUE: Queue<Arc<u32>, 1> = Queue::new();
    static SENDER: Task<256> = Task::new();
    sim::run(10, || {
        assert_eq!(QUEUE.recv_timeout(10), Err(Error::Timeout));
        assert_eq!(now(), 10);

        let message = Arc::new(1);
        QUEUE.send(message.clone()).unwrap();
        let copy = message.clone();
        SENDER
            .spawn("sender", 5, move || {
                let error = QUEUE.send_timeout(copy, 10).unwrap_err();
                assert_eq!((error.error, *error.message, now()), (Error::Timeout, 1, 20));
            })
            .unwrap();
        assert_eq!(Arc::strong_count(&message), 3);
        delay(20).unwrap();
        assert_eq!(Arc::strong_count(&message), 2);
        drop(QUEUE.recv().unwrap());
        assert_eq!(QUEUE.recv_timeout(10), Err(Error::Timeout));
        assert_eq!(Arc::strong_count(&message), 1);
    });
}

#[test]
fn interrupt_handlers_can_send_and_receive() {
    static QUEUE: Queue<u32, 1> = Queue::new();
    static RECEIVER: Task<256> = Task::new();
    static LOG: Log<u32> = Log::new(vec![]);
    sim::run(10, || {
        sim::interrupt(|| {
            assert_eq!(QUEUE.recv(), Err(Error::InIsr));
            assert_eq!(QUEUE.try_recv(), Err(Error::WouldBlock));
            QUEUE.send(1).unwrap();
            assert_eq!(QUEUE.send(2).unwrap_err().error, Error::InIsr);
            assert_eq!(QUEUE.try_recv(), Ok(1));
        });
        RECEIVER
            .spawn("receiver", 5, || {
                loop {
                    let message = QUEUE.recv().unwrap();
                    LOG.lock().unwrap().push(message);
                }
            })
            .unwrap();
        sim::interrupt(|| {
            QUEUE.try_send(3).unwrap();
            // The task has got the first message, so there is space for another one.
            QUEUE.try_send(4).unwrap();
            assert_eq!(QUEUE.try_send(5).unwrap_err().message, 5);
            assert_eq!(*LOG.lock().unwrap(), []);
        });
        assert_eq!(*LOG.lock().unwrap(), [3, 4]);
    });
}

/// An interrupt handler that calls the kernel wrongly, while the interrupted task is about to
/// wait, must not affect what that task is waiting for.
#[test]
fn refused_calls_do_not_disturb_the_interrupted_task() {
    static QUEUE: Queue<u32, 1> = Queue::new();
    static OTHER: Queue<[u32; 8], 1> = Queue::new();
    static RECEIVER: Task<256> = Task::new();
    sim::run(10, || {
        RECEIVER.spawn("receiver", 5, || assert_eq!(QUEUE.recv(), Ok(7))).unwrap();
        sim::on_unmask(|| {
            assert_eq!(OTHER.recv(), Err(Error::InIsr));
            assert_eq!(OTHER.try_recv(), Err(Error::WouldBlock));
        });
        delay(1).unwrap();
        QUEUE.send(7).unwrap();
        delay(1).unwrap();
    });
}

#[test]
fn waiting_is_refused_where_it_is_impossible() {
    static QUEUE: Queue<u32, 1> = Queue::new();
    sim::run(10, || {
        let lock = sched::lock().unwrap();
        assert_eq!(QUEUE.recv(), Err(Error::SchedulerLocked));
        assert_eq!(QUEUE.send(1), Ok(()));
        assert_eq!(QUEUE.send(2).unwrap_err().error, Error::SchedulerLocked);
        drop(lock);
        sim::with_interrupts_masked(|| {
            assert_eq!(QUEUE.send(2).unwrap_err().error, Error::InCriticalSection);
            assert_eq!(QUEUE.recv(), Ok(1));
        });
        sim::audit(&[task::current().unwrap()]);
    });
}

/// Whatever happens to a waiting task, the others continue to be served.
#[test]
fn waiting_tasks_can_be_suspended_and_deleted() {
    static QUEUE: Queue<u32, 1> = Queue::new();
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static LOG: Log<(usize, u32)> = Log::new(vec![]);
    sim::run(10, || {
        let tasks = [0, 1, 2].map(|i| {
            let task = TASKS[i].spawn("receiver", 5, move || {
                let message = QUEUE.recv().unwrap();
                LOG.lock().unwrap().push((i, message));
            });
            task.unwrap()
        });
        tasks[0].delete().unwrap();
        tasks[1].suspend().unwrap();
        QUEUE.send(1).unwrap();
        QUEUE.send(2).unwrap();
        // The first message belongs to the suspended task.
        assert_eq!(*LOG.lock().unwrap(), [(2, 2)]);
        sim::audit(&tasks);
        tasks[1].resume().unwrap();
        assert_eq!(*LOG.lock().unwrap(), [(2, 2), (1, 1)]);
    });
}

/// Nothing is dropped that has been received already, or never was in the queue.
#[test]
fn messages_are_dropped_once() {
    static QUEUE: Queue<Arc<()>, 3> = Queue::new();
    static WAITS: Task<256> = Task::new();
    let message = Arc::new(());
    let copy = message.clone();
    sim::run(10, move || {
        for _ in 0..5 {
            QUEUE.send(copy.clone()).unwrap();
            QUEUE.send(copy.clone()).unwrap();
            assert_eq!(Arc::strong_count(&copy), 4);
            drop(QUEUE.recv().unwrap());
            assert_eq!(Arc::strong_count(&copy), 3);
            while QUEUE.try_recv().is_ok() {}
            assert_eq!(Arc::strong_count(&copy), 2);
        }
        for _ in 0..3 {
            QUEUE.send(copy.clone()).unwrap();
        }
        // Still waiting when the simulation ends.
        WAITS.spawn("sender", 5, move || QUEUE.send(copy).unwrap()).unwrap();
    });
    assert_eq!(Arc::strong_count(&message), 4);
    sim::run(10, || while QUEUE.try_recv().is_ok() {});
    assert_eq!(Arc::strong_count(&message), 1);
}

#[test]
fn errors_convert_and_print() {
    static QUEUE: Queue<Arc<()>, 1> = Queue::new();
    fn send() -> ucosiii::Result<()> {
        QUEUE.try_send(Arc::new(()))?;
        QUEUE.try_send(Arc::new(()))?;
        Ok(())
    }
    sim::run(10, || {
        assert_eq!(send(), Err(Error::WouldBlock));
        let error = QUEUE.try_send(Arc::new(())).unwrap_err();
        assert_eq!(format!("{error}"), "message not sent: would block");
        assert_eq!(format!("{error:?}"), "SendError { error: WouldBlock, .. }");
    });
}
