//! The frame queue (Starfruit's 2026-10-13 design): the time a field takes to emulate
//! is lumpy (a game does a frame's work in one field, then waits), so emulation runs on
//! its own thread up to [`DEPTH`] fields ahead of the display; the presenter takes one finished
//! field per refresh and, when none is ready, shows the last one again.
//!
//! * The emulation thread runs a field whenever the queue holds fewer than `depth` finished
//!   fields and the game is not paused, reading the four controllers (`input::Controllers`: each
//!   port's buttons, sticks and triggers, and which ports are plugged in) as the field starts.
//! * Everything a field made travels with it ([`Field`]): its picture, its sound (presented with
//!   the picture, so sound follows the presenter's clock, not emulation's), whether the game
//!   wrote the memory card, the rumble motors, and a CPU that stopped.
//! * Whatever needs the machine itself (save states, a reset, the resume point, screenshots)
//!   parks the thread between fields and borrows the console ([`Runner::with`]); a state load or
//!   a reset then drops the fields queued from before it ([`Runner::clear`]).
//! * Depth 0 (Settings › Frame queue off) runs each field on the caller's thread just before it
//!   is shown: no thread, the lowest input lag.

use crate::glue::Console;
use crate::input::{Controllers, PORTS, PadIn};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Fields emulation may run ahead of the display.
pub const DEPTH: usize = 2;

/// One finished field.
#[derive(Clone, Debug, Default)]
pub struct Field {
    /// The picture, 0RGB, `w` x `h`.
    pub frame: Vec<u32>,
    pub w: usize,
    pub h: usize,
    /// Its sound (stereo frames at `config::AUDIO_RATE`).
    pub audio: Vec<[i16; 2]>,
    /// Fields the machine had run after this one.
    #[cfg_attr(not(test), allow(dead_code))]
    pub frames: u64,
    /// The game wrote memory card A during the field (its file is the presenter's to write a
    /// moment after the last write: `app::Session`, which takes the image between fields).
    pub card_written: bool,
    /// Each controller's rumble motor as the field ended.
    pub rumble: [bool; PORTS],
    /// The SRAM as the field ended (the presenter writes its file when it changes).
    pub sram: Option<[u8; mango_core::exi::SRAM_SIZE]>,
    /// The CPU stopped: what it hit.
    pub halted: Option<String>,
}

impl Field {
    /// Runs one field of `c` with the controllers `input` (plugged in, unplugged and paks
    /// swapped here, between fields) and takes what it made.
    fn run(c: &mut Console, input: Controllers) -> Field {
        c.set_controllers(input);
        c.run_frame();
        let mut audio = Vec::new();
        c.drain_audio(&mut audio);
        let card_written = c.poll_card();
        let (f, w, h) = c.frame();
        Field {
            frame: f.to_vec(),
            w,
            h,
            audio,
            frames: c.frame_count(),
            card_written,
            rumble: c.rumble(),
            sram: Some(c.sram()),
            halted: c.halted().map(str::to_string),
        }
    }
}

struct Shared {
    /// The console, while the emulation thread is not running a field with it.
    console: Option<Console>,
    queue: VecDeque<Field>,
    input: Controllers,
    /// The game is playing (the thread runs fields).
    running: bool,
    /// The caller wants the console: the thread stops between fields.
    park: bool,
    quit: bool,
    /// A field's emulation panicked: the message, re-raised on the caller's thread.
    panicked: Option<String>,
}

struct Thread {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

enum Mode {
    /// Depth 0: the console is the caller's.
    Inline {
        console: Box<Console>,
        input: Controllers,
    },
    Queued(Thread),
}

/// The console and how its fields are run.
pub struct Runner {
    mode: Mode,
    /// Refreshes that found no field ready (the presenter showed the last one again).
    pub late: u64,
}

impl Runner {
    /// Runs `console` with a frame queue of `depth` fields (0 or [`DEPTH`]).
    pub fn new(console: Console, depth: usize) -> Runner {
        let input = console.controllers();
        let mut r = Runner { mode: Mode::Inline { console: Box::new(console), input }, late: 0 };
        r.set_depth(depth);
        r
    }

    /// The queue's depth: 0 (off) or [`DEPTH`].
    pub fn depth(&self) -> usize {
        match self.mode {
            Mode::Inline { .. } => 0,
            Mode::Queued(_) => DEPTH,
        }
    }

