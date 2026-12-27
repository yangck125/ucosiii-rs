# ucosiii-rs

[![CI](https://github.com/yangck125/ucosiii-rs/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/yangck125/ucosiii-rs/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-ARM%20Cortex--M-orange.svg)](https://developer.arm.com/Processors)
[![Rust](https://img.shields.io/badge/rust-no__std-red.svg)](https://doc.rust-lang.org/reference/names/preludes.html#the-no_std-attribute)

A preemptive real-time kernel for Cortex-M microcontrollers, written in Rust and modelled on
[μC/OS-III](https://github.com/weston-embedded/uC-OS3).

- **Scheduling**: 64 priorities (up to 256), and time slicing among tasks of the same priority.
- **Semaphores and mutexes** with timeouts. A mutex owns the data that it protects. Priority
  inheritance works across several mutexes and through chains of waiting tasks.
- **Message queues and memory pools** pass data on, without copying it if it is large. **Event flags**
  let a task wait for several things at once.
- **Tasks** can be suspended, get another priority, and be asked to end: `cancel_wait` makes the call
  in which a task is waiting return an error.
- **Software timers** call a function once or periodically, and periodic ones do not drift.
- **Interrupt handlers** call the kernel like tasks do. A task that they wake runs as soon as they
  return. If required, urgent interrupts can be exempted from being masked by the kernel.
- **Safe**: applications need no `unsafe`, and no heap. The MPU stops a task whose stack overflows
  before it can damage anything else.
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
ucosiii-rs = { git = "https://github.com/yangck125/ucosiii-rs" }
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

If you know μC/OS-III, search the documentation (`cargo doc --open --target thumbv7em-none-eabihf`)
for the names you are used to: `OSSemPend` leads to `Semaphore::wait`, for example.

## What to know

- **Stack size.** A task that only waits needs 30 to 50 words, depending on what for, and 34 more if
  it uses the FPU. If the kernel is compiled without optimisation, it needs up to 220.
  `TaskHandle::stack_unused` tells how much of its stack a task has never used.
- **Stack overflow** causes a panic which names the task. If the chip has an MPU, that happens before
  other data gets overwritten, as the kernel protects 32 bytes in front of the stack of the running
  task. A function with a large array that it hardly uses can skip them; `UCOSIII_STACK_GUARD` makes
  that less likely. Then, or without an MPU, the overflow is only noticed at the next context switch.
- **Sleep.** When no task is ready, the processor waits for an interrupt with `wfi`. If this makes
  your debugger lose the connection to an STM32, set `DBG_SLEEP` in `DBGMCU_CR`; probe-rs does so by
  itself.
- **Exceptions.** The kernel defines the handlers of `PendSV` and `SysTick`. To use another timer for
  the ticks, disable the default feature `systick`, start the kernel with `start_without_tick`, and
  call `time::tick` from the interrupt handler of that timer.
- **Faults** cause a panic as well, since the kernel also defines the handlers of `HardFault` and
  `MemoryManagement`. To handle them yourself, disable the default feature `fault-handler`, and call
  `ucosiii::check_stack` in your handler of `HardFault`, which is where stack overflows lead then.
- **MPU.** The kernel uses region 7. Your application can use the others, but has to enable the MPU
  before it starts the kernel, see `config::STACK_GUARD`.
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
| `UCOSIII_STACK_GUARD` | 32 | Bytes in front of every stack that the MPU protects: 32, 64, 128, 256, or 0 for none |
| `UCOSIII_IRQ_CEILING` | 0 | If not 0, interrupts more urgent than this are never masked, but must not call the kernel; see `config::IRQ_CEILING` |

| Feature | Default | |
|---|---|---|
| `systick` | yes | Use SysTick for the ticks |
| `fault-handler` | yes | Turn faults, among them stack overflows, into panics that tell the cause |
| `defmt` | no | Implement `defmt::Format` for errors and task states |

## Supported processors

| | Tested in QEMU | Tested on hardware |
|---|---|---|
| Cortex-M3 | yes | no |
| Cortex-M4, with and without use of the FPU | yes | version 0.1 only, on a Nucleo-F401RE |
| Cortex-M7 | yes | no |

The tests in QEMU cover chips with and without an MPU. Cortex-M0, M23 and M33 are not supported.

## Testing

Tests of an application can use the same simulation as those of the kernel, see `ucosiii::sim`. Time
only passes when all tasks are waiting, so this finishes at once, and always with the same result:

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
cd qemu && cargo test         # on emulated processors, requires qemu-system-arm
cd qemu && cargo bench        # count instructions, and measure use of the stack
tools/check.sh                # all of it in all configurations, and formatting, lints and documentation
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
├── task.rs, sync/, pool.rs, time.rs, timer.rs, sched.rs, config.rs, error.rs     the API
└── port/            what depends on the processor: armv7m.rs, and sim.rs for the simulation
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

- [Micriμm μC/OS-III](https://github.com/weston-embedded/uC-OS3) - Original C implementation
- [cortex-m](https://github.com/rust-embedded/cortex-m) - Low-level ARM Cortex-M support
