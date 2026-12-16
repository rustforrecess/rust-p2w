//! The p2w board layer for the ESP32-S3 (Seeed XIAO ESP32S3): the
//! counterpart of device/boot.c on the RP2350, built on esp-hal.
//!
//! It provides what a compiled p2w program and the p2w runtime import from
//! their board — `p2w_putc`/`p2w_getc` (here over the chip's own USB serial
//! device, so the XIAO's USB-C port is the console and no adapter is
//! needed), the random seed, `every()` and its
//! scheduler, and the robot module's stand-ins — then runs the program and,
//! after it returns, the scheduler, forever. The rules (which timer runs
//! first, how tilt is classified) are boot.c's, which are
//! `rust_p2w::sim`'s, so a program behaves the same on every board.

#![no_std]
#![no_main]

use core::cell::RefCell;
use critical_section::Mutex;
use esp_hal::Blocking;
use esp_hal::rng::Rng;
use esp_hal::time::Instant;
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;

// The runtime: linked for its `p2w_*` functions and its panic handler.
use p2w_rt as _;

esp_bootloader_esp_idf::esp_app_desc!();

unsafe extern "C" {
    /// The compiled program's `main`, renamed by tools/esp32s3_build.sh.
    fn p2w_program_main() -> i32;
    /// Run the handler with this id (generated per program).
    fn p2w_dispatch(id: i32);
}

static SERIAL: Mutex<RefCell<Option<UsbSerialJtag<'static, Blocking>>>> =
    Mutex::new(RefCell::new(None));

// --- serial ------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn p2w_putc(c: u8) {
    critical_section::with(|cs| {
        if let Some(s) = SERIAL.borrow_ref_mut(cs).as_mut() {
            let _ = embedded_io::Write::write_all(s, &[c]);
            // The device sends in 64-byte packets; a finished line goes now.
            if c == b'\n' {
                let _ = embedded_io::Write::flush(s);
            }
        }
    });
}

/// Was the last byte read a CR? Enter arrives as CR, LF, or CR LF
/// depending on the terminal; a LF straight after a CR is the same
/// keypress and is dropped, or the next input() would read an empty line.
static LAST_WAS_CR: Mutex<RefCell<bool>> = Mutex::new(RefCell::new(false));

/// Byte source for input(). A serial line has no end-of-input, so this
/// waits for the next byte; a terminal's Enter arrives as CR, and the
/// runtime ends a line on LF. Typed characters are echoed, as a terminal
/// driver would, and anything already printed (a prompt) is sent first.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_getc() -> i32 {
    critical_section::with(|cs| {
        if let Some(s) = SERIAL.borrow_ref_mut(cs).as_mut() {
            let _ = embedded_io::Write::flush(s);
        }
    });
    loop {
        let byte = critical_section::with(|cs| {
            SERIAL
                .borrow_ref_mut(cs)
                .as_mut()
                .and_then(|s| s.read_byte().ok())
        });
        if let Some(b) = byte {
            let after_cr = critical_section::with(|cs| LAST_WAS_CR.borrow(cs).replace(b == b'\r'));
            if b == b'\n' && after_cr {
                continue;
            }
            let c = if b == b'\r' { b'\n' } else { b };
            p2w_putc(c);
            return c as i32;
        }
    }
}

fn say(text: &str) {
    for b in text.bytes() {
        p2w_putc(b);
    }
}

// --- random seed, temperature, files -----------------------------------------

/// The per-run seed behind `import random`: the chip's hardware random
/// number generator, so a dice program differs each boot.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_host_seed() -> i32 {
    Rng::new().random() as i32
}

/// The chip has a temperature sensor, but esp-hal has no driver for it on
/// the S3 (its `tsens` module is built only for chips with `soc_has_tsens`),
/// and reading it raw needs Espressif's calibration. Until then the program
/// stops here with that reason, as the runtime stops on any error, rather
/// than carrying on with a made-up number.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_host_read_temperature() -> i32 {
    p2w_host_make_safe();
    say("\nread_temperature() isn't on the ESP32-S3 board yet\n");
    p2w_host_stopped()
}

