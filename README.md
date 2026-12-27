# ucosiii-rs

[![crates.io](https://img.shields.io/crates/v/ucosiii-rs.svg)](https://crates.io/crates/ucosiii-rs)
[![Documentation](https://img.shields.io/docsrs/ucosiii-rs)](https://docs.rs/ucosiii-rs)
[![CI](https://github.com/yangck125/ucosiii-rs/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/yangck125/ucosiii-rs/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

A preemptive real-time kernel for Cortex-M microcontrollers, written in Rust and modelled on
[μC/OS-III](https://github.com/weston-embedded/uC-OS3).

- **Scheduling**: 64 priorities (up to 256), and time slicing among tasks of the same priority.
- **Semaphores and mutexes** with timeouts. A mutex owns the data that it protects. Priority
  inheritance works across several mutexes and through chains of waiting tasks.
- **Message queues and memory pools** pass data on, without copying it if it is large. **Event flags**
  let a task wait for several things at once.
- **Tasks** can be suspended, get another priority, and be asked to end: `cancel_wait` makes the call
  in which a task is waiting return an error. Each has a semaphore of its own.
- **Futures**: `block_on` lets a task use asynchronous drivers, while other tasks run.
- **Software timers** call a function once or periodically, and periodic ones do not drift.
- **Interrupt handlers** call the kernel like tasks do. A task that they wake runs as soon as they
  return. If required, urgent interrupts can be exempted from being masked by the kernel.
- **Safe**: applications need no `unsafe`, and no heap. On most processors, a task whose stack
  overflows is stopped before it can damage anything else.
- **Testable**: on a PC, the kernel runs in a deterministic simulation, so `cargo test` can cover
  your tasks and not only the functions they are made of.

## Example

```rust
#![no_std]
#![no_main]

use cortex_m_rt::entry;
use panic_halt as _;
use ucosiii::{
    sync::{Mutex, Semaphore},
    task::Task,
    time::{delay, ms},
};

// The number is the size of the stack in 32-bit words.
static PRODUCER: Task<256> = Task::new();
static CONSUMER: Task<256> = Task::new();

static ITEMS: Semaphore = Semaphore::new(0);
static TOTAL: Mutex<u32> = Mutex::new(0);

fn producer() -> ucosiii::Result<()> {
    loop {
        ITEMS.signal()?;
        delay(ms(200))?;
    }
}

fn consumer() -> ucosiii::Result<()> {
    loop {
        ITEMS.wait()?;
        *TOTAL.lock()? += 1;
    }
}

#[entry]
fn main() -> ! {
    let peripherals = cortex_m::Peripherals::take().unwrap();

    // Priority 0 is the most urgent.
    PRODUCER.spawn("producer", 15, producer).unwrap();
    CONSUMER.spawn("consumer", 10, consumer).unwrap();

    // The second argument is the frequency of the processor clock.
    ucosiii::start(peripherals.SYST, 16_000_000)
}
```

```toml
[dependencies]
ucosiii-rs = "0.5"
cortex-m = "0.7"
cortex-m-rt = "0.7"
panic-halt = "1"

# Without any optimisation, tasks need several times as much stack.
[profile.dev]
opt-level = 1
```

[`examples/stm32f401`](examples/stm32f401) is a complete project for the Nucleo-F401RE, which you
can copy and adapt. With [probe-rs](https://probe.rs) installed and the board connected:

```bash
cd examples/stm32f401
cargo run --release --bin blink                # two tasks
cargo run --release --bin producer_consumer    # a semaphore
cargo run --release --bin priority_inversion   # a mutex with priority inheritance
cargo run --release --bin serial_lines         # a queue, a pool, event flags and a timer
```

If you know μC/OS-III, the page
[`coming_from_c`](https://docs.rs/ucosiii-rs/latest/ucosiii/coming_from_c/index.html) of the
documentation lists what corresponds to its functions. You can also search for the names you are used
to: `OSSemPend` leads to `Semaphore::wait`, for example.

## What to know

- **Stack size.** A task that only waits needs 30 to 50 words, depending on what for, and 34 more if
  it uses the FPU. If the kernel is compiled without optimisation, it needs up to 240.
  `TaskHandle::stack_unused` tells how much of its stack a task has never used.
- **Stack overflow** causes a panic which names the task. On most processors, that happens before other
  data gets overwritten:
  - Cortex-M33 and its successors check the stack pointer themselves.
  - On Cortex-M3, M4 and M7, the kernel uses the MPU, if there is one, to protect 32 bytes in front of
    the stack of the running task. A function with a large array that it hardly uses can skip them;
    `UCOSIII_STACK_GUARD` makes that less likely.
  - Otherwise, the overflow is only noticed at the next context switch. This applies to all chips
    with a Cortex-M0, M0+ or M23.
- **Sleep.** When no task is ready, the processor waits for an interrupt with `wfi`. If this makes
  your debugger lose the connection to an STM32, set `DBG_SLEEP` in `DBGMCU_CR`; probe-rs does so by
  itself.
- **Exceptions.** The kernel defines the handlers of `PendSV` and `SysTick`. To use another timer for
  the ticks, disable the default feature `systick`, start the kernel with `start_without_tick`, and
  call `time::tick` from the interrupt handler of that timer.
- **Faults** cause a panic as well, since the kernel also defines the handlers of `HardFault` and,
  depending on the processor, `MemoryManagement` or `UsageFault`. To handle them yourself, disable the
  default feature `fault-handler`, and call `ucosiii::check_stack` in your handler of `HardFault`,
  which is where stack overflows lead then.
- **MPU.** On Cortex-M3, M4 and M7, the kernel uses region 7. Your application can use the others, but
  has to enable the MPU before it starts the kernel, see `config::STACK_GUARD`.
- **Several cores.** Only one of them can use the kernel.
- **Interrupts are masked** while the kernel updates its data. How long that takes depends on the
  number of tasks that are sleeping, or waiting for the same object, and on the number of timers that
  are running, as all these are in sorted lists. It also depends on the size of messages, which are
  copied into and out of queues. Send large ones as a `Pooled` buffer, which is just a reference.

The [changelog](CHANGELOG.md) describes what has changed since version 0.1, and how to migrate.

## Configuration

Settings are environment variables at compile time, so an application can have its own without
modifying the kernel. Put them into its `.cargo/config.toml`:

```toml
[env]
UCOSIII_TICK_HZ = "100"
```

| Variable | Default | |
|---|---|---|
| `UCOSIII_TICK_HZ` | 1000 | Ticks per second |
| `UCOSIII_PRIORITY_LEVELS` | 64 | Number of priorities, up to 256 |
| `UCOSIII_TIME_SLICE` | 10 | Ticks until another task of the same priority gets its turn; 0 for never |
| `UCOSIII_STACK_GUARD` | 32 | Bytes in front of every stack that the MPU of a Cortex-M3, M4 or M7 protects: 32, 64, 128, 256, or 0 for none |
| `UCOSIII_IRQ_CEILING` | 0 | If not 0, interrupts more urgent than this are never masked, but must not call the kernel; see `config::IRQ_CEILING`. Not for Cortex-M0, M0+ and M23 |

| Feature | Default | |
|---|---|---|
| `systick` | yes | Use SysTick for the ticks |
| `fault-handler` | yes | Turn faults, among them stack overflows, into panics that tell the cause |
| `defmt` | no | Implement `defmt::Format` for errors, states and handles |
| `embedded-hal` | no | Provide `time::Delay`, which implements the delays of `embedded-hal` 1.0 |

The minimum supported version of Rust is 1.88.

## Supported processors

| | Target | Tested in QEMU | Tested on hardware |
|---|---|---|---|
| Cortex-M0, M0+ | `thumbv6m-none-eabi` | yes | no |
| Cortex-M3 | `thumbv7m-none-eabi` | yes | no |
| Cortex-M4 | `thumbv7em-none-eabi`, `…eabihf` | yes | version 0.1 only, on a Nucleo-F401RE |
| Cortex-M7 | `thumbv7em-none-eabi`, `…eabihf` | yes | no |
| Cortex-M23 | `thumbv8m.base-none-eabi` | on a Cortex-M33, as QEMU does not have an M23 | no |
| Cortex-M33 | `thumbv8m.main-none-eabi`, `…eabihf` | yes | no |

The tests cover chips with and without FPU and MPU, and both the secure and the non-secure state of
chips with TrustZone. A Cortex-M55 or M85 should work like a Cortex-M33.

If you run [the tests](#testing) on hardware, please tell how it went.

## Speed

Number of instructions, as counted by `cargo bench` in QEMU:

| | Cortex-M0 | Cortex-M4F | Cortex-M33F |
|---|---|---|---|
| Signal a semaphore and take it | 35 | 30 | 28 |
| Lock a mutex and unlock it | 61 | 46 | 46 |
| Send a message and receive it | 57 | 43 | 43 |
| Signal, until a more urgent task runs | 217 | 150 | 142 |
| Interrupt, until the task that it wakes runs | 250 | 184 | 178 |
| Tick, if nothing is to be done | 118 | 76 | 77 |

## Testing

Tests of an application can use the same simulation as those of the kernel, see the module
[`sim`](https://docs.rs/ucosiii-rs/latest/x86_64-unknown-linux-gnu/ucosiii/sim/index.html). Time only
passes when all tasks are waiting, so this finishes at once, and always with the same result:

```rust
use ucosiii::{sim, sync::Semaphore, time};

static NEVER: Semaphore = Semaphore::new(0);

#[test]
fn times_out() {
    sim::run(10, || {
        assert_eq!(NEVER.wait_timeout(500), Err(ucosiii::Error::Timeout));
        assert_eq!(time::now(), 500);
    });
}
```

To test the kernel itself:

```bash
cargo test                    # in the simulation, including random operations with random interrupts
cd qemu && cargo test         # on an emulated Cortex-M4F, requires qemu-system-arm
cd qemu && cargo bench        # count instructions, and measure use of the stack
tools/check.sh                # all of it in all configurations, and formatting, lints and documentation
```

With `--target`, the tests in `qemu` run on another processor:

```bash
cd qemu && cargo test --release --target thumbv6m-none-eabi
```

They are also meant to run on real ones, although nobody has tried that yet. For a Nucleo-F401RE, this
requires [probe-rs](https://probe.rs) 0.25 or newer. To add another board, see `qemu/build.rs`.

```bash
cd qemu && BOARD=nucleo-f401re cargo test --release
```

`tools/install-toolchain.sh` installs the required Rust toolchain into the directory `.toolchain`,
without touching the one you have. `source tools/env.sh` makes the current shell use it.

GitHub Actions runs all checks for every push and pull request, and also looks for undefined
behaviour with [Miri](https://github.com/rust-lang/miri).

## Structure

```
src/
├── kernel.rs        the scheduler, and every change of the state of a task
├── ready.rs         the queue of ready tasks
├── list.rs          the linked list that all queues are made of
├── tcb.rs           the task control block
├── critical.rs      the kernel lock, and the cells that it protects
├── waiters.rs       hands data over to waiting tasks
├── future.rs        runs futures
├── task.rs, sync/, pool.rs, time.rs, timer.rs, sched.rs, config.rs, error.rs     the API
└── port/            what depends on the processor: arm/, and sim.rs for the simulation
tests/               tests in the simulation
qemu/                tests and benchmarks on emulated processors
examples/stm32f401/  examples for the Nucleo-F401RE
tools/               scripts for development
```

## Contributing

Contributions are welcome! Please feel free to submit issues and pull requests.

## License

This project is licensed under the Apache-2.0 License - see the [LICENSE](LICENSE) file for details.

## Acknowledgments

- [μC/OS-III](https://github.com/weston-embedded/uC-OS3), the original in C. This is an independent
  project, which is not affiliated with Weston Embedded Solutions, Silicon Labs or Micriμm.
- [cortex-m](https://github.com/rust-embedded/cortex-m) and cortex-m-rt, which provide access to the
  processor and start the program.
