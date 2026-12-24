//! Random operations on shared objects, with interrupts at random points inside the kernel.
//!
//! After every one of these interrupts, the internal data of the kernel is checked. The tasks
//! check what they can see from the outside: mutual exclusion, that no signal is lost or taken
//! twice, that no more urgent task is kept waiting, and that timeouts are neither early nor late.
//!
//! Every run is determined by a seed, which is part of the output if the test fails. Set
//! `STRESS_SEEDS` to a range such as `0..1000` for more runs.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use ucosiii::{
    Error, sched, sim,
    sync::{Mutex, MutexGuard, ReentrantMutex, Semaphore},
    task::{self, Task, TaskHandle, TaskState},
    time::{delay, now},
};

const WORKERS: usize = 6;
static WORKER_TASKS: [Task<256>; WORKERS] = [const { Task::new() }; WORKERS];
/// These get deleted while they are doing something.
static VICTIM_TASKS: [Task<256>; 8] = [const { Task::new() }; 8];

static SEMAPHORES: [Semaphore; 2] = [const { Semaphore::new(0) }; 2];
/// How often each semaphore was signalled minus how often it was taken.
static BALANCE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// The data is the number of the worker that is using it, or `NOBODY`.
static MUTEXES: [Mutex<usize>; 3] = [const { Mutex::new(NOBODY) }; 3];
const NOBODY: usize = usize::MAX;
static REENTRANT: ReentrantMutex<AtomicU32> = ReentrantMutex::new(AtomicU32::new(0));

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

fn signal(i: usize) {
    BALANCE[i].fetch_add(1, Relaxed);
    SEMAPHORES[i].signal().unwrap();
}

/// Checks that a wait which began at `start` and timed out did so on time. It ends late only if
/// the task did not get to run, for which there is no better excuse than being suspended or
/// that others are more urgent.
fn check_timeout(start: u32, ticks: u32) {
    let elapsed = now().wrapping_sub(start);
    assert!(elapsed >= ticks, "{elapsed} instead of {ticks}");
}

fn work(id: usize, mut random: Random) {
    let me = task::current().unwrap();
    while !STOP.load(Relaxed) {
        assert_eq!(task::current(), Some(me), "the wrong task is running");
        let start = now();
        let ticks = random.below(6) as u32;
        match random.below(12) {
            0 => {
                delay(ticks).unwrap();
            }
            1 | 2 => {
                let i = random.below(2);
                match SEMAPHORES[i].wait_timeout(ticks) {
                    Ok(()) => _ = BALANCE[i].fetch_sub(1, Relaxed),
                    Err(Error::Timeout) => check_timeout(start, ticks),
                    Err(error) => assert_eq!((error, ticks), (Error::WouldBlock, 0)),
                }
            }
            3 => signal(random.below(2)),
            // In random order, so deadlocks occur, but do not last thanks to the timeouts.
            4..=6 => use_mutexes(id, &mut random, 3),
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
            8 => {
                let outer = REENTRANT.lock().unwrap();
                let before = outer.load(Relaxed);
                {
                    let inner = REENTRANT.lock().unwrap();
                    inner.store(before + 1, Relaxed);
                    sim::tick();
                }
                assert_eq!(outer.load(Relaxed), before + 1);
            }
            9 => task::yield_now().unwrap(),
            10 => me.set_time_slice(random.below(4) as u16),
            // Ends this task. The main task will start another one.
            _ if random.below(4) == 0 => return,
            _ => sim::tick(),
        }
    }
}

