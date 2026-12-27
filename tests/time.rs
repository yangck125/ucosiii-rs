//! Delays, the tick counter and time conversion.

use std::sync::Mutex as StdMutex;

use ucosiii::{
    Error, sim,
    sync::Semaphore,
    task::{self, Task, TaskState},
    time::{self, Ticks, delay, delay_until, hmsm, ms, now, secs},
};

type Log<T> = StdMutex<Vec<T>>;

#[test]
fn delays_are_exact() {
    sim::run(10, || {
        delay(0).unwrap();
        assert_eq!(now(), 0);
        // Around multiples of 16, where the wheel of the first version had its edges.
        for ticks in [1, 2, 15, 16, 17, 31, 32, 33, 100] {
            let before = now();
            delay(ticks).unwrap();
            assert_eq!(now() - before, ticks);
        }
    });
}

#[test]
fn delays_end_in_order_of_deadline() {
    static TASKS: [Task<256>; 5] = [const { Task::new() }; 5];
    static LOG: Log<(Ticks, usize)> = Log::new(vec![]);
    sim::run(0, || {
        for (i, ticks) in [30, 10, 20, 10, 40].into_iter().enumerate() {
            TASKS[i]
                .spawn("sleeper", 10, move || {
                    delay(ticks).unwrap();
                    LOG.lock().unwrap().push((now(), i));
                })
                .unwrap();
        }
        delay(100).unwrap();
        assert_eq!(*LOG.lock().unwrap(), [(10, 1), (10, 3), (20, 2), (30, 0), (40, 4)]);
    });
}

#[test]
fn delays_work_across_counter_overflow() {
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static LOG: Log<(Ticks, usize)> = Log::new(vec![]);
    sim::run_from(u32::MAX - 5, 0, || {
        for (i, ticks) in [20, 3, 8].into_iter().enumerate() {
            TASKS[i]
                .spawn("sleeper", 10, move || {
                    delay(ticks).unwrap();
                    LOG.lock().unwrap().push((now(), i));
                })
                .unwrap();
        }
        delay(50).unwrap();
        assert_eq!(*LOG.lock().unwrap(), [(u32::MAX - 2, 1), (2, 2), (14, 0)]);
    });
}

/// The longest possible delay must not be mistaken for one that is already over.
#[test]
fn longest_delay_sorts_last() {
    static TASKS: [Task<256>; 2] = [const { Task::new() }; 2];
    sim::run(0, || {
        delay(10).unwrap();
        let long = TASKS[0].spawn("long", 10, || delay(u32::MAX)).unwrap();
        let short = TASKS[1].spawn("short", 10, || delay(5)).unwrap();
        delay(10).unwrap();
        sim::audit(&[long, short]);
        assert_eq!(short.cancel_delay(), Err(Error::NotDelayed));
        assert_eq!(long.cancel_delay(), Ok(()));
    });
}

#[test]
fn cancelled_delay_ends_at_once() {
    static SLEEPER: Task<256> = Task::new();
    static WOKEN: Log<Ticks> = Log::new(vec![]);
    sim::run(10, || {
        let sleeper = SLEEPER
            .spawn("sleeper", 5, || {
                delay(20).unwrap();
                WOKEN.lock().unwrap().push(now());
                // Would be cut short by the old timer if that was still there.
                delay(20).unwrap();
                WOKEN.lock().unwrap().push(now());
            })
            .unwrap();
        delay(7).unwrap();
        sleeper.cancel_delay().unwrap();
        delay(100).unwrap();
        assert_eq!(*WOKEN.lock().unwrap(), [7, 27]);
    });
}

/// The time that a task needs for its work does not add to the period.
#[test]
fn periodic_task_does_not_drift() {
    for first_tick in [0, u32::MAX - 45] {
        sim::run_from(first_tick, 10, move || {
            let mut next = now();
            let rounds = [0, 3, 9, 10, 25, 0, 0, 1].map(|work| {
                next = next.wrapping_add(10);
                delay_until(next).unwrap();
                let begin = now().wrapping_sub(first_tick);
                (0..work).for_each(|_| sim::tick());
                begin
            });
            // Makes up for the two that it has missed while the fifth one took so long.
            assert_eq!(rounds, [10, 20, 30, 40, 50, 75, 75, 80]);
        });
    }
}

/// As the tick counter wraps around, one half of all deadlines is in the past, the other ahead.
#[test]
fn deadline_can_be_in_the_past() {
    static SLEEPER: Task<256> = Task::new();
    const FURTHEST: Ticks = Ticks::MAX / 2;
    for first_tick in [0, FURTHEST, u32::MAX] {
        sim::run_from(first_tick, 10, move || {
            for ago in [0, 1, FURTHEST, FURTHEST + 1] {
                delay_until(first_tick.wrapping_sub(ago)).unwrap();
                assert_eq!(now(), first_tick);
            }
            let deadline = first_tick.wrapping_add(FURTHEST);
            let sleeper = SLEEPER.spawn("sleeper", 5, move || delay_until(deadline)).unwrap();
            assert_eq!(sleeper.state(), TaskState::Delayed);
            assert_eq!(time::until_next_timeout(), Some(FURTHEST));
            sleeper.cancel_delay().unwrap();
            assert_eq!(sleeper.state(), TaskState::Dormant);
        });
    }
}

