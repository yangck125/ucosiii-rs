//! What the kernel needs from the processor.
//!
//! A port provides
//!
//! - [`mask`] and [`unmask`] with the type [`Mask`], to keep interrupt handlers out;
//! - [`in_isr`], whether an interrupt handler is active;
//! - [`pend_switch`], which requests a switch to `SWITCH.next` that takes place as soon as no
//!   interrupt handler is active and interrupts are not masked, and [`barrier`], which returns
//!   after that has happened;
//! - [`init_context`] and [`RESERVED_WORDS`], to set up the stack of a new task;
//! - `busy_wait`, for delays that are too short for a context switch.

#[cfg(cortex_m)]
mod arm;
#[cfg(all(cortex_m, feature = "systick"))]
pub use arm::start;
#[cfg(cortex_m)]
pub(crate) use arm::*;
#[cfg(cortex_m)]
pub use arm::{check_stack, start_without_tick};

#[cfg(not(target_os = "none"))]
pub mod sim;
#[cfg(not(target_os = "none"))]
pub(crate) use sim::*;

#[cfg(all(target_os = "none", not(cortex_m)))]
compile_error!("the kernel supports Cortex-M processors, and hosts with an operating system");

/// Runs a task given the address of its entry closure.
type Entry = unsafe extern "C-unwind" fn(*mut ()) -> !;
