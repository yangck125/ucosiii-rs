//! What can only be tested on a processor: startup, interrupts and the context switch.

#![no_std]
#![no_main]

use core::{arch::naked_asm, array, cell::Cell, hint::black_box};

use cortex_m::{Peripherals, asm};
use cortex_m_rt::entry;
use cortex_m_semihosting::hprintln;
use embedded_hal::delay::DelayNs;
use portable_atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use qemu_tests::{
    CORE_CLOCK_HZ, INSTRUCTIONS_PER_SECOND, Irq, Random, SLOWDOWN, TIMER_CLOCK_HZ, duration,
    enable_fpu, is_secure, succeed, timer,
};
use ucosiii::{
    Error,
    config::TICK_HZ,
    pool::{Pool, Pooled},
    sync::{EventFlags, Mutex, Queue, Semaphore, Until},
    task::{self, Task, TaskHandle, TaskState},
    time::{Delay, delay, now},
    timer::Timer,
};

/// Time between ticks, in instructions and in processor cycles.
const TICK: u32 = 6000 * SLOWDOWN;
const TICK_CYCLES: u32 = duration(TICK, CORE_CLOCK_HZ);

/// For interrupts whose handlers call the kernel. More urgent than PendSV and SysTick.
const IRQ_PRIORITY: u8 = 0x80;

/// Enough for most tasks. The kernel needs much more if it is compiled without optimisation.
const STACK_WORDS: usize = if cfg!(debug_assertions) { 512 } else { 256 };

static MAIN: Task<1024> = Task::new();

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();
    assert_eq!(is_secure(), cfg!(chip = "mps2_secure"));
    calls_before_start();

    let mut local = [0x600D_DA7A_u32; 32];
    let local = &raw mut local;
    // SAFETY: this function never returns, so its variables exist forever.
    let lent: &'static mut [u32; 32] = unsafe { &mut *local };
    MAIN.spawn("main", 10, move || run_tests(lent)).unwrap();
    ucosiii::start(peripherals.SYST, TICK_CYCLES * TICK_HZ)
}

/// Everything that does not involve waiting works, but `main` is not a task.
fn calls_before_start() {
    static DATA: Mutex<u32> = Mutex::new(0);
    static NEVER: Semaphore = Semaphore::new(0);

    let mut guard = DATA.lock().unwrap();
    *guard = 1;
    assert_eq!((task::current(), DATA.owner()), (None, None));
    assert_eq!(DATA.lock().err(), Some(Error::AlreadyOwned));
    drop(guard);
    assert_eq!(*DATA.lock().unwrap(), 1);
    assert_eq!(delay(1), Err(Error::NotStarted));
    assert_eq!(NEVER.wait(), Err(Error::NotStarted));
    ucosiii::check_stack();
}

fn run_tests(lent: &'static mut [u32; 32]) {
    macro_rules! run {
        ($($test:ident)*) => { $(
            hprintln!("test {}", stringify!($test));
            $test();
        )* };
    }
    run! {
        time_passes_at_the_right_speed
        short_delays_keep_the_processor_busy
        interrupt_switches_to_woken_task
        nested_interrupts_switch_after_the_last
        interrupts_can_revoke_a_switch
        critical_sections_nest
        tasks_can_end_and_respawn
        stack_usage_is_reported
        registers_survive_preemption
        nothing_gets_lost_under_load
        data_is_handed_over
        timers_are_on_time
    }
    // Interrupt handlers have been using the same stack all the time.
    assert!(lent.iter().all(|&word| word == 0x600D_DA7A));
    succeed()
}

/// Converts processor cycles to the unit of the timer.
fn timer_units(cycles: u32) -> u32 {
    (u64::from(cycles) * u64::from(TIMER_CLOCK_HZ) / u64::from(CORE_CLOCK_HZ)) as u32
}

