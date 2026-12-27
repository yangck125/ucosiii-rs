//! A preemptive real-time kernel for Cortex-M microcontrollers, modelled on μC/OS-III.
//!
//! - [`task`]: tasks with fixed priorities, of which the most urgent one that is ready runs.
//!   Tasks of the same priority take turns.
//! - [`sync`]: semaphores, mutexes with priority inheritance, message queues and event flags.
//! - [`pool`]: memory pools.
//! - [`time`]: delays, and conversion of times to ticks.
//! - [`timer`]: functions that are called later, or periodically.
//! - [`sched`]: the scheduler lock.
//! - [`config`]: settings that can be overridden at build time.
//! - [`coming_from_c`]: where to find the functions of μC/OS-III.
//!
//! Tasks and kernel objects are `static`, so the kernel does not need a heap.
//!
//! ```no_run
//! use ucosiii::{sync::Semaphore, task::Task, time::{delay, ms}};
//!
//! static BUTTON_TASK: Task<256> = Task::new();
//! static BUTTON_PRESSED: Semaphore = Semaphore::new(0);
//!
//! /// To be called from the interrupt handler.
//! fn on_button_interrupt() {
//!     // The task runs as soon as the handler returns, unless a more urgent one is busy.
//!     let _ = BUTTON_PRESSED.signal();
//! }
//!
//! fn button_task() -> ucosiii::Result<()> {
//!     loop {
//!         BUTTON_PRESSED.wait()?;
//!         // react to it, but not more often than this
//!         delay(ms(50))?;
//!     }
//! }
//!
//! # fn start_kernel() {}
//! fn main() {
//!     BUTTON_TASK.spawn("button", 5, button_task).unwrap();
//!     // On a microcontroller: ucosiii::start(peripherals.SYST, CORE_CLOCK_HZ)
//!     # start_kernel()
//! }
//! ```
//!
//! # What an application needs
//!
//! - A vector table and startup code, which the crate [`cortex-m-rt`] provides. The kernel defines the
//!   handlers of the exceptions `PendSV`, `SysTick` and `HardFault`, and depending on the processor,
//!   also that of `MemoryManagement` or `UsageFault`.
//! - A panic handler.
//! - The frequency of the processor clock, for `start`. To use another timer than SysTick for the
//!   ticks, start the kernel with `start_without_tick` and call [`time::tick`] from its interrupt
//!   handler.
//!
//! # Interrupt handlers
//!
//! They call the kernel like tasks do, without having to announce themselves first. Calls that may wait
//! return an error there. There are three exceptions:
//!
//! - Handlers of `NonMaskableInt` and `HardFault` must not call the kernel, as nothing keeps them from
//!   interrupting it.
//! - The same applies to interrupts that are more urgent than [`config::IRQ_CEILING`], if that is set.
//!   The kernel notices this and panics.
//! - If the chip has several cores, only one of them can use the kernel.
//!
//! # Features
//!
//! - `systick` (default): provides `start`, which uses SysTick for the ticks.
//! - `fault-handler` (default): turns faults of the processor, among them stack overflows, into panics
//!   that tell the cause. If an application has its own handlers, it has to disable this.
//! - `defmt`: implements `defmt::Format` for errors, states and handles.
//! - `embedded-hal`: provides `time::Delay` for drivers that are based on [`embedded-hal`].
//!
//! [`cortex-m-rt`]: https://docs.rs/cortex-m-rt
//! [`embedded-hal`]: https://docs.rs/embedded-hal
//!
//! # Running without a microcontroller
//!
#![cfg_attr(
    not(target_os = "none"),
    doc = "On systems other than microcontrollers, the kernel runs in a simulation, see [`sim`]."
)]
#![cfg_attr(
    target_os = "none",
    doc = "On systems other than microcontrollers, the kernel runs in a simulation, see the module [`sim`](https://docs.rs/ucosiii-rs/latest/x86_64-unknown-linux-gnu/ucosiii/sim/index.html)."
)]
//! It allows testing an application, or at least the part that does not depend on hardware, with
//! `cargo test`.

#![no_std]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![deny(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]

#[cfg(not(target_os = "none"))]
extern crate std;

#[macro_use]
mod fmt;

pub mod coming_from_c;
pub mod config;
mod critical;
#[cfg(feature = "embedded-hal")]
mod delay;
mod error;
mod future;
mod kernel;
mod list;
pub mod pool;
mod port;
mod ready;
pub mod sched;
pub mod sync;
pub mod task;
mod tcb;
pub mod time;
pub mod timer;
mod waiters;

pub use error::{Error, Result};
#[cfg(not(target_os = "none"))]
pub use port::sim;
#[cfg(all(cortex_m, feature = "systick"))]
pub use port::start;
#[cfg(cortex_m)]
pub use port::{check_stack, start_without_tick};
