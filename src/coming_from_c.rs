//! Where to find what the functions of μC/OS-III do. There is no code here.
//!
//! Tasks and kernel objects are `static`, and created at compile time. So there is nothing to
//! initialise, and objects cannot be deleted. Functions return a [`Result`](crate::Result) instead of
//! taking a pointer to an error code, and what is an option of a function in C is usually a function
//! of its own here.
//!
//! # Differences that are easy to miss
//!
//! - **A timeout of 0** means not to wait at all. To wait for as long as necessary, call the function
//!   without a timeout.
//! - **A time slice of 0** means that it is not limited, instead of standing for the default.
//! - The kernel does not reserve any priorities. Apart from that, they are the same: 0 is the most
//!   urgent, and several tasks can share one.
//! - A task may return, and can be spawned again after that.
//! - A mutex contains the data that it protects, and unlocks itself when the guard is dropped.
//! - Interrupt handlers do not tell the kernel when they begin and end, and need no assembly.
//!
//! # Tasks
//!
//! | μC/OS-III | Here |
//! |---|---|
//! | `OSTaskCreate` | [`Task::spawn`]. The stack is part of the [`Task`], and the argument part of the closure |
//! | `OSTaskDel` | return from the task, or [`TaskHandle::delete`] |
//! | `OSTaskChangePrio` | [`TaskHandle::set_priority`] |
//! | `OSTaskSuspend`, `OSTaskResume` | [`TaskHandle::suspend`], [`TaskHandle::resume`] |
//! | `OSTaskTimeQuantaSet`, `OSSchedRoundRobinCfg` | [`TaskHandle::set_time_slice`], [`config::TIME_SLICE`] |
//! | `OSSchedRoundRobinYield` | [`task::yield_now`] |
//! | `OSTaskStkChk` | [`TaskHandle::stack_unused`] |
//! | `OSTaskSemPend` | [`task::wait_signal`], [`task::wait_signal_timeout`], [`task::try_wait_signal`] |
//! | `OSTaskSemPost` | [`TaskHandle::signal`] |
//! | `OSTaskSemSet` | to set it to 0, call [`task::try_wait_signal`] until it fails |
//! | `OSTaskQPend`, `OSTaskQPost` etc. | a [`Queue`] from which only this task receives |
//! | `OSTaskRegSet`, `OSTaskRegGet`, thread-local storage | variables of the task's closure |
//! | `OS…PendAbort`, for all kinds of objects | [`TaskHandle::cancel_wait`] |
//!
//! # Time
//!
//! | μC/OS-III | Here |
//! |---|---|
//! | `OSTimeDly`, `OSTimeDlyHMSM` | [`time::delay`], with [`time::hmsm`] or [`time::ms`] for the conversion |
//! | `OS_OPT_TIME_PERIODIC`, `OS_OPT_TIME_MATCH` | [`time::delay_until`] |
//! | `OSTimeDlyResume` | [`TaskHandle::cancel_delay`] |
//! | `OSTimeGet` | [`time::now`] |
//! | `OSTimeSet` | keep the difference between the [ticks](time::now) and your time in a variable |
//! | `OSTimeTick`, `OSTimeDynTick` | [`time::tick`], [`time::advance`]. Only needed with `start_without_tick` |
//!
//! # Semaphores and mutexes
//!
//! | μC/OS-III | Here |
//! |---|---|
//! | `OSSemPend` | [`Semaphore::wait`], [`Semaphore::wait_timeout`], [`Semaphore::try_wait`] |
//! | `OSSemPost` | [`Semaphore::signal`] |
//! | `OSSemSet` | [`Semaphore::set`] |
//! | `OSMutexPend` | [`Mutex::lock`], [`Mutex::lock_timeout`], [`Mutex::try_lock`] |
//! | `OSMutexPost` | drop the [`MutexGuard`] |
//! | locking a mutex repeatedly | [`ReentrantMutex`] |
//!
//! # Message queues, event flags and memory
//!
//! | μC/OS-III | Here |
//! |---|---|
//! | `OSQPend` | [`Queue::recv`], [`Queue::recv_timeout`], [`Queue::try_recv`] |
//! | `OSQPost` | [`Queue::try_send`]. There is also [`Queue::send`], which waits for space |
//! | `OSQPost` with `OS_OPT_POST_LIFO` | [`Queue::try_send_front`] |
//! | `OSQFlush` | call [`Queue::try_recv`] until it fails |
//! | `OSFlagPend` | [`EventFlags::wait`] with a condition, see [`Until`] |
//! | `OSFlagPendGetFlagsRdy` | the result of [`EventFlags::wait`] |
//! | `OSFlagPost` | [`EventFlags::set`], [`EventFlags::clear`] |
//! | `OSMemGet` | [`Pool::try_get`]. There is also [`Pool::get`], which waits until something is returned |
//! | `OSMemPut` | drop the [`Pooled`] |
//!
//! # Timers
//!
//! | μC/OS-III | Here |
//! |---|---|
//! | `OSTmrStart` | [`Timer::start_once`], [`Timer::start_periodic`] |
//! | `OSTmrSet` | start the timer again with other times |
//! | `OSTmrStop` | [`Timer::stop`] |
//! | `OSTmrRemainGet`, `OSTmrStateGet` | [`Timer::remaining`], which is `None` if the timer is not running |
//! | the timer task | a task of yours that calls [`timer::run`] |
//!
//! # The kernel
//!
//! | μC/OS-III | Here |
//! |---|---|
//! | `OSInit`, `OSStart` | `start`, or `start_without_tick`, which do not return |
//! | `OSIntEnter`, `OSIntExit`, `OSSched` | not needed |
//! | `OSSchedLock`, `OSSchedUnlock` | [`sched::lock`], drop the [`SchedulerLock`] |
//! | `OS_OPT_POST_NO_SCHED` | hold a [`SchedulerLock`] while calling several functions |
//! | `OS_CRITICAL_ENTER` | `critical_section::with`, of the crate [`critical-section`] |
//! | `OSRedzoneHitHook`, `OSTaskStkRedzoneChk` | a stack overflow causes a panic, see [`config::STACK_GUARD`] |
//! | `OSIdleTaskHook` | a task of the lowest priority |
//! | `os_cfg.h` | [`config`] |
//!
//! These have no counterpart: `OS_OPT_POST_ALL` (but [`EventFlags`] can wake several tasks at once),
//! monitors (`OSMon…`), hooks that are called when tasks are created or switched, and statistics
//! (`OSStat…`).
//!
//! [`critical-section`]: https://docs.rs/critical-section

#[allow(unused_imports)] // The links above refer to these.
use crate::{
    config,
    pool::{Pool, Pooled},
    sched::{self, SchedulerLock},
    sync::{EventFlags, Mutex, MutexGuard, Queue, ReentrantMutex, Semaphore, Until},
    task::{self, Task, TaskHandle},
    time,
    timer::{self, Timer},
};
