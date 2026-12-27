//! Mutexes and priority inheritance.

use std::{cell::Cell, mem, sync::Mutex as StdMutex};

use ucosiii::{
    Error, sim,
    sync::{Mutex, ReentrantMutex, Semaphore},
    task::{self, Task, TaskHandle, TaskState},
    time::{delay, now},
};

type Log<T> = StdMutex<Vec<T>>;

/// Computes for the given number of ticks, not counting those during which other tasks run.
fn work(ticks: u32) {
    for _ in 0..ticks {
        sim::tick();
    }
}

fn my_priority() -> u8 {
    task::current().unwrap().priority()
}

#[test]
fn protects_its_data() {
    static DATA: Mutex<Vec<u32>> = Mutex::new(vec![]);
    static OTHER: Task<256> = Task::new();
    sim::run(10, || {
        let mut guard = DATA.lock().unwrap();
        guard.push(1);
        assert_eq!(DATA.owner(), task::current());
        let other = OTHER
            .spawn("other", 5, || {
                assert_eq!(DATA.try_lock().err(), Some(Error::WouldBlock));
                assert_eq!(DATA.lock_timeout(3).err(), Some(Error::Timeout));
                DATA.lock().unwrap().push(2);
            })
            .unwrap();
        delay(5).unwrap();
        guard.push(3);
        assert_eq!(other.state(), TaskState::Waiting);
        drop(guard);
        assert_eq!(DATA.owner(), None);
        assert_eq!(*DATA.lock().unwrap(), [1, 3, 2]);
    });
}

#[test]
fn locking_twice_fails() {
    static DATA: Mutex<()> = Mutex::new(());
    sim::run(10, || {
        let _guard = DATA.lock().unwrap();
        assert_eq!(DATA.lock().err(), Some(Error::AlreadyOwned));
        assert_eq!(DATA.try_lock().err(), Some(Error::AlreadyOwned));
    });
}

#[test]
fn interrupt_handlers_cannot_lock() {
    static DATA: Mutex<()> = Mutex::new(());
    static NESTED: ReentrantMutex<()> = ReentrantMutex::new(());
    sim::run(10, || {
        let _guard = NESTED.lock().unwrap();
        sim::interrupt(|| {
            assert_eq!(DATA.try_lock().err(), Some(Error::InIsr));
            // Would otherwise count as another lock by the interrupted task.
            assert_eq!(NESTED.try_lock().err(), Some(Error::InIsr));
        });
    });
}

#[test]
fn reentrant_mutex_nests() {
    static DATA: ReentrantMutex<Cell<u32>> = ReentrantMutex::new(Cell::new(0));
    static OTHER: Task<256> = Task::new();
    sim::run(10, || {
        let outer = DATA.lock().unwrap();
        let inner = DATA.lock().unwrap();
        assert_eq!(DATA.owner(), task::current());
        OTHER
            .spawn("other", 5, || {
                let data = DATA.lock().unwrap();
                data.set(data.get() * 10);
            })
            .unwrap();
        inner.set(1);
        drop(inner);
        outer.set(outer.get() + 1);
        drop(outer);
        assert_eq!(DATA.lock().unwrap().get(), 20);
    });
}

#[test]
fn reentrant_mutex_limits_its_depth() {
    static DATA: ReentrantMutex<()> = ReentrantMutex::new(());
    sim::run(10, || {
        let mut guards: Vec<_> = (0..255).map(|_| DATA.lock().unwrap()).collect();
        assert_eq!(DATA.lock().err(), Some(Error::Overflow));
        guards.pop();
        guards.push(DATA.lock().unwrap());
        drop(guards);
        assert_eq!(DATA.owner(), None);
    });
}

/// The scenario that priority inheritance exists for: a task of medium priority must not get to
/// delay an urgent one just because that one waits for a less urgent one.
#[test]
fn medium_task_does_not_delay_urgent_one() {
    static DATA: Mutex<()> = Mutex::new(());
    static LOW: Task<256> = Task::new();
    static MEDIUM: Task<256> = Task::new();
    sim::run(5, || {
        LOW.spawn("low", 15, || {
            let _guard = DATA.lock().unwrap();
            work(20);
            assert_eq!(my_priority(), 5);
        })
        .unwrap();
        delay(5).unwrap();
        MEDIUM.spawn("medium", 10, || work(1000)).unwrap();
        delay(5).unwrap();
        // LOW has worked for 5 ticks and MEDIUM for as many.
        let _guard = DATA.lock().unwrap();
        assert_eq!(now(), 25);
    });
}