/// No file can be open on a board: `open()` itself isn't provided, so a
/// program that calls it doesn't link. The runtime's file methods and its
/// release path still reference these (the runtime is linked whole here,
/// not object by object as with boot.c), so they exist, and say so if ever
/// reached.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_host_file_close(_handle: i32) {}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_host_file_readline(_handle: i32) -> i32 {
    no_files()
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_host_file_read(_handle: i32) -> i32 {
    no_files()
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_host_file_write(_handle: i32, _text: *const u8, _len: i32) {
    no_files()
}
fn no_files() -> ! {
    p2w_host_make_safe();
    say("\nthis board has no files\n");
    p2w_host_stopped()
}

// --- a program that can't go on (docs/EXCEPTIONS.md, "When a program stops") --

/// Turn off whatever the program was driving, before any message. Real
/// motors must be turned off here when they arrive.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_host_make_safe() {
    p2w_robot_stop();
}

/// Wait for a person to press reset. The board never restarts by itself: a
/// robot that did could drive off while someone reaches for it.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_host_stopped() -> ! {
    loop {
        core::hint::spin_loop();
    }
}

// --- robot stand-ins (docs/ROBOT.md), as boot.c ------------------------------

const TILTED_DEG: f64 = 30.0;
const FLIPPED_DEG: f64 = 150.0;
const HYSTERESIS_DEG: f64 = 10.0;
const MAX_SUBSCRIPTIONS: usize = 16;
const POLL_US: u32 = 10_000;
const LEVEL: i32 = 0;
const TILTED: i32 = 1;
const FLIPPED: i32 = 2;
const FREE: i32 = 0;
const TOPIC_TILT: usize = 0;
const TOPIC_TAG: usize = 1;

struct Robot {
    subscriptions: [(usize, i32); MAX_SUBSCRIPTIONS],
    count: usize,
    tilt_now: i32,
    tag_now: i32,
}

static ROBOT: Mutex<RefCell<Robot>> = Mutex::new(RefCell::new(Robot {
    subscriptions: [(0, 0); MAX_SUBSCRIPTIONS],
    count: 0,
    tilt_now: LEVEL,
    tag_now: FREE,
}));

