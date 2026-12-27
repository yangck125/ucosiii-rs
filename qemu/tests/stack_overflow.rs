//! What happens when a stack overflows, or when there is another fault. Most scenarios end with a
//! panic, and the next one begins after a reset.
//!
//! The overflow must not do any damage if the processor has an MPU or checks the stack pointer itself.
//! Otherwise, or if something skips the area that the MPU protects, it has to be noticed at the next
//! context switch.

#![no_std]
#![no_main]

use core::{
    arch::naked_asm,
    fmt::{self, Write},
    hint::black_box,
    str,
};

use cortex_m::{
    Peripherals,
    interrupt::{self, InterruptNumber},
    peripheral::{NVIC, SCB},
};
use cortex_m_rt::entry;
use cortex_m_semihosting::hprintln;
use portable_atomic::{AtomicU32, Ordering::Relaxed};
use qemu_tests::{
    CORE_CLOCK_HZ, Irq, enable_fpu, expect_panic_then, has_mpu, stacks_are_protected, succeed,
};
use ucosiii::{
    config::STACK_GUARD,
    task::{self, Task},
    time::delay,
};

/// Each of them prepares something that happens when the kernel is started.
const SCENARIOS: &[(&str, fn())] = &[
    ("overflow_by_code", overflow_by_code),
    ("overflow_by_single_instruction", overflow_by_single_instruction),
    ("overflow_with_interrupts_masked", overflow_with_interrupts_masked),
    ("overflow_by_interrupt", overflow_by_interrupt),
    ("overflow_by_interrupt_with_fpu", overflow_by_interrupt_with_fpu),
    ("overflow_in_kernel_call", overflow_in_kernel_call),
    ("overflow_that_skips_the_guard", overflow_that_skips_the_guard),
    ("overflow_by_recursion", overflow_by_recursion),
    ("overflow_with_consequences", overflow_with_consequences),
    ("overflow_of_main_stack", overflow_of_main_stack),
    ("fault_in_main", fault_in_main),
    ("fault_in_task", fault_in_task),
    ("fault_in_interrupt_handler", fault_in_interrupt_handler),
    ("regions_of_application_stay_in_use", regions_of_application_stay_in_use),
    ("arbitrary_regions_get_disabled", arbitrary_regions_get_disabled),
    ("region_of_kernel_is_in_use", region_of_kernel_is_in_use),
];

/// Where to continue after a reset, which does not change this. When the power is turned on, it can be
/// anything, so only what follows on `MARK` counts.
#[unsafe(link_section = ".uninit.NEXT")]
static NEXT: AtomicU32 = AtomicU32::new(0);
const MARK: u32 = 0x5CE_A210;

static SCENARIO: AtomicU32 = AtomicU32::new(0);

fn next_scenario() -> ! {
    NEXT.store(MARK + SCENARIO.load(Relaxed) + 1, Relaxed);
    SCB::sys_reset()
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();
    // If somebody aborts the test, the next run has to start at the beginning.
    let index = match NEXT.swap(0, Relaxed).wrapping_sub(MARK) {
        index if index as usize <= SCENARIOS.len() => index,
        _ => 0,
    };
    SCENARIO.store(index, Relaxed);
    let Some((name, prepare)) = SCENARIOS.get(index as usize) else { succeed() };
    hprintln!("test {}", name);
    prepare();
    ucosiii::start(peripherals.SYST, CORE_CLOCK_HZ)
}

#[repr(C)]
struct Memory {
    /// Overwritten if the stack overflows and nothing prevents that.
    below: [AtomicU32; 512],
    task: Task<256>,
}

static MEMORY: Memory = Memory { below: [const { AtomicU32::new(0) }; 512], task: Task::new() };

/// The lowest address that belongs to the stack.
fn stack_base() -> usize {
    guard_base() + STACK_GUARD
}

/// The lowest address that belongs to the stack guard.
fn guard_base() -> usize {
    &raw const MEMORY.task as usize
}

/// Spawns a task in which `entry` makes the stack overflow.
fn spawn(entry: fn(), then: fn() -> !) {
    let task = MEMORY.task.spawn("test", 5, move || {
        expect_panic_then("stack overflow in task 'test'", then);
        entry();
        // It has to be noticed here at the latest.
        delay(1).unwrap();
        panic!("nothing has happened");
    });
    task.unwrap();
}

/// Like [`check_memory`], but also makes sure that this is not HardFault, at which a debugger could
/// have stopped the processor.
fn check_exception_and_memory() -> ! {
    if stacks_are_protected() && cfg!(feature = "fault-handler") {
        const MEMORY_MANAGEMENT: u32 = 4;
        const USAGE_FAULT: u32 = 6;
        // SAFETY: the register can be read at any time.
        let exception = unsafe { (*SCB::PTR).icsr.read() } & 0x1FF;
        assert_eq!(exception, if cfg!(armv8m) { USAGE_FAULT } else { MEMORY_MANAGEMENT });
    }
    check_memory()
}

