//! Which types can be shared between tasks, and which can be sent from one to another. All of this
//! is checked by the compiler: if it is wrong, this file does not compile.

use std::cell::Cell;

use ucosiii::{
    pool::{Pool, Pooled},
    sched::SchedulerLock,
    sync::{
        EventFlags, Mutex, MutexGuard, Queue, ReentrantMutex, ReentrantMutexGuard, Semaphore,
        SendError,
    },
    task::{Task, TaskHandle},
    timer::Timer,
};

macro_rules! assert_impl {
    ($trait:ident: $($type:ty),+ $(,)?) => {
        const _: () = {
            const fn check<T: $trait>() {}
            $(check::<$type>();)+
        };
    };
}

macro_rules! assert_not_impl {
    ($trait:ident: $($type:ty),+ $(,)?) => {
        $(const _: () = {
            // If the type implements the trait, both of these apply to it, and the compiler cannot
            // tell which one is meant below.
            trait Check<A> {
                const OK: () = ();
            }
            impl<T: ?Sized> Check<()> for T {}
            impl<T: ?Sized + $trait> Check<u8> for T {}
            <$type as Check<_>>::OK
        };)+
    };
}

/// Can be sent to another task, but not be shared with it.
type SendOnly = Cell<u32>;
/// Must stay where it is.
type Neither = *const u32;

assert_impl!(Sync: Semaphore, EventFlags, Timer, Task<256>, TaskHandle);
assert_impl!(Send: TaskHandle, SendError<SendOnly>);

// Passing on data requires that it can be sent. It need not be `Sync` for that.
assert_impl!(Sync: Queue<SendOnly, 1>, Pool<SendOnly, 1>);
assert_impl!(Sync: Mutex<SendOnly>, ReentrantMutex<SendOnly>);
assert_not_impl!(Sync: Queue<Neither, 1>, Pool<Neither, 1>);
assert_not_impl!(Sync: Mutex<Neither>, ReentrantMutex<Neither>);

// What belongs to the task that has locked something cannot be given to another one.
assert_not_impl!(Send: MutexGuard<u32>, ReentrantMutexGuard<u32>, SchedulerLock);

// Whoever has these, or a reference to them, also has access to the data.
assert_impl!(Send: Pooled<SendOnly>);
assert_not_impl!(Send: Pooled<Neither>);
assert_impl!(Sync: Pooled<u32>, MutexGuard<u32>, ReentrantMutexGuard<u32>);
assert_not_impl!(Sync: Pooled<SendOnly>, MutexGuard<SendOnly>, ReentrantMutexGuard<SendOnly>);
