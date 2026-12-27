# Changelog

## 0.5.0

The first version on crates.io.

### Added

- Support for Cortex-M0, M0+, M23 and M33. The latter checks the stack pointer itself, so nothing can
  skip the end of a stack, and the kernel does not use the MPU there.
- `TaskHandle::signal` and `task::wait_signal`: every task has a semaphore of its own.
- `time::delay_until` is for tasks that do something periodically: the time that this takes does not add
  to the period.
- `task::block_on` runs a future, so that a task can use asynchronous drivers.
- `time::Delay` implements the delays of `embedded-hal` 1.0, with the feature `embedded-hal`.
- `time::advance` and `time::until_next_timeout`, for applications that stop the ticks in order to save
  power while nothing happens.
- The module `coming_from_c` lists what corresponds to the functions of μC/OS-III.
- `Queue::is_full`, `Queue::capacity` and `Pool::capacity`. All public types implement `Debug`, and more
  of them `defmt::Format`.

A program that uses none of this is as large as before, and as fast.

### Changed

- `TaskState` is `#[non_exhaustive]`, so a `match` needs an arm for other states.

### Fixed

- `sim::interrupt` and `sim::audit` accepted calls from threads that do not belong to the simulation,
  which could then access the data of the kernel at the same time as a task. Now they panic, as all
  other functions do.
- `sim::run` within a simulation panics instead of waiting forever.

## 0.4.0

### Added

- The MPU, if there is one, stops a task whose stack overflows before it can damage other data. So
  far, the kernel only noticed that at the next context switch. This takes 32 bytes per task, 7
  instructions per context switch, and 0.2 KB of flash. `UCOSIII_STACK_GUARD` changes the size of the
  protected area, or turns it off.
- Faults of the processor cause a panic that tells the address of the instruction, or names the task
  if its stack has overflowed. Before, the program just stopped, unless it had a handler for
  `HardFault`. This takes 0.2 KB of flash. The feature `fault-handler` turns it off, and
  `check_stack` is for applications with a handler of their own.
- `TaskHandle::set_priority` changes the priority of a task.
- `TaskHandle::cancel_wait` makes the call in which a task is waiting fail with `Error::Cancelled`.
  That is a way to end a task from the outside which drops the values on its stack, unlike `delete`.

These functions correspond to `OSTaskChangePrio` and `OS…PendAbort` of μC/OS-III.

### Changed

- The kernel defines the handlers of `HardFault` and `MemoryManagement`, and uses region 7 of the MPU. An
  application that has such a handler gets an error from the linker, and has to disable the feature
  `fault-handler`. One that uses the MPU has to enable it before it starts the kernel.

### Fixed

- If several tasks ran the timers, and the most urgent of them got suspended or deleted while it was
  waiting, the others did not take over.

## 0.3.0

### Added

- `sync::Queue` passes messages of any type from tasks and interrupt handlers to tasks. Sending can
  wait for space as well, and a message that was not sent is returned.
- `sync::EventFlags`, a group of 32 flags. Tasks wait until any or all of some flags are set or clear,
  and can consume those that ended the wait.
- `pool::Pool`, a memory pool. What is taken from it returns by itself when it is dropped. With a
  queue, buffers get from an interrupt handler to a task and back without being copied.
- `timer::Timer` calls a function once or periodically, in a task that calls `timer::run`.
- The example `serial_lines` shows how these work together.

These services correspond to `OSQ…`, `OSFlag…`, `OSMem…` and `OSTmr…` of μC/OS-III. A program that does
not use them runs at the same speed as before. A minimal one takes 16 bytes more flash, and 4 bytes
more RAM at most.

### Changed

- As the error of a queue converts to `ucosiii::Error`, the compiler can no longer guess the error type
  of a closure whose result is only used with `?`. Write `|| -> ucosiii::Result<_> { … }`.

## 0.2.0