    /// Switches the queue on (any `depth` above 0) or off. Fields already queued are dropped.
    pub fn set_depth(&mut self, depth: usize) {
        if (depth > 0) == (self.depth() > 0) {
            return;
        }
        let (console, input) = self.take_console();
        self.mode = if depth == 0 {
            Mode::Inline { console: Box::new(console), input }
        } else {
            let shared = Arc::new((
                Mutex::new(Shared {
                    console: Some(console),
                    queue: VecDeque::new(),
                    input,
                    running: false,
                    park: false,
                    quit: false,
                    panicked: None,
                }),
                Condvar::new(),
            ));
            let s = shared.clone();
            let handle =
                std::thread::Builder::new().name("mango-emu".into()).spawn(move || emulate(&s)).expect("spawning the emulation thread");
            Mode::Queued(Thread { shared, handle: Some(handle) })
        };
    }

    /// Stops the thread (if any) and takes the console back with the controller.
    fn take_console(&mut self) -> (Console, Controllers) {
        let placeholder = Mode::Queued(Thread { shared: Arc::new((Mutex::new(Shared::empty()), Condvar::new())), handle: None });
        match std::mem::replace(&mut self.mode, placeholder) {
            Mode::Inline { console, input } => (*console, input),
            Mode::Queued(mut t) => {
                let (console, input) = {
                    let mut g = t.lock_parked();
                    g.quit = true;
                    t.shared.1.notify_all();
                    (g.console.take().expect("a parked console"), g.input)
                };
                if let Some(h) = t.handle.take() {
                    let _ = h.join();
                }
                (console, input)
            }
        }
    }

    /// Controller 1 for the next field (the other ports as they were).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_input(&mut self, pad: PadIn) {
        let mut c = self.input();
        c.pads[0] = pad;
        self.set_controllers(c);
    }

    /// The four controllers the next field reads, and which are plugged in.
    pub fn set_controllers(&mut self, c: Controllers) {
        match &mut self.mode {
            Mode::Inline { input, .. } => *input = c,
            Mode::Queued(t) => t.lock().input = c,
        }
    }

    /// Whether the thread runs fields (playing) or rests once the queue is full (paused).
    pub fn set_running(&mut self, on: bool) {
        if let Mode::Queued(t) = &mut self.mode {
            let mut g = t.lock();
            if g.running != on {
                g.running = on;
                t.shared.1.notify_all();
            }
        }
    }

    /// The next field to show: with the queue, the oldest finished one, waiting up to `wait` for
    /// one (`None`: still none ready, a late refresh); without, one run now.
    pub fn next_field(&mut self, wait: Duration) -> Option<Field> {
        match &mut self.mode {
            Mode::Inline { console, input } => Some(Field::run(console, *input)),
            Mode::Queued(t) => {
                let deadline = Instant::now() + wait;
                let mut g = t.lock();
                loop {
                    if let Some(f) = g.queue.pop_front() {
                        t.shared.1.notify_all();
                        return Some(f);
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        drop(g);
                        self.late += 1;
                        return None;
                    }
                    g = t.shared.1.wait_timeout(g, deadline - now).expect("the emulation thread's lock").0;
                    reraise(&g);
                }
            }
        }
    }

    /// One field while paused (frame step): the oldest queued one, else one run now.
    pub fn step_field(&mut self) -> Field {
        if let Mode::Queued(t) = &mut self.mode
            && let Some(f) = t.lock().queue.pop_front()
        {
            t.shared.1.notify_all();
            return f;
        }
        let input = self.input();
        self.with(|c| Field::run(c, input))
    }

    fn input(&self) -> Controllers {
        match &self.mode {
            Mode::Inline { input, .. } => *input,
            Mode::Queued(t) => t.lock().input,
        }
    }