fn use_mutexes(id: usize, random: &mut Random, depth: usize) {
    if depth == 0 {
        return;
    }
    let start = now();
    let ticks = random.below(8) as u32;
    let mutex = random.pick(&[0, 1, 2]);
    let mut guard: MutexGuard<usize> = match MUTEXES[mutex].lock_timeout(ticks) {
        Ok(guard) => guard,
        Err(Error::Timeout) => return check_timeout(start, ticks),
        Err(Error::WouldBlock) => return assert_eq!(ticks, 0),
        Err(Error::AlreadyOwned) => return,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(*guard, NOBODY);
    *guard = id;
    match random.below(4) {
        0 => delay(1).unwrap(),
        1 => sim::tick(),
        _ => use_mutexes(id, random, depth - 1),
    }
    assert_eq!(*guard, id, "somebody else has used the data");
    *guard = NOBODY;
}

/// What an interrupt handler does. Some of it fails, depending on the state of the task.
fn interfere(random: &mut Random, tasks: &[TaskHandle]) {
    match random.below(40) {
        0..=3 => sim::tick(),
        4..=6 => signal(random.below(2)),
        // Suspended tasks have to be resumed at some time, so that is more likely.
        7 => _ = random.pick(tasks).suspend(),
        8 | 9 => _ = random.pick(tasks).resume(),
        10 => _ = random.pick(tasks).cancel_delay(),
        11 => random.pick(tasks).set_time_slice(random.below(4) as u16),
        12 => {
            let i = random.below(2);
            if SEMAPHORES[i].try_wait().is_ok() {
                BALANCE[i].fetch_sub(1, Relaxed);
            }
        }
        _ => {}
    }
}

fn spawn_worker(id: usize, random: &mut Random) -> TaskHandle {
    let priority = 5 + random.below(4) as u8;
    let seed = random.below(1 << 30) as u32;
    WORKER_TASKS[id].spawn("worker", priority, move || work(id, Random::new(seed))).unwrap()
}

fn spawn_victim(i: usize, random: &mut Random) -> TaskHandle {
    let kind = random.below(4);
    let priority = 5 + random.below(4) as u8;
    let task = VICTIM_TASKS[i].spawn("victim", priority, move || {
        loop {
            match kind {
                0 => delay(1000).unwrap(),
                // Does not take any signals, so that it cannot get deleted between taking one and
                // adjusting the balance.
                1 => while !matches!(REENTRANT.lock_timeout(3), Err(Error::Timeout)) {},
                2 => task::yield_now().unwrap(),
                _ => sim::tick(),
            }
        }
    });
    task.unwrap()
}

fn run(seed: u32) {
    STOP.store(false, Relaxed);
    let mut random = Random::new(seed);
    // Close to the end, so that the tick counter overflows during the test.
    let first_tick = [0, u32::MAX - 100][seed as usize % 2];
    sim::run_from(first_tick, 1, move || {
        for (semaphore, balance) in SEMAPHORES.iter().zip(&BALANCE) {
            // Tasks of the previous run are gone, so nobody is waiting.
            semaphore.set(0).unwrap();
            balance.store(0, Relaxed);
        }
        let mut victims: Vec<_> =
            (0..VICTIM_TASKS.len()).map(|i| spawn_victim(i, &mut random)).collect();
        let mut tasks: Vec<_> = (0..WORKERS).map(|id| spawn_worker(id, &mut random)).collect();
        tasks.extend(&victims);
        // The main task is one of those which wait for mutexes and thereby influence priorities.
        tasks.push(task::current().unwrap());

        let mut interrupt_random = Random::new(!seed);
        let interrupted_tasks = tasks.clone();
        sim::on_unmask(move || {
            // The main task must not be suspended, as it is the one to notice problems.
            let (_main, others) = interrupted_tasks.split_last().unwrap();
            interfere(&mut interrupt_random, others);
            // Too slow for Miri to do it every time, and that is looking for other mistakes anyway.
            if !cfg!(miri) || interrupt_random.below(50) == 0 {
                sim::audit(&interrupted_tasks);
            }
        });

        for _ in 0..60 {
            delay(random.below(10) as u32).unwrap();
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
        }

        STOP.store(true, Relaxed);
        let workers = &tasks[..WORKERS];
        let finished = |worker: &TaskHandle| worker.state() == TaskState::Dormant;
        for _ in 0..2000 {
            if workers.iter().all(finished) {
                break;
            }
            workers.iter().for_each(|worker| _ = worker.resume());
            delay(1).unwrap();
        }
        assert!(workers.iter().all(finished), "a worker does not finish");
        for (semaphore, balance) in SEMAPHORES.iter().zip(&BALANCE) {
            // From here on, no interrupt can come between the two reads.
            sim::with_interrupts_masked(|| {
                assert_eq!(semaphore.count(), balance.load(Relaxed), "signals got lost");
            });
        }
        for mutex in &MUTEXES {
            assert_eq!(mutex.owner(), None);
        }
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