fn time_passes_at_the_right_speed() {
    /// Stays busy, because the clock of QEMU is wrong while the processor sleeps.
    fn busy_wait(ticks: u32) -> u32 {
        let start = now();
        while now() - start < ticks {}
        timer::now()
    }

    timer::start();
    let start = busy_wait(1);
    let elapsed = busy_wait(1000).wrapping_sub(start);
    // If the period was wrong by a single cycle, this would be off by 1000.
    let expected = timer_units(1000 * TICK_CYCLES);
    assert!(elapsed.abs_diff(expected) < timer_units(500), "{elapsed} instead of {expected}");

    let start = now();
    delay(1000).unwrap();
    assert_eq!(now() - start, 1000);
}

fn short_delays_keep_the_processor_busy() {
    /// What it takes to begin and end a delay, at most.
    const OVERHEAD: u32 = 1000 * SLOWDOWN;
    static CHECKED: AtomicU32 = AtomicU32::new(0);

    fn check(us: u32) {
        let start = timer::now();
        Delay.delay_us(us);
        let elapsed = timer::now().wrapping_sub(start);
        let cycles = u64::from(us) * u64::from(TICK_CYCLES * TICK_HZ) / 1_000_000;
        let expected = timer_units(cycles as u32);
        let limit = expected + duration(OVERHEAD, TIMER_CLOCK_HZ) + timer_units(2);
        assert!((expected..=limit).contains(&elapsed), "{us} us: {elapsed}, not {expected}");
        CHECKED.fetch_add(1, Relaxed);
    }

    let start = now();
    for us in (0..1_000_000 / TICK_HZ).step_by(83) {
        check(us);
    }
    assert!(now() - start < 10);

    // Longer ones as well, where it is impossible to wait. No tick can occur in the meantime.
    let long = 7_300_000 / TICK_HZ;
    let start = now();
    critical_section::with(|_| check(long));
    Irq::A.enable(IRQ_PRIORITY, || check(7_300_000 / TICK_HZ));
    Irq::A.trigger();
    assert!(now() - start < 5);
    assert_eq!(CHECKED.load(Relaxed), 13 + 2);
}

fn interrupt_switches_to_woken_task() {
    static WAKE: Semaphore = Semaphore::new(0);
    static URGENT: Task<STACK_WORDS> = Task::new();
    static WOKEN: AtomicU32 = AtomicU32::new(0);

    let urgent = URGENT
        .spawn("urgent", 5, || {
            loop {
                WAKE.wait().unwrap();
                WOKEN.fetch_add(1, Relaxed);
            }
        })
        .unwrap();
    Irq::A.enable(IRQ_PRIORITY, || {
        assert_eq!(WAKE.wait(), Err(Error::InIsr));
        let before = WOKEN.load(Relaxed);
        WAKE.signal().unwrap();
        assert_eq!(WOKEN.load(Relaxed), before);
    });
    for i in 1..=10 {
        Irq::A.trigger();
        // No tick has to pass before the task runs.
        assert_eq!(WOKEN.load(Relaxed), i);
    }
    urgent.delete().unwrap();
}

fn nested_interrupts_switch_after_the_last() {
    static WAKE: Semaphore = Semaphore::new(0);
    static URGENT: Task<STACK_WORDS> = Task::new();
    static WOKEN: AtomicBool = AtomicBool::new(false);

    URGENT
        .spawn("urgent", 5, || {
            WAKE.wait().unwrap();
            WOKEN.store(true, Relaxed);
        })
        .unwrap();
    Irq::A.enable(IRQ_PRIORITY, || {
        Irq::B.trigger();
        // B has returned, but this handler is still active.
        assert_eq!(WAKE.count(), 0);
        assert!(!WOKEN.load(Relaxed));
    });
    Irq::B.enable(IRQ_PRIORITY - 0x10, || WAKE.signal().unwrap());
    Irq::A.trigger();
    assert!(WOKEN.load(Relaxed));
}

