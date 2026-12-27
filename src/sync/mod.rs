//! Synchronisation between tasks, and between interrupt handlers and tasks.
//!
//! | | in tasks | in interrupt handlers |
//! |---|---|---|
//! | [`Semaphore::signal`], [`EventFlags::set`] and [`clear`](EventFlags::clear) | yes | yes |
//! | everything called `try_…`, except for mutexes | yes | yes |
//! | [`Semaphore::wait`] and everything else that may wait | yes | no |
//! | [`Mutex`], [`ReentrantMutex`] | yes | no |
//!
//! Waiting tasks are served in order of priority, and first come, first served within the same
//! priority. A wait fails if its timeout expires, or if somebody
//! [cancels](crate::task::TaskHandle::cancel_wait) it.
//!
//! All objects are meant to be `static`: calls that may wait take `&'static self`, which is what
//! allows the kernel to refer to them without allocation or reference counting.

mod flags;
mod mutex;
mod queue;
mod semaphore;

pub use flags::{EventFlags, Until};
pub(crate) use mutex::RawMutex;
pub use mutex::{Mutex, MutexGuard, ReentrantMutex, ReentrantMutexGuard};
pub use queue::{Queue, SendError};
pub use semaphore::Semaphore;
