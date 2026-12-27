//! The simulation itself, as far as other tests rely on it to notice mistakes.

use std::panic::catch_unwind;

use ucosiii::{
    sim,
    sync::{Mutex, Semaphore},
    task::Task,
    time::{delay, now},
};

/// Returns the message of the panic that `f` causes.
fn panic_message(f: fn()) -> String {
    let payload = catch_unwind(f).unwrap_err();
    match payload.downcast::<String>() {
        Ok(message) => *message,
        Err(payload) => payload.downcast::<&str>().unwrap().to_string(),
    }
}

#[test]
fn panic_of_any_task_is_passed_on() {
    static TASK: Task<256> = Task::new();
    let message = panic_message(|| {
        sim::run(10, || {
            TASK.spawn("t", 5, || panic!("number {}", 42)).unwrap();
        });
    });
    assert_eq!(message, "number 42");
}

#[test]
fn waiting_in_vain_is_an_error() {
    static NEVER: Semaphore = Semaphore::new(0);
    let message = panic_message(|| sim::run(10, || NEVER.wait().unwrap()));
    assert_eq!(message, "all tasks are waiting, and nothing will wake them");
    // This has no consequences for the next simulation.
    sim::run(10, || delay(5).unwrap());
}

#[test]
fn masked_interrupts_cannot_occur() {
    let message = panic_message(|| {
        sim::run(10, || sim::with_interrupts_masked(|| sim::interrupt(|| {})));
    });
    assert_eq!(message, "interrupts are masked");
}

/// Otherwise, they could access the data of the kernel at the same time as a task.
#[test]
fn other_threads_cannot_use_the_kernel() {
    static SEMAPHORE: Semaphore = Semaphore::new(0);
    let calls: [fn(); 5] = [
        || SEMAPHORE.signal().unwrap(),
        || sim::interrupt(|| {}),
        || sim::with_interrupts_masked(|| {}),
        || sim::audit(&[]),
        sim::tick,
    ];
    for call in calls {
        let expected = "the kernel can only be used by the tasks of a simulation";
        assert_eq!(panic_message(call), expected);
    }
    // Neither can threads that a task has started.
    sim::run(10, move || {
        let result = std::thread::spawn(calls[1]).join();
        assert!(result.is_err());
    });
}

#[test]
fn simulations_cannot_be_nested() {
    let message = panic_message(|| sim::run(10, || sim::run(10, || {})));
    assert_eq!(message, "a simulation cannot start another one");
}

/// Whatever the tasks are doing when `main` returns, the next simulation can use the same objects.
#[test]
fn simulations_are_independent() {
    static TASKS: [Task<256>; 4] = [const { Task::new() }; 4];
    static SEMAPHORE: Semaphore = Semaphore::new(0);
    static MUTEX: Mutex<()> = Mutex::new(());
    static PASSED_ON: Mutex<()> = Mutex::new(());
    for _ in 0..3 {
        sim::run(10, || {
            assert_eq!(now(), 0);
            assert_eq!((MUTEX.owner(), PASSED_ON.owner()), (None, None));
            TASKS[0].spawn("waits", 5, || SEMAPHORE.wait()).unwrap();
            TASKS[1]
                .spawn("owns mutex", 5, || {
                    let _guard = MUTEX.lock().unwrap();
                    delay(1000).unwrap();
                })
                .unwrap();
            TASKS[2].spawn("wants mutex", 5, || drop(MUTEX.lock())).unwrap();
            // Becomes the owner without getting to run any more.
            let guard = PASSED_ON.lock().unwrap();
            let heir = TASKS[3].spawn("heir", 15, || drop(PASSED_ON.lock())).unwrap();
            delay(5).unwrap();
            drop(guard);
            assert_eq!(PASSED_ON.owner(), Some(heir));
        });
    }
}
