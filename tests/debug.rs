//! What the objects look like when they are printed.

use ucosiii::{
    pool::Pool,
    sched, sim,
    sync::{EventFlags, Mutex, Queue, ReentrantMutex, Semaphore},
    task::{self, Task},
    timer::Timer,
};

#[test]
fn objects_can_be_printed() {
    static SEMAPHORE: Semaphore = Semaphore::new(3);
    static MUTEX: Mutex<u8> = Mutex::new(7);
    static REENTRANT: ReentrantMutex<u8> = ReentrantMutex::new(8);
    static QUEUE: Queue<u8, 4> = Queue::new();
    static FLAGS: EventFlags = EventFlags::new(0b101);
    static POOL: Pool<u8, 2> = Pool::new([5; 2]);
    static TIMER: Timer = Timer::new(|| {});
    static TASK: Task<256> = Task::new();

    macro_rules! assert_prints {
        ($($value:expr => $expected:expr),* $(,)?) => {
            $(assert_eq!(format!("{:?}", $value), $expected);)*
        };
    }
    sim::run(10, || {
        assert_prints! {
            MUTEX => "Mutex { owner: None, .. }",
            TIMER => "Timer { remaining: None, .. }",
        }
        let mutex = MUTEX.lock().unwrap();
        let reentrant = REENTRANT.lock().unwrap();
        let pooled = POOL.get().unwrap();
        QUEUE.send(1).unwrap();
        TIMER.start_once(20);
        assert_prints! {
            SEMAPHORE => "Semaphore { count: 3, .. }",
            MUTEX => r#"Mutex { owner: Some(TaskHandle("main")), .. }"#,
            REENTRANT => r#"ReentrantMutex { owner: Some(TaskHandle("main")), .. }"#,
            QUEUE => "Queue { len: 1, capacity: 4, .. }",
            QUEUE.try_send(1) => "Ok(())",
            FLAGS => "EventFlags { flags: 0b101, .. }",
            POOL => "Pool { available: 1, capacity: 2, .. }",
            TIMER => "Timer { remaining: Some(20), .. }",
            TASK => "Task { stack_words: 256, .. }",
            task::current() => r#"Some(TaskHandle("main"))"#,
            // These look like the data that they give access to.
            (&mutex, &reentrant, &pooled) => "(7, 8, 5)",
        }
        assert_eq!(format!("{mutex} {reentrant} {pooled}"), "7 8 5");
        assert!(format!("{:?}", sched::lock().unwrap()).starts_with("SchedulerLock"));

        while QUEUE.try_send(1).is_ok() {}
        assert_eq!((QUEUE.len(), QUEUE.capacity(), QUEUE.is_full()), (4, 4, true));
        assert_prints!(QUEUE.try_send(1) => "Err(SendError { error: WouldBlock, .. })");
        QUEUE.recv().unwrap();
        assert!(!QUEUE.is_full() && !QUEUE.is_empty());
        assert_eq!((POOL.available(), POOL.capacity()), (1, 2));
    });
}