/// An interrupt can occur at any instruction of the context switch. If it then suspends the task to
/// which this leads, that one must not run.
fn interrupts_can_revoke_a_switch() {
    static WAKE: Semaphore = Semaphore::new(0);
    static URGENT: Task<STACK_WORDS> = Task::new();
    static HANDLE: critical_section::Mutex<Cell<Option<TaskHandle>>> =
        critical_section::Mutex::new(Cell::new(None));
    static SUSPENDED: AtomicBool = AtomicBool::new(false);
    static WOKEN: AtomicU32 = AtomicU32::new(0);

    let urgent = URGENT
        .spawn("urgent", 5, || {
            loop {
                WAKE.wait().unwrap();
                assert!(!SUSPENDED.load(Relaxed), "a suspended task is running");
                WOKEN.fetch_add(1, Relaxed);
            }
        })
        .unwrap();
    critical_section::with(|cs| HANDLE.borrow(cs).set(Some(urgent)));
    Irq::Timer.enable(IRQ_PRIORITY, || {
        // Not again before the next round.
        timer::interrupt_after(100_000_000);
        let urgent = critical_section::with(|cs| HANDLE.borrow(cs).get()).unwrap();
        urgent.suspend().unwrap();
        SUSPENDED.store(true, Relaxed);
    });

    // How many instructions it takes to switch there and back.
    let start = timer::now();
    WAKE.signal().unwrap();
    let elapsed = u64::from(timer::now().wrapping_sub(start));
    let range = (elapsed * u64::from(INSTRUCTIONS_PER_SECOND) / u64::from(TIMER_CLOCK_HZ)) as u32;
    WOKEN.store(0, Relaxed);

    let mut random = Random(3);
    let mut early = 0;
    for i in 1..=5000 {
        // Each round of this loop takes two instructions, so there may have to be one more. The
        // compiler must not do the calculation later, as Cortex-M0 needs many instructions for that.
        let rounds = black_box((2 * range - random.below(range)) / 2);
        let one_more = black_box(random.below(2) == 0);
        timer::interrupt_after(2 * range);
        asm::delay(rounds);
        if one_more {
            asm::nop();
        }
        WAKE.signal().unwrap();
        while !SUSPENDED.load(Relaxed) {}
        early += i - WOKEN.load(Relaxed);
        SUSPENDED.store(false, Relaxed);
        urgent.resume().unwrap();
        assert_eq!(WOKEN.load(Relaxed), i);
    }
    Irq::Timer.disable();
    hprintln!("  interrupts before the task got to run: {} of 5000", early);
    assert!((500..4500).contains(&early));
    urgent.delete().unwrap();
}

fn critical_sections_nest() {
    static WAKE: Semaphore = Semaphore::new(0);
    static URGENT: Task<STACK_WORDS> = Task::new();
    static WOKEN: AtomicBool = AtomicBool::new(false);

    URGENT
        .spawn("urgent", 5, || {
            WAKE.wait().unwrap();
            WOKEN.store(true, Relaxed);
        })
        .unwrap();
    critical_section::with(|_| {
        WAKE.signal().unwrap();
        assert!(cortex_m::register::primask::read().is_inactive());
        assert!(!WOKEN.load(Relaxed));
        assert_eq!(WAKE.wait(), Err(Error::InCriticalSection));
        assert_eq!(delay(1), Err(Error::InCriticalSection));
        assert_eq!(task::current().unwrap().suspend(), Err(Error::InCriticalSection));
        assert_eq!(task::yield_now(), Err(Error::InCriticalSection));
    });
    assert!(WOKEN.load(Relaxed));
}

fn tasks_can_end_and_respawn() {
    static TASK: Task<512> = Task::new();
    static SUM: AtomicU32 = AtomicU32::new(0);

    #[repr(align(32))]
    struct Aligned([u32; 11]);

    for i in 0..100 {
        let data = Aligned(array::from_fn(|n| i + n as u32));
        let task = TASK
            .spawn("sums up", if i % 2 == 0 { 5 } else { 15 }, move || {
                let data = data;
                assert!((&raw const data).is_aligned());
                delay(1).unwrap();
                SUM.fetch_add(data.0.iter().sum(), Relaxed);
            })
            .unwrap();
        while task.state() != TaskState::Dormant {
            delay(1).unwrap();
        }
    }
    assert_eq!(SUM.load(Relaxed), (0..100).map(|i| 11 * i + 55).sum());
}

