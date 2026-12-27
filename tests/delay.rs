//! The delays for drivers that are based on `embedded-hal`.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use embedded_hal::delay::DelayNs;
use ucosiii::{
    Error,
    config::TICK_HZ,
    sim,
    sync::Semaphore,
    task::{self, Task},
    time::{Delay, delay, now},
};

/// How many ticks begin in this time, at least.
fn ticks(microseconds: u64) -> u32 {
    (microseconds * u64::from(TICK_HZ)).div_ceil(1_000_000) as u32
}

#[test]
fn delays_are_long_enough() {
    sim::run(10, || {
        // The first tick can be about to happen already, so there must be another one.
        let start = now();
        Delay.delay_ms(500);
        assert_eq!(now() - start, ticks(500_000) + 1);

        let start = now();
        Delay.delay_us(1_234_567);
        assert_eq!(now() - start, ticks(1_234_567) + 1);

        let start = now();
        Delay.delay_ns(1_000_000_000);
        assert_eq!(now() - start, TICK_HZ + 1);
    });
}

/// These keep the processor busy, which takes no time in the simulation.
#[test]
fn delays_of_less_than_a_tick_do_not_wait() {
    sim::run(10, || {
        let tick_ns = 1_000_000_000 / TICK_HZ;
        for ns in [0, 1, tick_ns / 2, tick_ns - 1] {
            Delay.delay_ns(ns);
        }
        Delay.delay_us(0);
        Delay.delay_ms(0);
        assert_eq!(now(), 0);
        if 1_000_000_000 % TICK_HZ == 0 {
            Delay.delay_ns(tick_ns);
            assert_eq!(now(), 2);
        }
    });
}

#[test]
fn others_run_during_a_delay() {
    static OTHER: Task<256> = Task::new();
    static ROUNDS: AtomicU32 = AtomicU32::new(0);
    sim::run(10, || {
        OTHER
            .spawn("other", 15, || {
                loop {
                    ROUNDS.fetch_add(1, Relaxed);
                    delay(1).unwrap();
                }
            })
            .unwrap();
        Delay.delay_ms(1000);
        assert_eq!(ROUNDS.load(Relaxed), TICK_HZ + 1);
    });
}

/// It could be the time that a device needs to be ready.
#[test]
fn delays_cannot_be_cut_short() {
    static NEVER: Semaphore = Semaphore::new(0);
    static DRIVER: Task<256> = Task::new();
    static ENDED: AtomicU32 = AtomicU32::new(0);
    sim::run(10, || {
        let driver = DRIVER
            .spawn("driver", 5, || {
                Delay.delay_ms(1000);
                ENDED.store(now(), Relaxed);
                // This is what the cancellation affects instead.
                assert_eq!(NEVER.wait(), Err(Error::Cancelled));
                Delay.delay_ms(1000);
                assert_eq!(NEVER.wait_timeout(5), Err(Error::Timeout));
            })
            .unwrap();
        delay(3).unwrap();
        driver.cancel_wait().unwrap();
        delay(3).unwrap();
        driver.cancel_delay().unwrap();
        delay(3).unwrap();
        driver.cancel_wait().unwrap();
        delay(3 * TICK_HZ).unwrap();
        assert_eq!(ENDED.load(Relaxed), TICK_HZ + 1);
        assert_eq!(driver.cancel_wait(), Err(Error::NotActive));
    });
}

#[test]
fn delays_work_where_waiting_is_impossible() {
    sim::run(10, || {
        sim::interrupt(|| Delay.delay_ms(1000));
        sim::with_interrupts_masked(|| Delay.delay_ms(1000));
        let _lock = ucosiii::sched::lock().unwrap();
        Delay.delay_ms(1000);
        assert_eq!(now(), 0);
        assert!(task::current().is_some());
    });
}
