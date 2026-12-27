//! Random operations on shared objects, with interrupts at random points inside the kernel.
//!
//! After every one of these interrupts, the internal data of the kernel is checked. The tasks
//! check what they can see from the outside: mutual exclusion, that no signal or message is lost
//! or taken twice, that nobody waits for something that has happened already, that neither
//! timeouts nor timers are early, and that no wait fails for no reason.
//!
//! Every run is determined by a seed, which is part of the output if the test fails. Set
//! `STRESS_SEEDS` to a range such as `0..1000` for more runs.

use std::{
    future::{Future, poll_fn},
    mem,
    sync::{
        Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    task::{Poll, Waker},
};

use ucosiii::{
    Error,
    pool::{Pool, Pooled},
    sched, sim,
    sync::{EventFlags, Mutex, MutexGuard, Queue, ReentrantMutex, Semaphore, Until},
    task::{self, Task, TaskHandle, TaskState},
    time::{self, Ticks, delay, delay_until, now},
    timer::{self, Timer},
};

const WORKERS: usize = 6;
static WORKER_TASKS: [Task<256>; WORKERS] = [const { Task::new() }; WORKERS];
/// These get deleted while they are doing something.
static VICTIM_TASKS: [Task<256>; 8] = [const { Task::new() }; 8];
static TIMER_TASKS: [Task<256>; 2] = [const { Task::new() }; 2];

static SEMAPHORES: [Semaphore; 2] = [const { Semaphore::new(0) }; 2];
/// How often each semaphore was signalled minus how often it was taken.
static BALANCE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// The data is the number of the worker that is using it, or `NOBODY`.
static MUTEXES: [Mutex<usize>; 3] = [const { Mutex::new(NOBODY) }; 3];
const NOBODY: usize = usize::MAX;
static REENTRANT: ReentrantMutex<AtomicU32> = ReentrantMutex::new(AtomicU32::new(0));

/// From everybody to the main task: who has sent the message, and how many that one sent before.
static ORDERED: Queue<(usize, u32), 3> = Queue::new();
static SENT: [AtomicU32; WORKERS + 1] = [const { AtomicU32::new(0) }; WORKERS + 1];
/// The number of the interrupt handler as a sender.
const HANDLER: usize = WORKERS;

/// As with the mutexes, the data is the number of the user.
static POOL: Pool<usize, 3> = Pool::new([NOBODY; 3]);
/// Values on their way from one user to the next.
static PASSED_ON: Queue<Pooled<usize>, 2> = Queue::new();
const IN_QUEUE: usize = NOBODY - 1;

static FLAGS: EventFlags = EventFlags::new(0);
/// Which flags each worker is waiting for, if that is what it is doing.
static CONDITIONS: [StdMutex<Option<Until>>; WORKERS] = [const { StdMutex::new(None) }; WORKERS];

/// How often each worker was signalled since it was spawned, minus how often it has waited for that.
static SIGNALS: [AtomicU32; WORKERS] = [const { AtomicU32::new(0) }; WORKERS];

/// Something that a worker waits for with a future.
struct Event {
    happened: AtomicBool,
    waker: StdMutex<Option<Waker>>,
    /// Whether the worker is waiting for it at the moment, if it is waiting at all.
    awaited: AtomicBool,
}
static EVENTS: [Event; WORKERS] = [const {
    Event {
        happened: AtomicBool::new(false),
        waker: StdMutex::new(None),
        awaited: AtomicBool::new(false),
    }
}; WORKERS];

static ONE_SHOT: Timer = Timer::new(|| _ = CALLS.fetch_add(1, Relaxed));
static CALLS: AtomicU32 = AtomicU32::new(0);
/// How often the timer was started minus how often it was stopped in time.
static EXPECTED_CALLS: AtomicU32 = AtomicU32::new(0);

static PERIODIC: Timer = Timer::new(|| {
    let periods = PERIODS.fetch_add(1, Relaxed);
    let due = FIRST_PERIOD.load(Relaxed).wrapping_add(periods * PERIOD);
    assert!(now().wrapping_sub(due) < 1 << 31, "the timer is early");
});
const PERIOD: Ticks = 7;
static FIRST_PERIOD: AtomicU32 = AtomicU32::new(0);
static PERIODS: AtomicU32 = AtomicU32::new(0);

// For the victims, which must never get anything, as it could get lost when they are deleted.
static FULL: Queue<u32, 1> = Queue::new();
static EMPTY: Pool<u32, 1> = Pool::new([0]);
const NEVER: Until = Until::any(1 << 31);

/// How often a wait was cancelled minus how often a task has noticed. That can be less often, as a
/// task which is not waiting only remembers one.
static CANCELLED: AtomicU32 = AtomicU32::new(0);

/// Tells the workers to finish.
static STOP: AtomicBool = AtomicBool::new(false);

/// xorshift
struct Random(u32);

impl Random {
    fn new(seed: u32) -> Self {
        Random(seed.wrapping_mul(0x9E37_79B9) | 1)
    }

    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as usize % limit
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

impl Event {
    fn trigger(&self) {
        self.happened.store(true, Relaxed);
        let waker = self.waker.lock().unwrap().clone();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn wait(&self) -> impl Future<Output = ()> {
        poll_fn(|context| {
            *self.waker.lock().unwrap() = Some(context.waker().clone());
            if self.happened.swap(false, Relaxed) { Poll::Ready(()) } else { Poll::Pending }
        })
    }
}

// ---- What both tasks and interrupt handlers do ----

fn signal(i: usize) {
    BALANCE[i].fetch_add(1, Relaxed);
    SEMAPHORES[i].signal().unwrap();
}

fn change_flags(random: &mut Random) {
    let mask = random.below(16) as u32;
    if random.below(2) == 0 { FLAGS.set(mask) } else { FLAGS.clear(mask) }
}

fn use_timer(random: &mut Random) {
    let restart = random.below(3) != 0;
    // Nobody else may use the timer in between.
    sim::with_interrupts_masked(|| {
        if ONE_SHOT.stop() {
            EXPECTED_CALLS.fetch_sub(1, Relaxed);
        }
        if restart {
            ONE_SHOT.start_once(random.below(10) as u32);
            EXPECTED_CALLS.fetch_add(1, Relaxed);
        }
    });
}

fn use_pooled(user: usize, mut value: Pooled<usize>, random: &mut Random, work: fn(&mut Random)) {
    assert_eq!(*value, NOBODY);
    *value = user;
    work(random);
    assert_eq!(*value, user, "somebody else has used the value");
    *value = IN_QUEUE;
    // Fails if the queue is full. Then the value has to come back.
    let start = now();
    let ticks = if user == HANDLER { 0 } else { random.below(4) as u32 };
    if let Err(error) = PASSED_ON.send_timeout(value, ticks) {
        check_failure(error.error, start, ticks);
        let mut value = error.message;
        assert_eq!(*value, IN_QUEUE);
        *value = NOBODY;
    }
}

fn return_to_pool(mut value: Pooled<usize>) {
    assert_eq!(*value, IN_QUEUE);
    *value = NOBODY;
}

// ---- What all tasks other than the main task do ----

/// Checks that a wait which began at `start` did not time out early, and that a call without a
/// timeout did not wait. A timeout can be noticed late, as the task may not get to run.
fn check_failure(error: Error, start: Ticks, ticks: Ticks) {
    match error {
        Error::Timeout => {
            let elapsed = now().wrapping_sub(start);
            assert!(ticks > 0 && elapsed >= ticks, "{elapsed} instead of {ticks}");
        }
        Error::Cancelled => {
            assert!(ticks > 0, "a call that cannot wait was cancelled");
            let expected = CANCELLED.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1));
            assert!(expected.is_ok(), "nobody has cancelled the wait");
        }
        error => assert_eq!((error, ticks), (Error::WouldBlock, 0)),
    }
}

/// A delay that may get cancelled.
fn pause(ticks: Ticks) {
    let start = now();
    let result = match ticks % 2 {
        0 => delay(ticks),
        // Interrupts may let time pass before this call, so the deadline can be over.
        _ => delay_until(start.wrapping_add(ticks)),
    };
    if let Err(error) = result {
        assert_eq!(error, Error::Cancelled);
        check_failure(error, start, ticks);
    }
}

fn run_timers() {
    loop {
        let error = timer::run().unwrap_err();
        assert_eq!(error, Error::Cancelled);
        check_failure(error, now(), Ticks::MAX);
    }
}

// ---- Workers ----

fn work(id: usize, mut random: Random) {
    let me = task::current().unwrap();
    while !STOP.load(Relaxed) {
        assert_eq!(task::current(), Some(me), "the wrong task is running");
        let start = now();
        let ticks = random.below(6) as u32;
        match random.below(23) {
            0 => pause(ticks),
            1 | 2 => {
                let i = random.below(2);
                match SEMAPHORES[i].wait_timeout(ticks) {
                    Ok(()) => _ = BALANCE[i].fetch_sub(1, Relaxed),
                    Err(error) => check_failure(error, start, ticks),
                }
            }
            3 => signal(random.below(2)),
            4..=6 => use_mutexes(id, &mut random),
            7 => {
                let lock = sched::lock().unwrap();
                let i = random.below(2);
                match SEMAPHORES[i].wait() {
                    Ok(()) => _ = BALANCE[i].fetch_sub(1, Relaxed),
                    Err(error) => assert_eq!(error, Error::SchedulerLocked),
                }
                signal(random.below(2));
                sim::tick();
                assert_eq!(task::current(), Some(me));
                drop(lock);
            }
            8 => match REENTRANT.lock() {
                Ok(outer) => {
                    let before = outer.load(Relaxed);
                    {
                        // Does not wait, and therefore cannot be cancelled.
                        let inner = REENTRANT.lock().unwrap();
                        inner.store(before + 1, Relaxed);
                        sim::tick();
                    }
                    assert_eq!(outer.load(Relaxed), before + 1);
                }
                Err(error) => {
                    assert_eq!(error, Error::Cancelled);
                    check_failure(error, start, Ticks::MAX);
                }
            },
            9 => task::yield_now().unwrap(),
            10 => me.set_time_slice(random.below(4) as u16),
            11 | 12 => {
                let message = (id, SENT[id].load(Relaxed));
                match ORDERED.send_timeout(message, ticks) {
                    Ok(()) => _ = SENT[id].fetch_add(1, Relaxed),
                    Err(error) => {
                        assert_eq!(error.message, message);
                        check_failure(error.error, start, ticks);
                    }
                }
            }
            13 => match POOL.get_timeout(ticks) {
                Ok(value) => use_pooled(id, value, &mut random, |random| match random.below(3) {
                    0 => pause(1),
                    1 => sim::tick(),
                    _ => {}
                }),
                Err(error) => check_failure(error, start, ticks),
            },
            14 => match PASSED_ON.recv_timeout(ticks) {
                Ok(value) => return_to_pool(value),
                Err(error) => check_failure(error, start, ticks),
            },
            15 | 16 => wait_for_flags(id, &mut random, ticks),
            17 => change_flags(&mut random),
            18 => use_timer(&mut random),
            19 => _ = me.set_priority(random_priority(&mut random)).unwrap(),
            20 => match task::wait_signal_timeout(ticks) {
                Ok(()) => _ = SIGNALS[id].fetch_sub(1, Relaxed),
                Err(error) => {
                    check_failure(error, start, ticks);
                    sim::with_interrupts_masked(|| {
                        let more = (0..).take_while(|_| task::try_wait_signal().is_ok()).count();
                        assert_eq!(more, SIGNALS[id].swap(0, Relaxed) as usize);
                    });
                }
            },
            21 => {
                EVENTS[id].awaited.store(true, Relaxed);
                if let Err(error) = task::block_on_timeout(EVENTS[id].wait(), ticks) {
                    check_failure(error, start, ticks);
                }
                EVENTS[id].awaited.store(false, Relaxed);
            }
            // Ends this task. The main task will start another one.
            _ if random.below(4) == 0 => return,
            _ => sim::tick(),
        }
    }
}

/// Locks and releases mutexes in random order. This leads to deadlocks, but they do not last thanks
/// to the timeouts.
fn use_mutexes(id: usize, random: &mut Random) {
    let mut guards: Vec<MutexGuard<usize>> = vec![];
    let release = |mut guard: MutexGuard<usize>| {
        assert_eq!(*guard, id, "somebody else has used the data");
        *guard = NOBODY;
    };
    for _ in 0..random.below(8) {
        let start = now();
        let ticks = random.below(8) as u32;
        match random.below(5) {
            0 => pause(1),
            1 => sim::tick(),
            2 if !guards.is_empty() => release(guards.swap_remove(random.below(guards.len()))),
            _ => match MUTEXES[random.below(3)].lock_timeout(ticks) {
                Ok(mut guard) => {
                    assert_eq!(mem::replace(&mut *guard, id), NOBODY);
                    guards.push(guard);
                }
                Err(Error::AlreadyOwned) => {}
                Err(error) => check_failure(error, start, ticks),
            },
        }
    }
    guards.into_iter().for_each(release);
}

fn wait_for_flags(id: usize, random: &mut Random, ticks: Ticks) {
    let mask = random.below(16) as u32;
    let (until, all) = random.pick(&[
        (Until::any(mask), false),
        (Until::all(mask), true),
        (Until::any_clear(mask), false),
        (Until::all_clear(mask), true),
    ]);
    let consume = random.below(2) == 0;
    let start = now();
    *CONDITIONS[id].lock().unwrap() = Some(until);
    let result = FLAGS.wait_timeout(if consume { until.consume() } else { until }, ticks);
    *CONDITIONS[id].lock().unwrap() = None;
    match result {
        Ok(met_by) => {
            assert_eq!(met_by & !mask, 0);
            assert!(if all { met_by == mask } else { met_by != 0 });
        }
        Err(error) => check_failure(error, start, ticks),
    }
}

// ---- Interrupts ----

/// What an interrupt handler does. Some of it fails, depending on the state of the task.
fn interfere(random: &mut Random, tasks: &[TaskHandle]) {
    match random.below(65) {
        0..=3 => sim::tick(),
        4 => time::advance(random.below(5) as u32),
        5..=7 => signal(random.below(2)),
        // Suspended tasks have to be resumed at some time, so that is more likely.
        8 => _ = random.pick(tasks).suspend(),
        9 | 10 => _ = random.pick(tasks).resume(),
        11 => _ = random.pick(tasks).cancel_delay(),
        12 => random.pick(tasks).set_time_slice(random.below(4) as u16),
        13 => {
            let i = random.below(2);
            if SEMAPHORES[i].try_wait().is_ok() {
                BALANCE[i].fetch_sub(1, Relaxed);
            }
        }
        14 | 15 => {
            if ORDERED.try_send((HANDLER, SENT[HANDLER].load(Relaxed))).is_ok() {
                SENT[HANDLER].fetch_add(1, Relaxed);
            }
        }
        16 => {
            if let Ok(value) = POOL.try_get() {
                use_pooled(HANDLER, value, random, |_| {});
            }
        }
        17 => _ = PASSED_ON.try_recv().map(return_to_pool),
        18 | 19 => change_flags(random),
        20 => use_timer(random),
        21 => _ = random.pick(tasks).set_priority(random_priority(random)),
        22 | 23 => {
            if random.pick(tasks).cancel_wait().is_ok() {
                CANCELLED.fetch_add(1, Relaxed);
            }
        }
        24 | 25 => {
            let id = random.below(WORKERS);
            if tasks[id].signal().is_ok() {
                SIGNALS[id].fetch_add(1, Relaxed);
            }
        }
        26 | 27 => EVENTS[random.below(WORKERS)].trigger(),
        _ => {}
    }
}

/// Nobody may be waiting for something that is the case already.
fn check_conditions(workers: &[TaskHandle]) {
    for (id, worker) in workers.iter().enumerate() {
        if worker.state() != TaskState::Waiting {
            continue;
        }
        if let Some(until) = *CONDITIONS[id].lock().unwrap() {
            assert_eq!(FLAGS.try_wait(until), Err(Error::WouldBlock));
        }
        if EVENTS[id].awaited.load(Relaxed) {
            assert!(!EVENTS[id].happened.load(Relaxed), "a future was not woken");
        }
    }
}

// ---- The main task ----

/// The main task is more urgent, and has a priority of 1.
fn random_priority(random: &mut Random) -> u8 {
    5 + random.below(4) as u8
}

fn spawn_worker(id: usize, random: &mut Random) -> TaskHandle {
    let priority = random_priority(random);
    let seed = random.below(1 << 30) as u32;
    // Those that the previous one has not waited for are gone.
    SIGNALS[id].store(0, Relaxed);
    WORKER_TASKS[id].spawn("worker", priority, move || work(id, Random::new(seed))).unwrap()
}

fn spawn_victim(i: usize, random: &mut Random) -> TaskHandle {
    let kind = random.below(8);
    let task = VICTIM_TASKS[i].spawn("victim", random_priority(random), move || {
        loop {
            let start = now();
            let result = match kind {
                0 => {
                    pause(1000);
                    continue;
                }
                1 | 2 => REENTRANT.lock_timeout(3).map(drop),
                3 => task::yield_now(),
                4 => Err(FULL.send_timeout(1, 3).unwrap_err().error),
                5 => Err(EMPTY.get_timeout(3).err().unwrap()),
                6 => Err(FLAGS.wait_timeout(NEVER, 3).unwrap_err()),
                _ => {
                    sim::tick();
                    Ok(())
                }
            };
            if let Err(error) = result {
                check_failure(error, start, 3);
            }
        }
    });
    task.unwrap()
}

/// How many messages the main task has received from each sender.
struct Received([u32; WORKERS + 1]);

impl Received {
    /// Messages from the same sender must be complete and in order.
    fn check(&mut self, (sender, n): (usize, u32)) {
        assert_eq!(n, self.0[sender], "sender {sender}");
        self.0[sender] += 1;
    }
}

fn run(seed: u32) {
    let mut random = Random::new(seed);
    // Close to the end, so that the tick counter overflows during the test.
    let first_tick = [0, u32::MAX - 100][seed as usize % 2];
    sim::run_from(first_tick, 1, move || {
        // Tasks of the previous run are gone, so nobody is waiting.
        STOP.store(false, Relaxed);
        SEMAPHORES.iter().for_each(|semaphore| semaphore.set(0).unwrap());
        let counters = [&BALANCE[..], &SENT[..]].into_iter().flatten();
        let more = [&CALLS, &EXPECTED_CALLS, &PERIODS, &CANCELLED];
        counters.chain(more).for_each(|n| n.store(0, Relaxed));
        CONDITIONS.iter().for_each(|condition| *condition.lock().unwrap() = None);
        EVENTS.iter().for_each(|event| event.awaited.store(false, Relaxed));
        FLAGS.clear(u32::MAX);
        while ORDERED.try_recv().is_ok() {}
        while FULL.try_send(0).is_ok() {}
        let _the_only_one = EMPTY.try_get().unwrap();

        let mut victims: Vec<_> =
            (0..VICTIM_TASKS.len()).map(|i| spawn_victim(i, &mut random)).collect();
        let mut tasks: Vec<_> = (0..WORKERS).map(|id| spawn_worker(id, &mut random)).collect();
        tasks.extend(&victims);
        let services = TIMER_TASKS
            .each_ref()
            .map(|task| task.spawn("timers", 4 + random.below(5) as u8, run_timers).unwrap());
        tasks.extend(services);
        // The main task is one of those which wait for mutexes and thereby influence priorities.
        tasks.push(task::current().unwrap());
        FIRST_PERIOD.store(now().wrapping_add(5), Relaxed);
        PERIODIC.start_periodic(5, PERIOD);

        let mut interrupt_random = Random::new(!seed);
        let interrupted_tasks = tasks.clone();
        sim::on_unmask(move || {
            // The main task must not be suspended, as it is the one to notice problems.
            let (_main, others) = interrupted_tasks.split_last().unwrap();
            interfere(&mut interrupt_random, others);
            // Too slow for Miri to do it every time, and that is looking for other mistakes anyway.
            if !cfg!(miri) || interrupt_random.below(50) == 0 {
                sim::audit(&interrupted_tasks);
                check_conditions(&interrupted_tasks[..WORKERS]);
            }
        });

        let mut received = Received([0; WORKERS + 1]);
        for _ in 0..60 {
            delay(random.below(8) as u32).unwrap();
            if let Some(&victim) = victims.last()
                && random.below(4) == 0
            {
                match victim.delete() {
                    Ok(()) => _ = victims.pop(),
                    Err(error) => assert_eq!(error, Error::OwnsMutex),
                }
            }
            for (id, worker) in tasks[..WORKERS].iter().enumerate() {
                if worker.state() == TaskState::Dormant {
                    spawn_worker(id, &mut random);
                }
            }
            if let Ok(guard) = MUTEXES[random.below(3)].lock_timeout(3) {
                assert_eq!(*guard, NOBODY);
            }
            for _ in 0..random.below(5) {
                if let Ok(message) = ORDERED.recv_timeout(random.below(3) as u32) {
                    received.check(message);
                }
            }
        }

        STOP.store(true, Relaxed);
        let (_main, others) = tasks.split_last().unwrap();
        let mut finished = false;
        for _ in 0..2000 {
            // While there are victims, the workers may not get to run, as some of them never wait.
            victims.retain(|victim| victim.delete().is_err());
            finished = victims.is_empty()
                && others[..WORKERS].iter().all(|worker| worker.state() == TaskState::Dormant);
            if finished {
                break;
            }
            // Any task that is suspended could own a mutex that others are waiting for.
            others.iter().for_each(|task| while task.resume().is_ok() {});
            delay(1).unwrap();
        }
        assert!(finished, "a task does not finish");

        // Now that nothing else is going on, the timers can catch up, and everything adds up.
        sim::on_unmask(|| {});
        services.iter().for_each(|service| while service.resume().is_ok() {});
        delay(1).unwrap();

        let balance = BALANCE.each_ref().map(|n| n.load(Relaxed));
        assert_eq!(SEMAPHORES.each_ref().map(Semaphore::count), balance, "signals got lost");
        assert!(MUTEXES.iter().all(|mutex| mutex.owner().is_none()));
        while let Ok(message) = ORDERED.try_recv() {
            received.check(message);
        }
        assert_eq!(received.0, SENT.each_ref().map(|n| n.load(Relaxed)), "messages got lost");
        while PASSED_ON.try_recv().map(return_to_pool).is_ok() {}
        assert_eq!(POOL.available(), 3, "a value got lost");
        if ONE_SHOT.stop() {
            EXPECTED_CALLS.fetch_sub(1, Relaxed);
        }
        assert_eq!(CALLS.load(Relaxed), EXPECTED_CALLS.load(Relaxed));
        let since_first = now().wrapping_sub(FIRST_PERIOD.load(Relaxed));
        // This task is more urgent than the services, so what is due right now has yet to happen.
        assert_eq!(PERIODS.load(Relaxed), since_first.div_ceil(PERIOD));
        sim::audit(&tasks);
    });
}

#[test]
fn random_operations() {
    let seeds = std::env::var("STRESS_SEEDS").unwrap_or("0..10".into());
    let (first, end) = seeds.split_once("..").expect("STRESS_SEEDS must be a range");
    for seed in first.parse().unwrap()..end.parse().unwrap() {
        // Shown if the test fails.
        println!("seed {seed}");
        run(seed);
    }
}