fn stack_usage_is_reported() {
    static TASK: Task<1024> = Task::new();
    static CONTINUE: Semaphore = Semaphore::new(0);

    #[inline(never)]
    fn use_600_words() {
        black_box(&mut [1u32; 600]);
    }

    let task = TASK
        .spawn("uses stack", 5, || {
            CONTINUE.wait().unwrap();
            use_600_words();
            CONTINUE.wait().unwrap();
        })
        .unwrap();
    let used = || 1024 - task.stack_unused();
    assert!((17..300).contains(&used()), "{}", used());
    CONTINUE.signal().unwrap();
    assert!((600..900).contains(&used()), "{}", used());
    CONTINUE.signal().unwrap();
}

/// Loads r2 to r12 and lr with values derived from `seed`, counts down `loops`, and returns
/// whether the registers still have these values.
#[unsafe(naked)]
extern "C" fn core_registers_survive(seed: u32, loops: u32) -> bool {
    naked_asm!(
        // Few instructions of ARMv6-M can access the registers from r8 on.
        "push   {{r4-r7, lr}}",
        ".irp   n, 8, 9, 10, 11",
        "mov    r2, r\\n",
        "push   {{r2}}",
        ".endr",
        ".irp   n, 8, 9, 10, 11, 12, 14",
        "mov    r2, r0",
        "adds   r2, #\\n",
        "mov    r\\n, r2",
        ".endr",
        ".irp   n, 2, 3, 4, 5, 6, 7",
        "mov    r\\n, r0",
        "adds   r\\n, #\\n",
        ".endr",
        // The flags have to survive as well, or else this ends early or never.
        "1:",
        "subs   r1, #1",
        "bne    1b",
        ".irp   n, 2, 3, 4, 5, 6, 7",
        "subs   r\\n, #\\n",
        "cmp    r\\n, r0",
        "bne    2f",
        ".endr",
        ".irp   n, 8, 9, 10, 11, 12, 14",
        "mov    r2, r\\n",
        "subs   r2, #\\n",
        "cmp    r2, r0",
        "bne    2f",
        ".endr",
        "movs   r0, #1",
        "b      3f",
        "2:",
        "movs   r0, #0",
        "3:",
        ".irp   n, 11, 10, 9, 8",
        "pop    {{r2}}",
        "mov    r\\n, r2",
        ".endr",
        "pop    {{r4-r7, pc}}",
    )
}

/// Architectures without an FPU do not have its instructions either.
#[cfg(not(mainline))]
use core_registers_survive as float_registers_survive;

/// The same for s0 to s31.
#[cfg(mainline)]
#[unsafe(naked)]
extern "C" fn float_registers_survive(seed: u32, loops: u32) -> bool {
    naked_asm!(
        ".fpu   fpv4-sp-d16",
        "vpush  {{s16-s31}}",
        ".irp   n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
        "add    r2, r0, #\\n",
        "vmov   s\\n, r2",
        ".endr",
        "1:",
        "subs   r1, #1",
        "bne    1b",
        ".irp   n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
        "vmov   r2, s\\n",
        "sub    r2, r2, #\\n",
        "cmp    r2, r0",
        "bne    2f",
        ".endr",
        "movs   r0, #1",
        "b      3f",
        "2:",
        "movs   r0, #0",
        "3:",
        "vpop   {{s16-s31}}",
        "bx     lr",
    )
}