    /// Fields finished and not yet shown.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn queued(&self) -> usize {
        match &self.mode {
            Mode::Inline { .. } => 0,
            Mode::Queued(t) => t.lock().queue.len(),
        }
    }

    /// Drops the queued fields (after a state load or a reset: they are from before it) and
    /// returns them, for the card writes they carry.
    pub fn clear(&mut self) -> Vec<Field> {
        match &mut self.mode {
            Mode::Queued(t) => {
                let dropped = t.lock().queue.drain(..).collect();
                t.shared.1.notify_all();
                dropped
            }
            Mode::Inline { .. } => Vec::new(),
        }
    }

    /// Borrows the console between fields (the thread parks until `f` returns).
    pub fn with<R>(&mut self, f: impl FnOnce(&mut Console) -> R) -> R {
        match &mut self.mode {
            Mode::Inline { console, .. } => f(console),
            Mode::Queued(t) => {
                let mut g = t.lock_parked();
                let r = f(g.console.as_mut().expect("a parked console"));
                g.park = false;
                t.shared.1.notify_all();
                r
            }
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        if let Mode::Queued(t) = &mut self.mode {
            t.lock().quit = true;
            t.shared.1.notify_all();
            if let Some(h) = t.handle.take() {
                let _ = h.join();
            }
        }
    }
}

impl Shared {
    fn empty() -> Shared {
        Shared {
            console: None,
            queue: VecDeque::new(),
            input: Controllers::default(),
            running: false,
            park: false,
            quit: true,
            panicked: None,
        }
    }
}

/// A panic on the emulation thread is the caller's.
fn reraise(g: &Shared) {
    if let Some(msg) = &g.panicked {
        panic!("the emulation thread panicked: {msg}");
    }
}

impl Thread {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        let g = self.shared.0.lock().expect("the emulation thread's lock");
        reraise(&g);
        g
    }

    /// The lock, with the thread parked between fields and the console home.
    fn lock_parked(&self) -> MutexGuard<'_, Shared> {
        let mut g = self.lock();
        g.park = true;
        self.shared.1.notify_all();
        while g.console.is_none() {
            g = self.shared.1.wait(g).expect("the emulation thread's lock");
            reraise(&g);
        }
        g
    }
}