#[unsafe(no_mangle)]
pub extern "C" fn p2w_robot_set_motor(_left: i32, _right: i32) {}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_robot_stop() {}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_robot__distance_mm(_sensor: i32) -> i32 {
    2000
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_robot_read_line(_sensor: i32) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_robot__tilt_deg() -> f64 {
    0.0
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_robot__tilt_code() -> i32 {
    critical_section::with(|cs| ROBOT.borrow_ref(cs).tilt_now)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_robot__tag_code() -> i32 {
    critical_section::with(|cs| ROBOT.borrow_ref(cs).tag_now)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_robot_on_tilt(handler: i32) {
    subscribe(TOPIC_TILT, handler);
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_robot_on_tag(handler: i32) {
    subscribe(TOPIC_TAG, handler);
}

fn subscribe(topic: usize, id: i32) {
    let full = critical_section::with(|cs| {
        let mut r = ROBOT.borrow_ref_mut(cs);
        if r.count == MAX_SUBSCRIPTIONS {
            return true;
        }
        let n = r.count;
        r.subscriptions[n] = (topic, id);
        r.count += 1;
        false
    });
    if full {
        say("robot: this board keeps at most 16 on_ handlers; this one is ignored\n");
    }
}

fn tilt_threshold(state: i32) -> f64 {
    if state == TILTED {
        TILTED_DEG
    } else {
        FLIPPED_DEG
    }
}

fn next_tilt_state(mut s: i32, deg: f64) -> i32 {
    while s < FLIPPED && deg >= tilt_threshold(s + 1) {
        s += 1;
    }
    while s > LEVEL && deg < tilt_threshold(s) - HYSTERESIS_DEG {
        s -= 1;
    }
    s
}

/// Classify this moment's readings; run the handlers of each state that
/// changed (no borrow is held while a handler runs: it may subscribe).
fn poll_subscriptions() {
    let (subs, n, changed) = critical_section::with(|cs| {
        let mut r = ROBOT.borrow_ref_mut(cs);
        let tilt = next_tilt_state(r.tilt_now, p2w_robot__tilt_deg());
        let tag = FREE;
        let changed = [tilt != r.tilt_now, tag != r.tag_now];
        r.tilt_now = tilt;
        r.tag_now = tag;
        (r.subscriptions, r.count, changed)
    });
    for &(topic, id) in &subs[..n] {
        if changed[topic] {
            unsafe { p2w_dispatch(id) };
        }
    }
}

// --- every() and the scheduler, as boot.c --------------------------------------

const MAX_TIMERS: usize = 16;
const MIN_PERIOD_MS: i32 = 10;

#[derive(Clone, Copy)]
struct Timer {
    period_us: u32,
    next_us: u32,
    id: i32,
}

static TIMERS: Mutex<RefCell<([Timer; MAX_TIMERS], usize)>> = Mutex::new(RefCell::new((
    [Timer {
        period_us: 0,
        next_us: 0,
        id: 0,
    }; MAX_TIMERS],
    0,
)));

/// Microseconds since boot, in a wrapping 32-bit counter compared by
/// difference (as boot.c), so the roll-over every 71 minutes is harmless.
fn now_us() -> u32 {
    Instant::now().duration_since_epoch().as_micros() as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_host_every(ms: i32, id: i32) {
    let ms = ms.max(MIN_PERIOD_MS);
    let period = ms as u32 * 1000;
    let full = critical_section::with(|cs| {
        let mut t = TIMERS.borrow_ref_mut(cs);
        if t.1 == MAX_TIMERS {
            return true;
        }
        let n = t.1;
        t.0[n] = Timer {
            period_us: period,
            next_us: now_us().wrapping_add(period),
            id,
        };
        t.1 += 1;
        false
    });
    if full {
        say("every(): this board runs at most 16 timers; this one is ignored\n");
    }
}

/// Whichever timer is due runs, earliest first and then in registration
/// order (rust_p2w::sim::Timers); robot states are classified every 10 ms,
/// after any timers due at the same moment. Never returns.
fn run_scheduler() -> ! {
    let mut next_poll = now_us().wrapping_add(POLL_US);
    loop {
        let now = now_us();
        let due = critical_section::with(|cs| {
            let mut t = TIMERS.borrow_ref_mut(cs);
            let n = t.1;
            let mut best: Option<usize> = None;
            for i in 0..n {
                if (now.wrapping_sub(t.0[i].next_us) as i32) < 0 {
                    continue; // not due yet
                }
                match best {
                    Some(b) if (t.0[i].next_us.wrapping_sub(t.0[b].next_us) as i32) >= 0 => {}
                    _ => best = Some(i),
                }
            }
            best.map(|b| {
                t.0[b].next_us = t.0[b].next_us.wrapping_add(t.0[b].period_us);
                t.0[b].id
            })
        });
        if let Some(id) = due {
            unsafe { p2w_dispatch(id) };
        } else if (now.wrapping_sub(next_poll) as i32) >= 0 {
            next_poll = next_poll.wrapping_add(POLL_US);
            poll_subscriptions();
        }
    }
}

#[esp_hal::main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    let serial = UsbSerialJtag::new(peripherals.USB_DEVICE);
    critical_section::with(|cs| SERIAL.borrow_ref_mut(cs).replace(serial));
    unsafe { p2w_program_main() };
    run_scheduler()
}