fn registers_survive_preemption() {
    static TASKS: [Task<STACK_WORDS>; 4] = [const { Task::new() }; 4];
    static ROUNDS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
    static HAS_FPU: AtomicBool = AtomicBool::new(false);
    static INTERRUPTS: AtomicU32 = AtomicU32::new(0);

    HAS_FPU.store(enable_fpu(), Relaxed);
    hprintln!("  FPU: {}", HAS_FPU.load(Relaxed));

    // Two tasks that use the FPU, if there is one, and two that do not. Every tick switches to
    // the next one.
    let tasks = array::from_fn::<_, 4, _>(|i| {
        let task = TASKS[i]
            .spawn("registers", 20, move || {
                let use_fpu = i % 2 == 0 && HAS_FPU.load(Relaxed);
                let survive =
                    if use_fpu { float_registers_survive } else { core_registers_survive };
                loop {
                    let seed = ROUNDS[i].load(Relaxed) * 1000 + i as u32 * 100;
                    assert!(survive(seed, 2000));
                    ROUNDS[i].fetch_add(1, Relaxed);
                }
            })
            .unwrap();
        task.set_time_slice(1);
        task
    });
    // The interrupt handler overwrites the registers as well.
    Irq::Timer.enable(IRQ_PRIORITY, || {
        let n = INTERRUPTS.fetch_add(1, Relaxed);
        assert!(core_registers_survive(n << 8, 1));
        if HAS_FPU.load(Relaxed) {
            assert!(float_registers_survive(n << 8, 1));
        }
        timer::interrupt_after(800 + 40 * (n % 101));
    });
    timer::interrupt_after(800);
    delay(1000).unwrap();
    Irq::Timer.disable();

    let interrupts = INTERRUPTS.load(Relaxed);
    assert!(interrupts > 1000, "{interrupts}");
    for (task, rounds) in tasks.iter().zip(&ROUNDS) {
        task.delete().unwrap();
        let rounds = rounds.load(Relaxed);
        assert!(rounds > 100, "{rounds}");
    }
}

/// Interrupts at irregular intervals signal semaphores, while the tasks that wait for these also
/// compete for a mutex. Now and then, they get suspended, their priorities change, and what they are
/// waiting for is cancelled. In the end, the numbers must add up.
fn nothing_gets_lost_under_load() {
    /// Average time between interrupts.
    const PERIOD: u32 = 4000 * SLOWDOWN;
    const TASKS: usize = 4;
    static ITEMS: [Semaphore; TASKS] = [const { Semaphore::new(0) }; TASKS];
    static PRODUCED: [AtomicU32; TASKS] = [const { AtomicU32::new(0) }; TASKS];
    static CONSUMED: Mutex<[u32; TASKS]> = Mutex::new([0; TASKS]);
    static TIMEOUTS: AtomicU32 = AtomicU32::new(0);
    static CANCELLED: AtomicU32 = AtomicU32::new(0);
    static CONSUMERS: [Task<STACK_WORDS>; TASKS] = [const { Task::new() }; TASKS];

    let consumers = array::from_fn::<_, TASKS, _>(|i| {
        CONSUMERS[i]
            .spawn("consumer", [12, 14, 14, 16][i], move || {
                let mut random = Random(i as u32 + 1);
                loop {
                    match ITEMS[i].wait_timeout(1 + random.below(3)) {
                        Ok(()) => {
                            let mut consumed = loop {
                                match CONSUMED.lock() {
                                    Ok(guard) => break guard,
                                    Err(error) => assert_eq!(error, Error::Cancelled),
                                }
                                CANCELLED.fetch_add(1, Relaxed);
                            };
                            let before = consumed[i];
                            // Enough to be interrupted while working with the data.
                            for _ in 0..random.below(200) {
                                black_box(&mut consumed);
                            }
                            consumed[i] = before + 1;
                        }
                        Err(Error::Timeout) => _ = TIMEOUTS.fetch_add(1, Relaxed),
                        Err(Error::Cancelled) => _ = CANCELLED.fetch_add(1, Relaxed),
                        Err(error) => panic!("{error}"),
                    }
                }
            })
            .unwrap()
    });

    Irq::Timer.enable(IRQ_PRIORITY, || {
        static RANDOM: AtomicU32 = AtomicU32::new(1);
        let mut random = Random(RANDOM.load(Relaxed));
        let i = random.below(TASKS as u32) as usize;
        ITEMS[i].signal().unwrap();
        PRODUCED[i].fetch_add(1, Relaxed);
        // Must not be mistaken, even if this has interrupted the context switch.
        ucosiii::check_stack();
        timer::interrupt_after(PERIOD / 2 + random.below(PERIOD));
        RANDOM.store(random.0, Relaxed);
    });
    timer::interrupt_after(800);
    let mut random = Random(99);
    for _ in 0..3000 {
        let consumer = consumers[random.below(TASKS as u32) as usize];
        consumer.suspend().unwrap();
        delay(random.below(3)).unwrap();
        consumer.resume().unwrap();
        delay(random.below(3)).unwrap();
        match random.below(3) {
            0 => _ = consumer.set_priority(12 + random.below(5) as u8).unwrap(),
            1 => consumer.cancel_wait().unwrap(),
            _ => {}
        }
    }
    Irq::Timer.disable();
    while ITEMS.iter().any(|items| items.count() > 0) {
        delay(1).unwrap();
    }
    delay(100).unwrap();

    let produced = PRODUCED.each_ref().map(|n| n.load(Relaxed));
    let failures = [&TIMEOUTS, &CANCELLED].map(|n| n.load(Relaxed));
    hprintln!("  signals: {:?}, timeouts, cancelled waits: {:?}", produced, failures);
    assert_eq!(*CONSUMED.lock().unwrap(), produced);
    assert!(produced.iter().chain(&failures).all(|&n| n > 100));
    for consumer in consumers {
        consumer.delete().unwrap();
    }
}