/// Continues with the next scenario if the overflow did no damage, unless that was inevitable.
fn check_memory() -> ! {
    if stacks_are_protected() {
        // SAFETY: a guard consists of words that the kernel has initialised.
        let guard = unsafe { &*(guard_base() as *const [AtomicU32; STACK_GUARD / 4]) };
        let intact = MEMORY.below.iter().all(|word| word.load(Relaxed) == 0)
            && guard.iter().all(|word| word.load(Relaxed) == 0xA5A5_A5A5);
        assert!(intact, "the overflow was noticed too late");
    }
    next_scenario()
}

/// Pushes one word after the other until the last one is at `end`, and takes them off again.
#[unsafe(naked)]
extern "C" fn use_stack(end: usize) {
    naked_asm!(
        "mov    r1, sp",
        "1:",
        "push   {{r0}}",
        "cmp    sp, r0",
        "bhi    1b",
        "mov    sp, r1",
        "bx     lr",
    )
}

/// Pushes nine registers at once while the stack pointer has another value.
#[unsafe(naked)]
extern "C" fn push_with_sp(sp: usize) {
    naked_asm!(
        "mov    r1, sp",
        "mov    sp, r0",
        "push   {{r0-r7, lr}}",
        "mov    sp, r1",
        "bx     lr",
    )
}

/// Calls `f` with another stack pointer.
#[unsafe(naked)]
extern "C" fn call_with_sp(sp: usize, f: extern "C" fn()) {
    naked_asm!(
        "push   {{r4, lr}}",
        "mov    r4, sp",
        "mov    sp, r0",
        "blx    r1",
        "mov    sp, r4",
        "pop    {{r4, pc}}",
    )
}

/// Triggers interrupt A while the stack pointer has another value.
fn interrupt_with_sp(sp: usize) {
    #[unsafe(naked)]
    extern "C" fn write_with_sp(sp: usize, value: u32, register: *mut u32) {
        naked_asm!(
            "mov    r3, sp",
            "mov    sp, r0",
            "str    r1, [r2]",
            "dsb",
            "isb",
            "mov    sp, r3",
            "bx     lr",
        )
    }

    // SAFETY: this only calculates the address of a register.
    let set_pending = unsafe { (&raw const (*NVIC::PTR).ispr).cast_mut() };
    write_with_sp(sp, 1 << Irq::A.number(), set_pending.cast());
}

extern "C" fn wait() {
    delay(1).unwrap();
}

// ---- Overflows ----

fn overflow_by_code() {
    spawn(|| use_stack(guard_base() - 4 * 3), check_exception_and_memory);
}

/// If the instruction fails, the stack pointer is as before. There is space for the registers that
/// the processor saves, so nothing but the address of the fault tells what has happened.
fn overflow_by_single_instruction() {
    spawn(|| push_with_sp(stack_base() + 4 * 8), check_memory);
}

/// The processor cannot call the handler of MemoryManagement then, but that of HardFault.
fn overflow_with_interrupts_masked() {
    spawn(|| interrupt::free(|_| use_stack(guard_base() - 4 * 3)), check_memory);
}

/// The processor saves 8 words, but there is space for only 4.
fn overflow_by_interrupt() {
    Irq::A.enable(0x80, || {});
    spawn(|| interrupt_with_sp(stack_base() + 4 * 4), check_memory);
}

/// The processor makes space for 26 words, but does not write to those meant for the registers of
/// the FPU. The others would end up beyond a small guard, without touching it.
fn overflow_by_interrupt_with_fpu() {
    let skips_guard = (1..128).contains(&STACK_GUARD);
    if !stacks_are_protected() || skips_guard || !enable_fpu() {
        skip()
    }
    Irq::A.enable(0x80, || {});
    let entry = || {
        // From now on, the task counts as one that uses the FPU.
        use_fpu();
        interrupt_with_sp(stack_base() + 4 * 8);
    };
    spawn(entry, check_memory);
}

fn skip() -> ! {
    hprintln!("  skipped");
    next_scenario()
}

#[unsafe(naked)]
extern "C" fn use_fpu() {
    naked_asm!(
        ".inst.n 0xee00", // vmov s0, r0
        ".inst.n 0x0a10",
        "bx     lr",
    )
}

/// Depending on what the compiler makes of it, this can skip the guard.
fn overflow_in_kernel_call() {
    spawn(|| call_with_sp(stack_base() + 4 * 16, wait), next_scenario);
}

/// Like a function with a large array which it does not use.
fn overflow_that_skips_the_guard() {
    spawn(|| call_with_sp(guard_base() - 4 * 16, wait), next_scenario);
}

fn overflow_by_recursion() {
    #[inline(never)]
    fn recurse(depth: u32) {
        let local = black_box([depth; 4]);
        if depth == 0 {
            wait();
        } else {
            recurse(depth - 1);
        }
        black_box(local);
    }

    let task = MEMORY.task.spawn("test", 5, || {
        for depth in 0.. {
            recurse(depth);
            // Before that, a panic would be a false alarm.
            if task::current().unwrap().stack_unused() < 50 {
                expect_panic_then("stack overflow in task 'test'", next_scenario);
            }
        }
    });
    task.unwrap();
}