/// Releasing one of several mutexes gives up only what was inherited through that one, no matter
/// in which order they are released.
#[test]
fn inheritance_is_tracked_per_mutex() {
    static MUTEXES: [Mutex<()>; 3] = [const { Mutex::new(()) }; 3];
    static WAITERS: [Task<256>; 2] = [const { Task::new() }; 2];
    sim::run(20, || {
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let mut guards = MUTEXES.each_ref().map(|mutex| Some(mutex.lock().unwrap()));
            // Nobody waits for the last one.
            let mut inherited = [5, 3, 20];
            for (i, task) in WAITERS.iter().enumerate() {
                task.spawn("waits", inherited[i], move || drop(MUTEXES[i].lock())).unwrap();
            }
            for i in order {
                assert_eq!(Some(my_priority()), inherited.into_iter().min());
                drop(guards[i].take());
                inherited[i] = 20;
            }
            assert_eq!(my_priority(), 20);
            assert!(MUTEXES.iter().all(|mutex| mutex.owner().is_none()));
        }
    });
}

#[test]
fn inheritance_follows_chains() {
    static A: Mutex<()> = Mutex::new(());
    static B: Mutex<()> = Mutex::new(());
    static MIDDLE: Task<256> = Task::new();
    static URGENT: Task<256> = Task::new();
    sim::run(20, || {
        let a = A.lock().unwrap();
        let middle = MIDDLE
            .spawn("middle", 10, || {
                let _b = B.lock().unwrap();
                let _a = A.lock().unwrap();
            })
            .unwrap();
        assert_eq!(my_priority(), 10);
        // Waits for MIDDLE, which waits for this task.
        let urgent = URGENT.spawn("urgent", 5, || drop(B.lock_timeout(7))).unwrap();
        assert_eq!((my_priority(), middle.priority()), (5, 5));
        sim::audit(&[task::current().unwrap(), middle, urgent]);

        // URGENT gives up, so nobody is entitled to its priority any more.
        work(7);
        assert_eq!((my_priority(), middle.priority()), (10, 10));
        sim::audit(&[task::current().unwrap(), middle, urgent]);
        drop(a);
        assert_eq!(my_priority(), 20);
    });
}

/// A waiting task that inherits a priority has to move up in the queue it is in.
#[test]
fn inheriting_task_moves_up_in_wait_queue() {
    static A: Mutex<()> = Mutex::new(());
    static SEM: Semaphore = Semaphore::new(0);
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static ORDER: Log<&str> = Log::new(vec![]);
    sim::run(30, || {
        TASKS[0]
            .spawn("owner", 20, || {
                let _guard = A.lock().unwrap();
                SEM.wait().unwrap();
                ORDER.lock().unwrap().push("owner");
            })
            .unwrap();
        TASKS[1]
            .spawn("other", 10, || {
                SEM.wait().unwrap();
                ORDER.lock().unwrap().push("other");
            })
            .unwrap();
        TASKS[2].spawn("urgent", 5, || drop(A.lock())).unwrap();
        SEM.signal().unwrap();
        SEM.signal().unwrap();
        assert_eq!(*ORDER.lock().unwrap(), ["owner", "other"]);
    });
}

/// A task that inherits a priority queues up behind the ready tasks of that priority. When it
/// returns to its own, it continues before its peers, as it did not give up the CPU voluntarily.
#[test]
fn inheriting_task_has_its_place_in_ready_queue() {
    static DATA: Mutex<()> = Mutex::new(());
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static ORDER: Log<&str> = Log::new(vec![]);
    sim::run(5, || {
        TASKS[0]
            .spawn("owner", 15, || {
                let guard = DATA.lock().unwrap();
                delay(1).unwrap();
                work(2);
                ORDER.lock().unwrap().push("owner unlocks");
                drop(guard);
                ORDER.lock().unwrap().push("owner continues");
            })
            .unwrap();
        delay(2).unwrap();
        TASKS[1].spawn("peer", 15, || ORDER.lock().unwrap().push("peer")).unwrap();
        TASKS[2].spawn("urgent", 5, || ORDER.lock().unwrap().push("urgent")).unwrap();
        drop(DATA.lock().unwrap());
        ORDER.lock().unwrap().push("main");
        delay(10).unwrap();
        let expected = ["urgent", "owner unlocks", "main", "owner continues", "peer"];
        assert_eq!(*ORDER.lock().unwrap(), expected);
    });
}

/// Tasks that wait for each other's mutexes must not send the kernel into an endless loop.
#[test]
fn survives_deadlock() {
    static A: Mutex<()> = Mutex::new(());
    static B: Mutex<()> = Mutex::new(());
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    sim::run(20, || {
        let first = TASKS[0]
            .spawn("first", 10, || {
                let _a = A.lock().unwrap();
                delay(1).unwrap();
                assert_eq!(B.lock_timeout(50).err(), Some(Error::Timeout));
            })
            .unwrap();
        let second = TASKS[1]
            .spawn("second", 11, || {
                let _b = B.lock().unwrap();
                delay(1).unwrap();
                let _a = A.lock().unwrap();
                assert_eq!(now(), 51);
            })
            .unwrap();
        delay(5).unwrap();
        let third = TASKS[2].spawn("third", 5, || drop(A.lock_timeout(10))).unwrap();
        assert_eq!((first.priority(), second.priority()), (5, 5));
        sim::audit(&[first, second, third]);
        delay(100).unwrap();
        for task in [first, second, third] {
            assert_eq!(task.state(), TaskState::Dormant);
        }
    });
}

