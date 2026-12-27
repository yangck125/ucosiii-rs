//! Receives lines of text from the serial port, without a task having to look at every character.
//!
//! The interrupt handler collects the characters in a buffer from a memory pool. Complete lines go
//! through a queue to a task, and their buffers return to the pool when that is done with them.
//! Another task waits for event flags. These report lost characters, and that there has been no
//! input for a while, which a timer notices.
//!
//! The ST-LINK of the Nucleo-F401RE connects the port to the PC, on Linux as `/dev/ttyACM0`. Set
//! your terminal to 115200 baud.

#![no_std]
#![no_main]

use cortex_m::peripheral::{NVIC, Peripherals};
use cortex_m_rt::entry;
use defmt::{info, warn};
use stm32_metapac::{self as pac, gpio::vals::Moder, interrupt};
use stm32f401_examples::CORE_CLOCK_HZ;
use ucosiii::{
    pool::{Pool, Pooled},
    sync::{EventFlags, Queue, Until},
    task::Task,
    time::{delay, ms, secs},
    timer::{self, Timer},
};

static PRINTER: Task<256> = Task::new();
static MONITOR: Task<256> = Task::new();
static TIMERS: Task<256> = Task::new();

struct Line {
    length: usize,
    text: [u8; 80],
}

static LINES: Pool<Line, 4> = Pool::new([const { Line { length: 0, text: [0; 80] } }; 4]);
/// Has space for all the lines there are, so it is never full.
static RECEIVED: Queue<Pooled<Line>, 4> = Queue::new();

static EVENTS: EventFlags = EventFlags::new(0);
const LOST: u32 = 1 << 0;
const SILENCE: u32 = 1 << 1;

static SILENCE_TIMER: Timer = Timer::new(|| EVENTS.set(SILENCE));

#[interrupt]
fn USART2() {
    // The line that is being received.
    static mut LINE: Option<Pooled<Line>> = None;

    let overrun = pac::USART2.sr().read().ore();
    // Reading the data also acknowledges the interrupt.
    let character = pac::USART2.dr().read().dr() as u8;
    // Starts from the beginning with every character.
    SILENCE_TIMER.start_once(secs(10));

    if character == b'\r' || character == b'\n' {
        if let Some(line) = LINE.take() {
            let _ = RECEIVED.try_send(line);
        }
        return;
    }
    if LINE.is_none()
        && let Ok(mut line) = LINES.try_get()
    {
        // The buffer still contains the line that it was used for before.
        line.length = 0;
        *LINE = Some(line);
    }
    let stored = LINE.as_mut().is_some_and(|line| line.push(character));
    if overrun || !stored {
        EVENTS.set(LOST);
    }
}

impl Line {
    /// Returns whether there was space for the character.
    fn push(&mut self, character: u8) -> bool {
        let Some(place) = self.text.get_mut(self.length) else { return false };
        *place = character;
        self.length += 1;
        true
    }
}

fn print_lines() -> ucosiii::Result<()> {
    loop {
        let line = RECEIVED.recv()?;
        info!("received {=[u8]:a}", line.text[..line.length]);
    }
}

fn monitor() -> ucosiii::Result<()> {
    loop {
        let events = EVENTS.wait(Until::any(LOST | SILENCE).consume())?;
        if events & LOST != 0 {
            warn!("characters got lost, as the lines are too long or arrive too fast");
        }
        if events & SILENCE != 0 {
            info!("nothing received for 10 seconds");
        }
        // A flag does not count, so whatever gets lost in the meantime is reported only once.
        delay(ms(100))?;
    }
}

/// Lets USART2 use the pins PA2 and PA3, and raise an interrupt for every character.
fn configure_serial_port() {
    pac::RCC.ahb1enr().modify(|w| w.set_gpioaen(true));
    pac::RCC.apb1enr().modify(|w| w.set_usart2en(true));
    for pin in [2, 3] {
        pac::GPIOA.afr(0).modify(|w| w.set_afr(pin, 7));
        pac::GPIOA.moder().modify(|w| w.set_moder(pin, Moder::ALTERNATE));
    }
    pac::USART2.brr().write(|w| w.set_brr((CORE_CLOCK_HZ / 115_200) as u16));
    pac::USART2.cr1().write(|w| {
        w.set_ue(true);
        w.set_re(true);
        w.set_rxneie(true);
    });
    // SAFETY: no critical section relies on this interrupt being masked.
    unsafe { NVIC::unmask(interrupt::USART2) };
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();

    TIMERS.spawn("timers", 5, timer::run).unwrap();
    MONITOR.spawn("monitor", 10, monitor).unwrap();
    PRINTER.spawn("printer", 15, print_lines).unwrap();
    configure_serial_port();

    info!("starting");
    ucosiii::start(peripherals.SYST, CORE_CLOCK_HZ)
}