A redesign of the whole kernel. The API has changed, see [Migration](#migration).

### Fixed

Each of these was reproduced with version 0.1 before it was fixed, and has a test now.

- Timeouts of semaphores and mutexes never expired.
- `signal` in an interrupt handler did not switch to the woken task. It had to wait for the next
  tick, which is up to 1 ms.
- Ready tasks got lost forever if a tick interrupted a task of the same priority while that was
  about to block, or if a waiting task of that priority was deleted.
- A task that owned several mutexes lost the inherited priority as soon as it released one of them.
- The end of a critical section enabled interrupts even if it was nested in another one.
- `os_time_dly_hmsm` overflowed for delays of more than 71 minutes.
- `os_init` erased the state of the kernel if it was called while the kernel was running.

Also fixed, though found by reading the code and not reproduced separately:

- Priority inheritance did not extend to the owners of further mutexes, and waiting tasks kept
  their place in a queue when their priority changed.
- After a timeout, a task remained in the wait queue. After a signal, it remained in the tick wheel.
- A suspended task could be made ready by a signal, and lost its timeout.
- Registers of the FPU were not saved by context switches.
- Safe functions dereferenced arbitrary pointers, and `&mut` references to kernel data aliased.
- The kernel relied on optimisation to work, as it changed the stack pointer within a function.
- SysTick was always configured for a clock of 16 MHz.

### Changed

- A minimal application with two tasks takes 4.3 KB of flash instead of 8.0 KB. Apart from the stacks
  of the tasks, it needs 0.6 KB of RAM instead of 3.5 KB.
- Without contention, signalling and taking a semaphore takes 29 instructions instead of 55, and
  locking and unlocking a mutex 46 instead of 53.
- The processor sleeps while no task is ready.
- `defmt` and SysTick are optional, and the kernel does not depend on a particular chip.

### Added

- `Mutex<T>` protects data, and unlocks when its guard is dropped.
- Tasks run closures, can return, and can then be spawned again.
- Detection of stack overflows at every context switch, and `TaskHandle::stack_unused`.
- `UCOSIII_IRQ_CEILING` exempts urgent interrupts from being masked by the kernel.
- Settings can be overridden with environment variables at build time.
- `ucosiii::sim` runs the kernel in an ordinary process for tests.
- Tests on the host, and in QEMU for Cortex-M3, M4F and M7.

### Removed

- The features `full`, `sem`, `mutex`, `hal`, `pac`, `memory-x` and `rt`. Kernel objects that are not
  used do not end up in the program anyway.
- The panic handler, the `HardFault` handler, the `defmt` timestamp and the implementation of
  `critical-section`. All of these are up to the application, which could not choose its own before.
- Configuration, types and error codes for message queues, event flags, timers and memory
  pools. There was no implementation of these.

### Migration

| 0.1 | 0.2 |
|---|---|
| `os_init()` | not needed |
| `os_start()` | `ucosiii::start(peripherals.SYST, core_clock_hz)` |
| `static mut` TCB and stack, `os_task_create(…)` | `static TASK: Task<WORDS>`, `TASK.spawn(name, priority, entry)` |
| `os_task_del(None)` | return from the task |
| `os_task_del(Some(tcb))` | `handle.delete()` |
| `os_task_suspend`, `os_task_resume` | `handle.suspend()`, `handle.resume()` |
| `os_time_dly(ticks)` | `time::delay(ticks)` |
| `os_time_dly_hmsm(h, m, s, ms)` | `time::delay(hmsm(h, m, s, ms))`, or `ms(…)`, `secs(…)` |
| `os_time_dly_resume` | `handle.cancel_delay()` |
| `os_time_get()` | `time::now()` |
| `os_sched_lock()`, `os_sched_unlock()` | `let lock = sched::lock()?`, `drop(lock)` |
| `os_int_exit()` | not needed |
| `sem.wait(0, 0)`, `sem.wait(ticks, 0)` | `sem.wait()`, `sem.wait_timeout(ticks)` |
| `sem.wait(0, opt::PEND_NON_BLOCKING)` | `sem.try_wait()` |
| `sem.signal(0)` | `sem.signal()` |
| `sem.signal(opt::POST_NO_SCHED)` | `sem.signal()` while holding `sched::lock()` |
| `mutex.lock(0, 0)`, `mutex.unlock(0)` | `let data = mutex.lock()?`, `drop(data)` |
| locking a mutex repeatedly | `ReentrantMutex` |

Applications that relied on the kernel for `critical-section` have to enable a feature:

```toml
cortex-m = { version = "0.7", features = ["critical-section-single-core"] }
```

## 0.1.0

Initial version.