/// The kernel moves data from the stack of one task to that of another. Neither the compiler nor
/// interrupts at irregular intervals may get in its way.
fn data_is_handed_over() {
    /// Average time between interrupts.
    const PERIOD: u32 = 4000 * SLOWDOWN;
    type Packet = [u32; 8];
    static POOL: Pool<Packet, 3> = Pool::new([[0; 8]; 3]);
    static PACKETS: Queue<Pooled<Packet>, 2> = Queue::new();
    static NUMBERS: Queue<u32, 1> = Queue::new();
    static FLAGS: EventFlags = EventFlags::new(0);
    static TASKS: [Task<STACK_WORDS>; 4] = [const { Task::new() }; 4];
    static SENT: AtomicU32 = AtomicU32::new(0);
    static RECEIVED: AtomicU32 = AtomicU32::new(0);
    static BORROWED: AtomicU32 = AtomicU32::new(0);
    static COMPLETE: AtomicU32 = AtomicU32::new(0);
    static COMPLETE_SEEN: AtomicU32 = AtomicU32::new(0);

    fn assert_filled_with(packet: &Packet, value: u32) {
        assert!(packet.iter().all(|&word| word == value), "{packet:?} instead of {value}");
    }

    /// Passes a number on in a packet from the pool, which arrives as a message of its own.
    fn forward() {
        for i in 0.. {
            let packet = PACKETS.recv().unwrap();
            assert_filled_with(&packet, i);
            drop(packet);
            NUMBERS.send(i).unwrap();
        }
    }

    /// Is sometimes faster than the numbers arrive, and sometimes slower.
    fn receive() {
        let mut random = Random(5);
        for i in 0.. {
            assert_eq!(NUMBERS.recv(), Ok(i));
            RECEIVED.store(i + 1, Relaxed);
            if random.below(8) == 0 {
                delay(random.below(4)).unwrap();
            }
        }
    }

    /// Competes for the packets, so that the pool runs out of them.
    fn borrow() {
        let mut random = Random(6);
        loop {
            let mut packet = POOL.get().unwrap();
            packet.fill(u32::MAX);
            delay(random.below(3)).unwrap();
            assert_filled_with(&packet, u32::MAX);
            BORROWED.fetch_add(1, Relaxed);
        }
    }

    fn wait_for_flags() {
        loop {
            assert_eq!(FLAGS.wait(Until::all(0b111).consume()), Ok(0b111));
            COMPLETE_SEEN.fetch_add(1, Relaxed);
        }
    }

    let entries: [(u8, fn()); 4] = [(7, forward), (6, receive), (8, borrow), (5, wait_for_flags)];
    let tasks = array::from_fn::<_, 4, _>(|i| {
        let (priority, entry) = entries[i];
        TASKS[i].spawn("hands over", priority, entry).unwrap()
    });
    Irq::Timer.enable(IRQ_PRIORITY, || {
        static RANDOM: AtomicU32 = AtomicU32::new(1);
        static FLAGS_SET: AtomicU32 = AtomicU32::new(0);
        let mut random = Random(RANDOM.load(Relaxed));
        if let Ok(mut packet) = POOL.try_get() {
            let i = SENT.load(Relaxed);
            packet.fill(i);
            // If the queue is full, the packet returns to the pool.
            if PACKETS.try_send(packet).is_ok() {
                SENT.store(i + 1, Relaxed);
            }
        }
        // The task that waits for all three is the most urgent one, so it is always in time.
        let flag = 1 << random.below(3);
        FLAGS.set(flag);
        let flags = FLAGS_SET.load(Relaxed) | flag;
        COMPLETE.fetch_add((flags == 0b111).into(), Relaxed);
        FLAGS_SET.store(if flags == 0b111 { 0 } else { flags }, Relaxed);

        timer::interrupt_after(PERIOD / 2 + random.below(PERIOD));
        RANDOM.store(random.0, Relaxed);
    });
    timer::interrupt_after(800);
    delay(5000).unwrap();
    Irq::Timer.disable();
    delay(100).unwrap();

    let counts = [&SENT, &BORROWED, &COMPLETE].map(|n| n.load(Relaxed));
    hprintln!("  messages, loans, sets of flags: {:?}", counts);
    assert!(counts.iter().all(|&n| n > 500));
    assert_eq!(RECEIVED.load(Relaxed), counts[0]);
    assert_eq!(COMPLETE_SEEN.load(Relaxed), counts[2]);
    for task in tasks {
        task.delete().unwrap();
    }
}