/// If nothing prevents the overflow, it can lead to another fault before the next context switch, but
/// must be recognised as the cause.
fn overflow_with_consequences() {
    let entry = || {
        use_stack(guard_base() - 4 * 3);
        undefined_instruction();
    };
    spawn(entry, check_memory);
}

/// An application can also set a limit for the stack of `main` and the interrupt handlers, if the
/// processor supports that. The running task has nothing to do with it.
fn overflow_of_main_stack() {
    #[cfg(not(all(mainline, armv8m)))]
    skip();
    #[cfg(all(mainline, armv8m))]
    {
        use cortex_m::register::{msp, msplim};

        #[unsafe(naked)]
        extern "C" fn allocate_16_kib() {
            naked_asm!("mov    r1, sp", "sub.w  sp, #0x4000", "mov    sp, r1", "bx     lr")
        }

        // Enough for reporting the fault.
        // SAFETY: the stack is much larger than this.
        unsafe { msplim::write(msp::read() - 0x2000) };
        Irq::A.enable(0x80, || {
            expect_panic_then("fault at 0x", next_scenario);
            allocate_16_kib();
            panic!("nothing has happened");
        });
        MEMORY.task.spawn("test", 5, || Irq::A.trigger()).unwrap();
    }
}

// ---- Other faults ----

#[unsafe(naked)]
extern "C" fn undefined_instruction() {
    naked_asm!("udf #0")
}

/// Expects a panic that tells where the undefined instruction is.
fn expect_fault() {
    struct Buffer {
        text: [u8; 32],
        length: usize,
    }

    impl Write for Buffer {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            self.text[self.length..][..text.len()].copy_from_slice(text.as_bytes());
            self.length += text.len();
            Ok(())
        }
    }

    let buffer = cortex_m::singleton!(: Buffer = Buffer { text: [0; 32], length: 0 }).unwrap();
    write!(buffer, "fault at {:#010x}", undefined_instruction as usize & !1).unwrap();
    expect_panic_then(str::from_utf8(&buffer.text[..buffer.length]).unwrap(), next_scenario);
}

fn cause_fault() {
    undefined_instruction();
}

/// The kernel has not been started yet, so there is no task whose stack could have overflowed.
fn fault_in_main() {
    expect_fault();
    cause_fault();
}

fn fault_in_task() {
    expect_fault();
    MEMORY.task.spawn("test", 5, cause_fault).unwrap();
}

/// The registers are on the main stack then.
fn fault_in_interrupt_handler() {
    expect_fault();
    Irq::A.enable(0x80, cause_fault);
    MEMORY.task.spawn("test", 5, || Irq::A.trigger()).unwrap();
}

// ---- Other uses of the MPU ----

/// What an application may want to protect with a region of its own.
#[repr(align(32))]
struct Protected([AtomicU32; 8]);
static PROTECTED: Protected = Protected([const { AtomicU32::new(0) }; 8]);

/// Uses a region of the MPU to make `PROTECTED` read-only. Skips the scenario if the kernel does not
/// use the MPU anyway.
fn protect(region: u32, enable: bool) {
    if STACK_GUARD == 0 || !has_mpu() {
        skip()
    }
    let registers: [(u32, u32); 4] = [
        (0xE000_ED98, region),
        (0xE000_ED9C, &raw const PROTECTED as u32),
        (0xE000_EDA0, 1 << 28 | 0b101 << 24 | 0b1011 << 16 | 4 << 1 | 1),
        (0xE000_ED94, if enable { 0b101 } else { 0 }),
    ];
    for (address, value) in registers {
        // SAFETY: nobody else uses the MPU yet, and the region does not contain anything else.
        unsafe { (address as *mut u32).write_volatile(value) };
    }
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
}

fn regions_of_application_stay_in_use() {
    protect(0, true);
    let task = MEMORY.task.spawn("test", 5, || {
        delay(1).unwrap();
        assert_eq!(PROTECTED.0[0].load(Relaxed), 0);
        expect_panic_then("fault at 0x", next_scenario);
        PROTECTED.0[0].store(1, Relaxed);
        cortex_m::asm::dsb();
        panic!("nothing has happened");
    });
    task.unwrap();
}

/// After a reset, the registers for the regions can contain anything.
fn arbitrary_regions_get_disabled() {
    protect(0, false);
    protect(7, false);
    let task = MEMORY.task.spawn("test", 5, || {
        delay(1).unwrap();
        PROTECTED.0[0].store(1, Relaxed);
        cortex_m::asm::dsb();
        next_scenario()
    });
    task.unwrap();
}

fn region_of_kernel_is_in_use() {
    protect(7, true);
    expect_panic_then("the kernel needs region 7 of the MPU", next_scenario);
}