/// The emulation thread: a field whenever there is room in the queue.
fn emulate(shared: &(Mutex<Shared>, Condvar)) {
    let (lock, cv) = shared;
    loop {
        let mut g = lock.lock().expect("the emulation thread's lock");
        loop {
            if g.quit {
                return;
            }
            if !g.park && g.running && g.queue.len() < DEPTH && g.console.is_some() {
                break;
            }
            g = cv.wait(g).expect("the emulation thread's lock");
        }
        let mut c = g.console.take().expect("the console");
        let input = g.input;
        drop(g);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Field::run(&mut c, input)));
        let mut g = lock.lock().expect("the emulation thread's lock");
        g.console = Some(c);
        match r {
            Ok(f) => g.queue.push_back(f),
            Err(e) => {
                let msg =
                    e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_default();
                g.panicked = Some(msg);
                g.quit = true;
                cv.notify_all();
                return;
            }
        }
        cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glue::tests::{console, write_card};
    use crate::input::{A, B, START, Z};

    const WAIT: Duration = Duration::from_secs(30);

    fn pad(buttons: u16, stick: (i8, i8)) -> PadIn {
        PadIn { buttons, stick, ..PadIn::default() }
    }

    /// The fields a runner shows, its pictures hashed, against a console run by hand.
    fn shown(r: &mut Runner, n: usize) -> Vec<(u64, u64)> {
        r.set_running(true);
        let v = (0..n)
            .map(|_| {
                let f = r.next_field(WAIT).expect("a field");
                (f.frames, f.frame.iter().fold(0u64, |h, p| h.wrapping_mul(31).wrapping_add(*p as u64)))
            })
            .collect();
        r.set_running(false);
        v
    }

    #[test]
    fn queued_and_inline_show_the_same_fields() {
        let mut queued = Runner::new(console(), DEPTH);
        let mut inline = Runner::new(console(), 0);
        assert_eq!((queued.depth(), inline.depth()), (2, 0));
        assert_eq!(shown(&mut queued, 20), shown(&mut inline, 20));
        let q = queued.with(|c| c.frame_count());
        assert!((20..=22).contains(&q), "at most two fields ahead: {q}");
        assert_eq!(inline.with(|c| c.frame_count()), 20);
    }

    #[test]
    fn the_queue_never_runs_more_than_two_ahead() {
        let mut r = Runner::new(console(), DEPTH);
        r.set_running(true);
        let t = Instant::now();
        while r.queued() < DEPTH && t.elapsed() < WAIT {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(r.queued(), DEPTH);
        assert_eq!(r.with(|c| c.frame_count()), DEPTH as u64, "it waits for the presenter");
        // paused: what is queued is shown by frame steps, then fields run one at a time
        r.set_running(false);
        assert_eq!(r.step_field().frames, 1);
        assert_eq!(r.step_field().frames, 2);
        assert_eq!(r.step_field().frames, 3);
        assert_eq!(r.queued(), 0);
    }

    #[test]
    fn input_is_read_as_a_field_starts_and_states_load_between_fields() {
        let mut r = Runner::new(console(), DEPTH);
        r.set_input(pad(A, (5, 6)));
        assert!(r.next_field(Duration::ZERO).is_none(), "paused: nothing runs");
        assert_eq!(r.late, 1);
        let state = r.with(|c| c.save_state()).unwrap();
        r.set_running(true);
        for _ in 0..5 {
            r.next_field(WAIT).unwrap();
        }
        r.set_running(false);
        assert_eq!(r.with(|c| c.gc.bus.si.pads[0].map(|p| (p.buttons, p.stick))), Some((A, (133, 134))));
        r.with(|c| c.load_state(&state)).unwrap();
        r.clear();
        assert_eq!(r.queued(), 0);
        assert_eq!(r.step_field().frames, 1, "the field after the state");
        // a card write travels with the field that made it
        r.with(|c| write_card(c, 0x6000, 0x77));
        let f = r.step_field();
        assert!(f.card_written);
        assert!(!r.step_field().card_written, "only when written");
        assert_eq!(r.with(|c| c.take_card().map(|d| d[0x6000])), Some(0x77), "and the image waits in the console");
    }

    /// Four players' controllers, and which ports are plugged in, reach the machine's ports
    /// through the runner, queued and inline alike.
    #[test]
    fn every_port_reaches_the_machine_queued_and_inline() {
        for depth in [DEPTH, 0] {
            let mut r = Runner::new(console(), depth);
            let ctl = Controllers { pads: [pad(A, (1, 2)), pad(B, (3, 4)), pad(Z, (-5, 6)), pad(START, (7, -8))], connected: 0b1011 };
            r.set_controllers(ctl);
            for _ in 0..3 {
                r.step_field();
            }
            let ports = r.with(|c| c.gc.bus.si.pads);
            assert_eq!(ports[0].map(|p| (p.buttons, p.stick)), Some((A, (129, 130))), "depth {depth}");
            assert_eq!(ports[1].map(|p| (p.buttons, p.stick)), Some((B, (131, 132))), "depth {depth}");
            assert_eq!(ports[2], None, "depth {depth}: unplugged");
            assert_eq!(ports[3].map(|p| (p.buttons, p.stick)), Some((START, (135, 120))), "depth {depth}");
            // player 3 plugs in, player 2 pulls out: from the next field on
            r.set_controllers(Controllers { connected: 0b1101, ..ctl });
            assert!(r.with(|c| c.gc.bus.si.pads[1].is_some()), "depth {depth}: not before the field");
            r.step_field();
            let ports = r.with(|c| c.gc.bus.si.pads);
            assert_eq!(ports[1], None, "depth {depth}");
            assert_eq!(ports[2].map(|p| (p.buttons, p.stick)), Some((Z, (123, 134))), "depth {depth}");
            // port 1 stays plugged in whatever the mask says (the keyboard)
            r.set_controllers(Controllers { connected: 0, ..ctl });
            r.step_field();
            assert!(r.with(|c| c.gc.bus.si.pads[0].is_some()), "depth {depth}");
            assert_eq!(r.with(|c| c.controllers().pads[3]), pad(START, (7, -8)), "depth {depth}: the host's view");
        }
    }

    #[test]
    fn switching_the_queue_keeps_the_machine() {
        let mut r = Runner::new(console(), DEPTH);
        r.set_input(pad(B, (1, 2)));
        for _ in 0..3 {
            r.step_field();
        }
        r.set_depth(0);
        assert_eq!(r.depth(), 0);
        assert_eq!(r.with(|c| c.frame_count()), 3);
        assert_eq!(r.step_field().frames, 4);
        r.set_depth(DEPTH);
        assert_eq!(r.step_field().frames, 5);
        assert_eq!(r.with(|c| c.controllers().pads[0]), pad(B, (1, 2)), "the controller carries over");
    }
}