fn timers_are_on_time() {
    const PERIOD: u32 = 3;
    static SERVICE: Task<STACK_WORDS> = Task::new();
    static FIRST: AtomicU32 = AtomicU32::new(0);
    static CALLS: AtomicU32 = AtomicU32::new(0);
    static PERIODIC: Timer = Timer::new(|| {
        assert_eq!(now(), FIRST.load(Relaxed) + CALLS.fetch_add(1, Relaxed) * PERIOD);
    });
    static RUNNING: AtomicBool = AtomicBool::new(false);
    static DUE: AtomicU32 = AtomicU32::new(0);
    static TIMEOUTS: AtomicU32 = AtomicU32::new(0);
    static ONCE: Timer = Timer::new(|| {
        assert_eq!(now(), DUE.load(Relaxed));
        TIMEOUTS.fetch_add(1, Relaxed);
        RUNNING.store(false, Relaxed);
    });

    let service = SERVICE.spawn("timers", 5, ucosiii::timer::run).unwrap();
    // Starts the second timer again some time after it has gone off.
    Irq::Timer.enable(IRQ_PRIORITY, || {
        if !RUNNING.swap(true, Relaxed) {
            let delay = 1 + timer::now() % 5;
            DUE.store(now() + delay, Relaxed);
            ONCE.start_once(delay);
        }
        timer::interrupt_after(TICK + 40 * (timer::now() % 100));
    });
    timer::interrupt_after(800);
    critical_section::with(|_| {
        FIRST.store(now() + 1, Relaxed);
        PERIODIC.start_periodic(1, PERIOD);
    });
    delay(1 + 1000 * PERIOD).unwrap();
    Irq::Timer.disable();
    assert!(PERIODIC.stop());

    let timeouts = TIMEOUTS.load(Relaxed);
    hprintln!("  timeouts: {}", timeouts);
    assert_eq!(CALLS.load(Relaxed), 1001);
    assert!(timeouts > 500);
    service.delete().unwrap();
}
