//! What the kernel needs from the processor.
//!
//! A port provides
//!
//! - [`mask`] and [`unmask`] with the type [`Mask`], to keep interrupt handlers out;
//! - [`in_isr`], whether an interrupt handler is active;
//! - [`pend_switch`], which requests a switch to `SWITCH.next` that takes place as soon as no
//!   interrupt handler is active and interrupts are not masked, and [`barrier`], which returns
//!   after that has happened;
//! - [`init_context`] and [`RESERVED_WORDS`], to set up the stack of a new task.

#[cfg(all(target_arch = "arm", target_os = "none"))]
mod armv7m;
#[cfg(all(target_arch = "arm", target_os = "none", feature = "systick"))]
pub use armv7m::start;
#[cfg(all(target_arch = "arm", target_os = "none"))]
pub(crate) use armv7m::*;
#[cfg(all(target_arch = "arm", target_os = "none"))]
pub use armv7m::{check_stack, start_without_tick};

#[cfg(not(target_os = "none"))]
pub mod sim;
#[cfg(not(target_os = "none"))]
pub(crate) use sim::*;

#[cfg(all(target_os = "none", not(all(target_arch = "arm", target_has_atomic = "32"))))]
compile_error!("ucosiii-rs supports Cortex-M3, M4 and M7, and hosts with an operating system");

/// Runs a task given the address of its entry closure.
type Entry = unsafe extern "C-unwind" fn(*mut ()) -> !;
