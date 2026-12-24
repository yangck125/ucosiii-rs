//! Synchronisation between tasks, and between interrupt handlers and tasks.
//!
//! | | in tasks | in interrupt handlers |
//! |---|---|---|
//! | [`Semaphore::signal`], [`Semaphore::try_wait`] | yes | yes |
//! | [`Semaphore::wait`] and everything else that may wait | yes | no |
//! | [`Mutex`], [`ReentrantMutex`] | yes | no |
//!
//! Waiting tasks are served in order of priority, and first come, first served within the same
//! priority. All objects are meant to be `static`: calls that may wait take `&'static self`,
//! which is what allows the kernel to refer to them without allocation or reference counting.

mod mutex;
mod semaphore;

pub(crate) use mutex::RawMutex;
pub use mutex::{Mutex, MutexGuard, ReentrantMutex, ReentrantMutexGuard};
pub use semaphore::Semaphore;