#[test]
fn sleeping_is_refused_where_it_is_impossible() {
    sim::run(10, || {
        sim::interrupt(|| {
            assert_eq!(delay(1), Err(Error::InIsr));
            assert_eq!(delay_until(now() + 1), Err(Error::InIsr));
            // These do not have to wait.
            assert_eq!(delay(0), Ok(()));
            assert_eq!(delay_until(now()), Ok(()));
        });
        sim::with_interrupts_masked(|| {
            assert_eq!(delay(1), Err(Error::InCriticalSection));
            assert_eq!(delay_until(now() + 1), Err(Error::InCriticalSection));
        });
        assert_eq!(now(), 0);
    });
}

/// For applications that bring their own source of ticks.
#[test]
fn tick_can_be_called_from_anywhere() {
    static URGENT: Task<256> = Task::new();
    static WOKEN: Log<Ticks> = Log::new(vec![]);
    sim::run(10, || {
        URGENT
            .spawn("urgent", 5, || {
                for _ in 0..2 {
                    delay(1).unwrap();
                    WOKEN.lock().unwrap().push(now());
                }
            })
            .unwrap();
        time::tick();
        assert_eq!(*WOKEN.lock().unwrap(), [1]);
        sim::interrupt(time::tick);
        assert_eq!(*WOKEN.lock().unwrap(), [1, 2]);
    });
}

/// For applications that turn the ticks off while nothing happens.
#[test]
fn time_can_advance_by_several_ticks() {
    static TASKS: [Task<256>; 4] = [const { Task::new() }; 4];
    static LOG: Log<(Ticks, usize)> = Log::new(vec![]);
    static NEVER: Semaphore = Semaphore::new(0);
    for first_tick in [0, u32::MAX - 20] {
        sim::run_from(first_tick, 10, move || {
            LOG.lock().unwrap().clear();
            assert_eq!(time::until_next_timeout(), None);
            for (i, ticks) in [30, 10, 20].into_iter().enumerate() {
                TASKS[i]
                    .spawn("sleeper", 5, move || {
                        delay(ticks).unwrap();
                        LOG.lock().unwrap().push((now().wrapping_sub(first_tick), i));
                    })
                    .unwrap();
            }
            TASKS[3].spawn("waits forever", 5, || NEVER.wait()).unwrap();
            assert_eq!(time::until_next_timeout(), Some(10));
            sim::interrupt(|| time::advance(9));
            assert_eq!(time::until_next_timeout(), Some(1));
            assert_eq!(*LOG.lock().unwrap(), []);

            // If the processor sleeps for too long, several timeouts expire at once.
            time::advance(16);
            assert_eq!(*LOG.lock().unwrap(), [(25, 1), (25, 2)]);
            assert_eq!(time::until_next_timeout(), Some(5));
            // The time has changed, but nobody has dealt with that yet.
            sim::with_interrupts_masked(|| {
                time::advance(5);
                assert_eq!(time::until_next_timeout(), None);
                assert_eq!(LOG.lock().unwrap().len(), 2);
            });
            assert_eq!(*LOG.lock().unwrap(), [(25, 1), (25, 2), (30, 0)]);
        });
    }
}

#[test]
fn no_ticks_are_no_progress() {
    static OTHER: Task<256> = Task::new();
    static RAN: Log<Ticks> = Log::new(vec![]);
    sim::run(10, || {
        let me = task::current().unwrap();
        me.set_time_slice(1);
        OTHER.spawn("other", 10, || RAN.lock().unwrap().push(now())).unwrap();
        // It is not the turn of the other task before a tick has passed.
        time::advance(0);
        assert_eq!(*RAN.lock().unwrap(), []);
        time::advance(3);
        assert_eq!(*RAN.lock().unwrap(), [3]);
    });
}

#[test]
fn converts_to_ticks() {
    use ucosiii::config::TICK_HZ;
    assert_eq!(secs(3), 3 * TICK_HZ);
    assert_eq!(ms(0), 0);
    assert_eq!(ms(1), TICK_HZ.div_ceil(1000));
    assert_eq!(hmsm(0, 0, 1, 500), ms(1500));
    assert_eq!(hmsm(1, 2, 3, 4), secs(3723) + ms(4));
    // Overflowed 32 bits in the first version.
    assert_eq!(hmsm(2, 0, 0, 0), 7200 * TICK_HZ);
    assert_eq!(hmsm(u32::MAX, u32::MAX, u32::MAX, u32::MAX), u32::MAX);
}