#[test]
fn owner_cannot_be_deleted() {
    static DATA: Mutex<u32> = Mutex::new(0);
    static OWNER: Task<256> = Task::new();
    sim::run(10, || {
        let owner = OWNER
            .spawn("owner", 5, || {
                *DATA.lock().unwrap() += 1;
                let _guard = DATA.lock().unwrap();
                delay(10).unwrap();
            })
            .unwrap();
        assert_eq!(owner.delete(), Err(Error::OwnsMutex));
        delay(20).unwrap();
        assert_eq!(*DATA.lock().unwrap(), 1);
    });
}

/// As with the standard library, a guard that is leaked leaves the mutex locked for good. Its
/// storage must not be given to another task, which would then own the mutex.
#[test]
fn leaked_guard_outlives_its_task() {
    static DATA: Mutex<()> = Mutex::new(());
    static LEAKS: Task<256> = Task::new();
    sim::run(10, || {
        let leaks = LEAKS.spawn("leaks", 5, || mem::forget(DATA.lock())).unwrap();
        assert_eq!(leaks.state(), TaskState::Dormant);
        assert_eq!(DATA.owner(), Some(leaks));
        assert_eq!(DATA.lock_timeout(5).err(), Some(Error::Timeout));
        assert_eq!(LEAKS.spawn("again", 5, || {}).err(), Some(Error::InUse));
        sim::audit(&[leaks, task::current().unwrap()]);
    });
}

/// A mutex passed on to a suspended task stays with it until it resumes.
#[test]
fn suspended_task_can_receive_mutex() {
    static DATA: Mutex<u32> = Mutex::new(0);
    static WAITER: Task<256> = Task::new();
    sim::run(10, || {
        let guard = DATA.lock().unwrap();
        let waiter: TaskHandle = WAITER.spawn("waiter", 5, || *DATA.lock().unwrap() = 7).unwrap();
        waiter.suspend().unwrap();
        drop(guard);
        assert_eq!(DATA.owner(), Some(waiter));
        assert_eq!(waiter.state(), TaskState::Suspended);
        sim::audit(&[waiter, task::current().unwrap()]);
        waiter.resume().unwrap();
        assert_eq!(*DATA.lock().unwrap(), 7);
    });
}

/// When the priority of a task changes, so does what others have inherited from it, but not what it
/// has inherited itself.
#[test]
fn changes_of_priority_are_inherited() {
    static DATA: [Mutex<()>; 2] = [const { Mutex::new(()) }; 2];
    static RELEASE: Semaphore = Semaphore::new(0);
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static ENDED: StdMutex<Vec<(&str, u8)>> = StdMutex::new(vec![]);
    fn end(name: &'static str) {
        ENDED.lock().unwrap().push((name, my_priority()));
    }
    sim::run(1, || {
        // Each of them waits for the previous one.
        let low = TASKS[0].spawn("low", 15, || {
            let guard = DATA[0].lock().unwrap();
            RELEASE.wait().unwrap();
            drop(guard);
            end("low");
        });
        delay(1).unwrap();
        let middle = TASKS[1].spawn("middle", 12, || {
            let guard = DATA[1].lock().unwrap();
            drop(DATA[0].lock().unwrap());
            drop(guard);
            end("middle");
        });
        delay(1).unwrap();
        let high = TASKS[2].spawn("high", 8, || {
            drop(DATA[1].lock().unwrap());
            end("high");
        });
        delay(1).unwrap();

        let tasks = [low, middle, high].map(Result::unwrap);
        let [low, middle, high] = tasks;
        let priorities = move || {
            sim::audit(&tasks);
            tasks.map(|task| task.priority())
        };
        assert_eq!(priorities(), [8, 8, 8]);
        assert_eq!(high.set_priority(6), Ok(8));
        assert_eq!(priorities(), [6, 6, 6]);
        assert_eq!(high.set_priority(13), Ok(6));
        assert_eq!(priorities(), [12, 12, 13]);
        assert_eq!(middle.set_priority(14), Ok(12));
        assert_eq!(priorities(), [13, 13, 13]);
        assert_eq!(low.set_priority(3), Ok(15));
        assert_eq!(priorities(), [3, 13, 13]);
        assert_eq!(low.set_priority(16), Ok(3));
        assert_eq!(priorities(), [13, 13, 13]);
        RELEASE.signal().unwrap();
        delay(1).unwrap();
        assert_eq!(*ENDED.lock().unwrap(), [("high", 13), ("middle", 14), ("low", 16)]);
    });
}
