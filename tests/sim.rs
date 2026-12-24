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
}

#[test]
fn other_threads_cannot_use_the_kernel() {
    static SEMAPHORE: Semaphore = Semaphore::new(0);
    let message = panic_message(|| SEMAPHORE.signal().unwrap());
    assert_eq!(message, "the kernel can only be used by the tasks of a simulation");
}

/// Whatever the tasks are doing when `main` returns, the next simulation can use the same objects.
#[test]
fn simulations_are_independent() {
    static TASKS: [Task<256>; 3] = [const { Task::new() }; 3];
    static SEMAPHORE: Semaphore = Semaphore::new(0);
    static MUTEX: Mutex<()> = Mutex::new(());
    for _ in 0..3 {
        sim::run(10, || {
            assert_eq!(now(), 0);
            assert_eq!(MUTEX.owner(), None);
            TASKS[0].spawn("waits", 5, || SEMAPHORE.wait()).unwrap();
            TASKS[1]
                .spawn("owns mutex", 5, || {
                    let _guard = MUTEX.lock().unwrap();
                    delay(1000).unwrap();
                })
                .unwrap();
            TASKS[2].spawn("wants mutex", 5, || drop(MUTEX.lock())).unwrap();
            delay(5).unwrap();
        });
    }
}
