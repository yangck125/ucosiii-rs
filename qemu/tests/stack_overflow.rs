//! What happens when a stack overflows, or when there is another fault. Most scenarios end with a
//! panic, and the next one begins after a reset.
//!
//! If the processor has an MPU, the kernel uses it to prevent damage. Otherwise, or if something
//! skips the protected area, it notices the overflow at the next context switch.

#![no_std]
#![no_main]

use core::{
    arch::naked_asm,
    fmt::{self, Write},
    hint::black_box,
    str,
    sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed},
};

use cortex_m::{
    Peripherals,
    interrupt::{self, InterruptNumber},
    peripheral::{
        MPU, SCB,
        scb::{Exception, VectActive},
    },
};
use cortex_m_rt::entry;
use cortex_m_semihosting::hprintln;
use qemu_tests::{Irq, enable_fpu, expect_panic_then, has_mpu, succeed};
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
    ("fault_in_task", fault_in_task),
    ("fault_in_interrupt_handler", fault_in_interrupt_handler),
    ("regions_of_application_stay_in_use", regions_of_application_stay_in_use),
    ("arbitrary_regions_get_disabled", arbitrary_regions_get_disabled),
    ("region_of_kernel_is_in_use", region_of_kernel_is_in_use),
];

/// Not cleared by a reset, but by QEMU when it starts.
#[unsafe(link_section = ".uninit.SCENARIO")]
static SCENARIO: AtomicUsize = AtomicUsize::new(0);

fn next_scenario() -> ! {
    SCENARIO.fetch_add(1, Relaxed);
    SCB::sys_reset()
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();
    let Some((name, prepare)) = SCENARIOS.get(SCENARIO.load(Relaxed)) else { succeed() };
    hprintln!("test {}", name);
    prepare();
    ucosiii::start(peripherals.SYST, 150_000)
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
    if has_mpu() && STACK_GUARD != 0 && cfg!(feature = "fault-handler") {
        let expected = VectActive::Exception(Exception::MemoryManagement);
        assert!(SCB::vect_active() == expected);
    }
    check_memory()
}

/// Continues with the next scenario if the overflow did no damage, unless that was inevitable.
fn check_memory() -> ! {
    if has_mpu() && STACK_GUARD != 0 {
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
    naked_asm!("mov    r1, sp", "mov    sp, r0", "push   {{r1-r9}}", "mov    sp, r1", "bx     lr",)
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

/// Triggers an interrupt while the stack pointer has another value.
#[unsafe(naked)]
extern "C" fn interrupt_with_sp(sp: usize, irq: u32) {
    naked_asm!(
        "mov    r2, sp",
        "mov    sp, r0",
        "movw   r3, #0xEF00", // STIR, the software trigger interrupt register
        "movt   r3, #0xE000",
        "str    r1, [r3]",
        "dsb",
        "isb",
        "mov    sp, r2",
        "bx     lr",
    )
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
    let entry = || interrupt_with_sp(stack_base() + 4 * 4, Irq::A.number().into());
    spawn(entry, check_memory);
}

/// The processor makes space for 26 words, but does not write to those meant for the registers of
/// the FPU. The others would end up beyond a small guard, without touching it.
fn overflow_by_interrupt_with_fpu() {
    if STACK_GUARD < 128 || !has_mpu() || !enable_fpu() {
        hprintln!("  skipped");
        next_scenario()
    }
    Irq::A.enable(0x80, || {});
    let entry = || {
        // From now on, the task counts as one that uses the FPU.
        use_fpu();
        interrupt_with_sp(stack_base() + 4 * 8, Irq::A.number().into());
    };
    spawn(entry, check_memory);
}

#[unsafe(naked)]
extern "C" fn use_fpu() {
    naked_asm!(".fpu fpv4-sp-d16", "vmov s0, r0", "bx lr")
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

/// Uses a region of the MPU to make `PROTECTED` read-only. Skips the scenario if there is no MPU.
fn protect(region: u32, enable: bool) {
    if !has_mpu() || STACK_GUARD == 0 {
        hprintln!("  skipped");
        next_scenario()
    }
    // SAFETY: nobody else uses the MPU yet, and the region does not contain anything else.
    unsafe {
        let mpu = &*MPU::PTR;
        mpu.rnr.write(region);
        mpu.rbar.write(&raw const PROTECTED as u32);
        mpu.rasr.write(1 << 28 | 0b101 << 24 | 0b1011 << 16 | 4 << 1 | 1);
        mpu.ctrl.write(if enable { 0b101 } else { 0 });
    }
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
}

fn regions_of_application_stay_in_use() {
    protect(0, true);
    let task = MEMORY.task.spawn("test", 5, || {
        delay(1).unwrap();
        assert_eq!(PROTECTED.0[0].load(Relaxed), 0);
        expect_panic_then("fault at 0x0000", next_scenario);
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
