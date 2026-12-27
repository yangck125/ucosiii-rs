//! Running futures in a task.

#![allow(unsafe_code)]

use core::{
    pin::pin,
    ptr,
    task::{Context, Poll, RawWaker, RawWakerVTable, Waker},
};

use crate::{
    critical,
    error::{Error, Result},
    kernel, port,
    tcb::{TaskRef, Tcb, Wake},
    time::{self, Ticks},
};

/// Runs a future until it is ready. While it is waiting, other tasks can run.
///
/// This lets a task use asynchronous drivers, for example those of [Embassy], like ordinary
/// functions:
///
/// ```no_run
/// use ucosiii::task::block_on;
///
/// # struct Uart;
/// # impl Uart { async fn read(&mut self) -> u8 { 0 } }
/// fn receiver(mut uart: Uart) -> ucosiii::Result<()> {
///     loop {
///         let byte = block_on(uart.read())?;
///         // process it
///     }
/// }
/// ```
///
/// The waker that the future gets can be used by interrupt handlers and other tasks. If the wait is
/// [cancelled](crate::task::TaskHandle::cancel_wait), this drops the future and fails with
/// [`Error::Cancelled`].
///
/// [Embassy]: https://embassy.dev
pub fn block_on<F: Future>(future: F) -> Result<F::Output> {
    run(future, None)
}

/// Like [`block_on`], but if the future is not ready within `ticks`, drops it and fails with
/// [`Error::Timeout`]. With 0, it is only polled once, and the error is [`Error::WouldBlock`].
pub fn block_on_timeout<F: Future>(future: F, ticks: Ticks) -> Result<F::Output> {
    run(future, Some(ticks))
}

fn run<F: Future>(future: F, timeout: Option<Ticks>) -> Result<F::Output> {
    if port::in_isr() {
        return Err(Error::InIsr);
    }
    let start = time::now();
    let task = critical::with(kernel::current);
    let waker = waker(task);
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);

    let outer = critical::with(|cs| task.wake.replace(cs, Wake::No));
    let result = loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            break Ok(output);
        }
        let left = timeout.map(|ticks| ticks.saturating_sub(time::now().wrapping_sub(start)));
        // Waiting would not notice that no time is left if the future has woken itself.
        let waited = match (timeout, left) {
            (Some(0), _) => Err(Error::WouldBlock),
            (_, Some(0)) => Err(Error::Timeout),
            _ => kernel::wait_for_waker(left),
        };
        if let Err(error) = waited {
            break Err(error);
        }
    };
    // If this was called while polling another future, that may have been the one to be woken.
    let after = if let Wake::Irrelevant = outer { Wake::Irrelevant } else { Wake::Yes };
    critical::with(|cs| task.wake.set(cs, after));
    result
}

/// Returns a waker for the future that `task` is running.
fn waker(task: TaskRef) -> Waker {
    static VTABLE: RawWakerVTable =
        RawWakerVTable::new(|task| RawWaker::new(task, &VTABLE), wake, wake, |_| {});

    unsafe fn wake(task: *const ()) {
        // SAFETY: the pointer comes from below.
        kernel::wake(unsafe { &*task.cast::<Tcb>() });
    }

    // SAFETY: the functions do what is expected of them. They can be called from anywhere, and the
    // pointer is valid forever.
    unsafe { Waker::new(ptr::from_ref(task).cast(), &VTABLE) }
}
