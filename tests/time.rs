//! Delays, the tick counter and time conversion.

use std::sync::Mutex as StdMutex;

use ucosiii::{
    Error, sim,
    task::Task,
    time::{self, Ticks, delay, hmsm, ms, now, secs},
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
