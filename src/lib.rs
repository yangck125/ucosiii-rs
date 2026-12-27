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
//!
//! Tasks and kernel objects are `static`, so the kernel does not need a heap. Interrupt handlers
//! call the kernel like tasks do, without having to announce themselves first; calls that may
//! wait return an error there.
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
//! # Running without a microcontroller
//!
#![cfg_attr(
    not(target_os = "none"),
    doc = "On systems other than microcontrollers, the kernel runs in a simulation, see [`sim`]."
)]
#![cfg_attr(
    target_os = "none",
    doc = "On systems other than microcontrollers, the kernel runs in a simulation (module `sim`)."
)]
//! It allows testing an application, or at least the part that does not depend on hardware, with
//! `cargo test`.

#![no_std]
#![deny(unsafe_code)]
#![warn(missing_docs)]

#[cfg(not(target_os = "none"))]
extern crate std;

pub mod config;
mod critical;
mod error;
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
#[cfg(all(target_arch = "arm", target_os = "none", feature = "systick"))]
pub use port::start;
#[cfg(all(target_arch = "arm", target_os = "none"))]
pub use port::{check_stack, start_without_tick};
