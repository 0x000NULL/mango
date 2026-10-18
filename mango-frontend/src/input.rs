//! Keyboard (minifb) and gamepads (gilrs) -> the four controllers; the gamepads themselves are
//! `basket_app::pads` (four ports, `Ports::Assigned`: pads pinned by `gamepad_ports` first, the
//! rest in connection order). The keyboard drives player 1 only; players 2-4 are gamepads 2-4.
//! A port is plugged in ([`Controllers::connected`]) while a pad is assigned to it ([`PadWatch`]);
//! port 1 always is, because the keyboard drives it.
//!
//! [`GC_BUTTONS`] describes the buttons to the generic input code: the twelve of the standard
//! controller in the poll reply's own bits (`si::Pad::buttons`, YAGCD 9.2.2: START 12, Y 11, X 10,
//! B 9, A 8, L 6, R 5, Z 4, Up 3, Down 2, Right 1, Left 0), and four bits the pad does not have
//! (13-15 and 7), the keyboard's C-stick directions. The live layouts are `ui::input::KeyMap` and
//! `ui::input::PadMap`; the tables here are their defaults.
//!
//! The sticks ([`controller`]): a gamepad's left stick is the control stick and its right stick
//! the C-stick. On the keyboard the four D-pad keys (the arrows by default) push the control
//! stick instead (all the way; half way while Left Shift is held), so a keyboard has no D-pad of
//! its own (the menus still read those keys as their arrows), and the four C keys push the
//! C-stick.
//!
//! The analog triggers come from [`PadWatch`]'s own gilrs handle (basket v0.6.0's
//! `Gamepads::axes` has the two sticks only; basket could expose triggers in a later release),
//! never from basket's buttons, so nothing counts twice. The digital L and R are basket's buttons
//! (by default the triggers past gilrs's press point, their click); a digital L or R from any
//! source reads its trigger fully down, as a real trigger does at its click.

use crate::ui::input::{ButtonSet, KeyMap, MenuRoles, PadMap};
use basket_app::pads::{STICK_DEADZONE, stick_to_dpad};
use gilrs::Button;
use minifb::Key;

pub const START: u16 = 1 << 12;
pub const Y: u16 = 1 << 11;
pub const X: u16 = 1 << 10;
pub const B: u16 = 1 << 9;
pub const A: u16 = 1 << 8;
pub const L: u16 = 1 << 6;
pub const R: u16 = 1 << 5;
pub const Z: u16 = 1 << 4;
pub const UP: u16 = 1 << 3;
pub const DOWN: u16 = 1 << 2;
pub const RIGHT: u16 = 1 << 1;
pub const LEFT: u16 = 1 << 0;
/// The keyboard's C-stick directions (no bit of the pad's).
pub const C_UP: u16 = 1 << 13;
pub const C_DOWN: u16 = 1 << 14;
pub const C_LEFT: u16 = 1 << 15;
pub const C_RIGHT: u16 = 1 << 7;

/// The standard controller's button bits (what reaches `si::Pad`).
pub const PAD_BITS: u16 = 0x1F7F;
/// Every button bit.
pub const ALL: u16 = 0xFFFF;
/// The D-pad.
pub const DPAD: u16 = UP | DOWN | LEFT | RIGHT;
/// The C-stick keys.
pub const CSTICK: u16 = C_UP | C_DOWN | C_LEFT | C_RIGHT;

/// The names the settings file uses (and `mango_test::Press`'s, for the pad's own).
pub const NAMES: [&str; 16] =
    ["A", "B", "X", "Y", "Z", "START", "UP", "DOWN", "LEFT", "RIGHT", "L", "R", "C_UP", "C_DOWN", "C_LEFT", "C_RIGHT"];

/// The console's buttons and the ones the menus use: A confirms, B backs out, L and R turn
/// pages, START starts.
pub const GC_BUTTONS: ButtonSet = ButtonSet {
    names: &NAMES,
    bits: &[A, B, X, Y, Z, START, UP, DOWN, LEFT, RIGHT, L, R, C_UP, C_DOWN, C_LEFT, C_RIGHT],
    roles: MenuRoles { up: UP, down: DOWN, left: LEFT, right: RIGHT, confirm: A, back: B, prev_page: L, next_page: R, start: START },
};

/// The button bit of a button name, as the generic code wants it.
pub fn bit(name: &str) -> u16 {
    NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)).map(|i| GC_BUTTONS.bits[i]).unwrap_or(0)
}

/// What a keycap or a settings row calls a button.
pub fn label(bit: u16) -> &'static str {
    match bit {
        C_UP => "C-Up",
        C_DOWN => "C-Down",
        C_LEFT => "C-Left",
        C_RIGHT => "C-Right",
        START => "START",
        _ => GC_BUTTONS.bits.iter().position(|b| *b == bit).map(|i| NAMES[i]).unwrap_or("?"),
    }
}

pub fn default_keymap() -> KeyMap {
    KeyMap::new(GC_BUTTONS, KEYBOARD_MAP)
}

pub fn default_padmap() -> PadMap {
    PadMap::new(GC_BUTTONS, GAMEPAD_MAP)
}

/// Default keyboard layout, confirm and back where the other fruits have them: X = A, Z = B,
/// C = X, S = Y, A = Z; Q / W = L / R; Enter = START; the arrows push the control stick and
/// I K J L the C-stick.
pub const KEYBOARD_MAP: &[(Key, u16)] = &[
    (Key::X, A),
    (Key::Z, B),
    (Key::C, X),
    (Key::S, Y),
    (Key::A, Z),
    (Key::Enter, START),
    (Key::Up, UP),
    (Key::Down, DOWN),
    (Key::Left, LEFT),
    (Key::Right, RIGHT),
    (Key::Q, L),
    (Key::W, R),
    (Key::I, C_UP),
    (Key::K, C_DOWN),
    (Key::J, C_LEFT),
    (Key::L, C_RIGHT),
];

/// Default gamepad layout by position: A at the bottom, B on the left, X on the right, Y on top
/// (the GameCube's own A-B-X-Y placement), L and R on the triggers, Z on the right bumper. The
/// C-stick is the right stick, so the C keys have no pad button.
pub const GAMEPAD_MAP: &[(Button, u16)] = &[
    (Button::South, A),
    (Button::West, B),
    (Button::East, X),
    (Button::North, Y),
    (Button::RightTrigger, Z),
    (Button::Start, START),
    (Button::DPadUp, UP),
    (Button::DPadDown, DOWN),
    (Button::DPadLeft, LEFT),
    (Button::DPadRight, RIGHT),
    (Button::LeftTrigger2, L),
    (Button::RightTrigger2, R),
];

/// How long Z+START must be held to open the pause menu from a pad.
pub const PAD_PAUSE_HOLD: std::time::Duration = std::time::Duration::from_secs(1);

/// The controller route to the pause menu (the Fruit Basket couch convention): the Guide button,
/// or Z+START held for [`PAD_PAUSE_HOLD`] (the GameCube has no SELECT). The hold fires once; both
/// buttons must be released before it can fire again. The game still sees them.
#[derive(Debug, Default)]
pub struct PadPause {
    held_since: Option<std::time::Instant>,
    fired: bool,
}

impl PadPause {
    /// `pad_pressed`: pad buttons that went down this frame; `mask`: the buttons held now. True
    /// when the pause menu should toggle.
    pub fn update(&mut self, pad_pressed: &[Button], mask: u16, now: std::time::Instant) -> bool {
        let combo = Z | START;
        let mut toggle = pad_pressed.contains(&Button::Mode);
        if mask & combo == combo {
            let since = *self.held_since.get_or_insert(now);
            if !self.fired && now.duration_since(since) >= PAD_PAUSE_HOLD {
                self.fired = true;
                toggle = true;
            }
        } else {
            self.held_since = None;
            self.fired = false;
        }
        toggle
    }
}

/// The sticks' full reach about the centre: YAGCD 9.2.2's ~32..128..~224.
pub const STICK_MAX: f32 = 96.0;
/// A gamepad stick inside this radius (of 1) reads as centred.
pub const STICK_CENTRE: f32 = 0.12;
/// A trigger fully down: YAGCD 9.2.2's ~224.
pub const TRIGGER_MAX: u8 = 224;
/// A trigger pulled less than this (of 1) reads released.
pub const TRIGGER_REST: f32 = 0.05;

/// One gamepad stick (`Gamepads::axes` order and range: -32768..32767, Y positive down) as the
/// GameCube's (x right, y up, about +-96): a round dead zone, the rest scaled to the full reach.
pub fn stick(x: i16, y: i16) -> (i8, i8) {
    let (x, y) = (x as f32 / 32767.0, -(y as f32) / 32767.0);
    let r = (x * x + y * y).sqrt();
    if r <= STICK_CENTRE {
        return (0, 0);
    }
    let k = ((r - STICK_CENTRE) / (1.0 - STICK_CENTRE)).min(1.0) / r * STICK_MAX;
    ((x * k).round() as i8, (y * k).round() as i8)
}

/// A trigger's pull (0 released .. 1 fully down) as the analog value, 0..[`TRIGGER_MAX`].
pub fn trigger(v: f32) -> u8 {
    if v.is_nan() || v < TRIGGER_REST {
        return 0;
    }
    (v.min(1.0) * TRIGGER_MAX as f32).round() as u8
}

/// Four direction bits as a stick push (`reach` in each axis; opposites cancel).
fn keys_stick(k: u16, [up, down, left, right]: [u16; 4], reach: i8) -> (i8, i8) {
    let x = match (k & left != 0, k & right != 0) {
        (false, true) => reach,
        (true, false) => -reach,
        _ => 0,
    };
    let y = match (k & down != 0, k & up != 0) {
        (false, true) => reach,
        (true, false) => -reach,
        _ => 0,
    };
    (x, y)
}

/// One controller as the host holds it: the buttons (`PAD_BITS`), the sticks (x right, y up,
/// about +-96) and the triggers (0..224).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PadIn {
    pub buttons: u16,
    pub stick: (i8, i8),
    pub c_stick: (i8, i8),
    pub triggers: (u8, u8),
}

/// A controller from the host: `keys` the keyboard's mask (its D-pad bits push the control stick,
/// its C bits the C-stick), `pad` the gamepads' mask as basket-app folds it (the left stick's
/// arrows are taken out again: the stick is its own input), `axes` the pads' sticks, `triggers`
/// the pads' trigger pulls ([`PadWatch`]), `half` a half push for the keyboard's stick (Left
/// Shift).
pub fn controller(keys: u16, pad: u16, axes: [i16; 4], triggers: (f32, f32), half: bool) -> PadIn {
    let (lx, ly) = (axes[0] as f32 / 32767.0, -(axes[1] as f32) / 32767.0);
    let pad = pad & !stick_to_dpad(lx, ly, STICK_DEADZONE, &GC_BUTTONS.roles) & !CSTICK;
    let reach = if half { STICK_MAX / 2.0 } else { STICK_MAX } as i8;
    let mut s = stick(axes[0], axes[1]);
    if s == (0, 0) {
        s = keys_stick(keys, [UP, DOWN, LEFT, RIGHT], reach);
    }
    let mut c = stick(axes[2], axes[3]);
    if c == (0, 0) {
        c = keys_stick(keys, [C_UP, C_DOWN, C_LEFT, C_RIGHT], STICK_MAX as i8);
    }
    let buttons = sanitize((keys & !DPAD & !CSTICK) | pad);
    let pull = |digital: bool, v: f32| if digital { TRIGGER_MAX } else { trigger(v) };
    PadIn { buttons, stick: s, c_stick: c, triggers: (pull(buttons & L != 0, triggers.0), pull(buttons & R != 0, triggers.1)) }
}

/// The console's four controller ports.
pub const PORTS: usize = 4;

/// What the host holds on the four controllers for the next field: each port's controller and
/// which ports have one plugged in (bit `i` = port `i + 1`; port 1 is always plugged in, whatever
/// bit 0 says).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Controllers {
    pub pads: [PadIn; PORTS],
    pub connected: u8,
}

impl Controllers {
    /// Whether port `i` (0-3) has a controller.
    pub fn is_connected(&self, i: usize) -> bool {
        i == 0 || self.connected & (1 << i) != 0
    }

    /// The same ports with nothing held (the game is paused).
    pub fn released(self) -> Controllers {
        Controllers { pads: [PadIn::default(); PORTS], connected: self.connected }
    }
}

/// The four controllers from the host: player 1 is the keyboard (`keys`, `half`) and the pads on
/// port 1; players 2-4 are the pads on their ports. `masks`, `axes` and `watch` are each port's
/// `PadPoll::mask`, `Gamepads::axes` and [`PadWatch::poll`].
pub fn controllers(keys: u16, half: bool, masks: [u16; PORTS], axes: [[i16; 4]; PORTS], watch: &PadReport) -> Controllers {
    let pads = std::array::from_fn(|i| {
        if i == 0 {
            controller(keys, masks[0], axes[0], watch.triggers[0], half)
        } else {
            controller(0, masks[i], axes[i], watch.triggers[i], false)
        }
    });
    Controllers { pads, connected: watch.connected | 1 }
}

/// The ports that have a pad, from `basket_app::pads::assign`'s answer (each connected pad's
/// port): a bit per port, port 1's always set (the keyboard drives it).
pub fn connected_mask(port_of: &[Option<usize>]) -> u8 {
    port_of.iter().flatten().filter(|p| **p < PORTS).fold(1, |m, p| m | 1 << p)
}

/// How hard a pad shakes while the game runs its controller's motor (the motor has one speed):
/// both of the pad's motors at this strength.
pub const RUMBLE_STRENGTH: f32 = 0.75;

/// The `Gamepads::set_rumble_dual(port, strong, weak)` calls for the four ports' motors
/// (`Si::rumble`): a running motor shakes both of its pad's motors at [`RUMBLE_STRENGTH`], a
/// stopped one (or a paused or closed game: all false) neither.
pub fn rumble_calls(motors: [bool; PORTS]) -> [(usize, f32, f32); PORTS] {
    std::array::from_fn(|i| {
        let s = if motors[i] { RUMBLE_STRENGTH } else { 0.0 };
        (i, s, s)
    })
}

/// What [`PadWatch`] reads each pass: which ports have a pad, and each port's trigger pulls
/// (0..1; the largest of its pads').
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PadReport {
    pub connected: u8,
    pub triggers: [(f32, f32); PORTS],
}

impl PadReport {
    /// No pads: the keyboard's port, triggers released.
    pub fn keyboard() -> PadReport {
        PadReport { connected: 1, triggers: [(0.0, 0.0); PORTS] }
    }
}

/// A pad's two analog triggers (0..1): gilrs gives them as the value of the LT2 / RT2 buttons
/// on most backends and as the Z axes on some; the larger counts.
fn pad_triggers(pad: &gilrs::Gamepad) -> (f32, f32) {
    let value = |b: Button, axis: gilrs::Axis| {
        let button = pad.button_data(b).map(|d| d.value()).unwrap_or(0.0);
        let axis = pad.axis_data(axis).map(|d| d.value()).unwrap_or(0.0);
        button.max(axis).clamp(0.0, 1.0)
    };
    (value(Button::LeftTrigger2, gilrs::Axis::LeftZ), value(Button::RightTrigger2, gilrs::Axis::RightZ))
}

/// Which ports have a pad, and the pads' analog triggers. `basket_app::pads::Gamepads` assigns
/// pads to ports but does not say which ports are taken, and v0.6.0 gives no trigger values, so
/// this keeps a gilrs instance of its own (it never touches force feedback) and asks `assign`
/// with the same `Ports` and the pads' UUIDs in connection order. Its events keep its pad list
/// current, so pads plugged in or out mid-game are seen at the next pass.
pub struct PadWatch {
    gilrs: Option<gilrs::Gilrs>,
    ports: basket_app::pads::Ports,
}

impl PadWatch {
    pub fn new(ports: basket_app::pads::Ports) -> PadWatch {
        PadWatch { gilrs: gilrs::Gilrs::new().ok(), ports }
    }

    pub fn set_ports(&mut self, ports: basket_app::pads::Ports) {
        self.ports = ports;
    }

    /// The ports with a pad now ([`connected_mask`]) and their triggers; without gamepad
    /// support, port 1 alone with its triggers released.
    pub fn poll(&mut self) -> PadReport {
        let Some(g) = self.gilrs.as_mut() else { return PadReport::keyboard() };
        // the events keep its list of pads and their state current; what they say is `Gamepads`'
        while g.next_event().is_some() {}
        let mut pads: Vec<(usize, [u8; 16], (f32, f32))> =
            g.gamepads().map(|(id, pad)| (usize::from(id), pad.uuid(), pad_triggers(&pad))).collect();
        pads.sort_by_key(|(id, ..)| *id);
        let uuids: Vec<[u8; 16]> = pads.iter().map(|p| p.1).collect();
        let port_of = basket_app::pads::assign(&self.ports, &uuids);
        let mut report = PadReport { connected: connected_mask(&port_of), triggers: [(0.0, 0.0); PORTS] };
        for (port, (_, _, (l, r))) in port_of.iter().zip(&pads) {
            if let Some(t) = port.and_then(|p| report.triggers.get_mut(p)) {
                *t = (t.0.max(*l), t.1.max(*r));
            }
        }
        report
    }
}

/// Drop simultaneous opposite directions (possible when keyboard and pad disagree); the
/// controller cannot report them and some games misbehave.
pub fn sanitize(mask: u16) -> u16 {
    let mut m = mask & ALL;
    if m & (LEFT | RIGHT) == (LEFT | RIGHT) {
        m &= !(LEFT | RIGHT);
    }
    if m & (UP | DOWN) == (UP | DOWN) {
        m &= !(UP | DOWN);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_pause_is_guide_or_a_one_second_z_start_hold() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let combo = Z | START;
        let mut p = PadPause::default();
        assert!(p.update(&[Button::Mode], 0, at(0)), "Guide toggles at once");
        assert!(!p.update(&[], 0, at(16)));
        assert!(!p.update(&[], combo, at(100)));
        assert!(!p.update(&[], combo | A, at(1099)));
        assert!(p.update(&[], combo, at(1100)), "a 1 s hold fires");
        assert!(!p.update(&[], combo, at(3000)), "once per hold");
        assert!(!p.update(&[], START, at(3016)));
        assert!(!p.update(&[], combo, at(3600)));
        assert!(p.update(&[], combo, at(4600)), "release, then hold again");
    }

    #[test]
    fn the_set_is_the_poll_replys_layout() {
        assert_eq!(GC_BUTTONS.names.len(), GC_BUTTONS.bits.len());
        for (n, b) in GC_BUTTONS.names.iter().zip(GC_BUTTONS.bits) {
            assert_eq!(bit(n), *b, "{n}");
            if *b & PAD_BITS != 0 {
                let press: mango_test::Press = format!("0:{n}").parse().unwrap();
                assert_eq!(press.buttons, *b, "{n}: as the harness's presses name it");
            }
        }
        assert_eq!(GC_BUTTONS.bits.iter().fold(0, |m, b| m | b), ALL);
        assert_eq!(GC_BUTTONS.bits.iter().filter(|b| **b & PAD_BITS != 0).count(), 12, "the pad's twelve");
        assert_eq!(CSTICK & PAD_BITS, 0, "the C keys never reach the pad");
        assert_eq!(bit("nonsense"), 0);
        assert_eq!((label(C_LEFT), label(A), label(START)), ("C-Left", "A", "START"));
    }

    #[test]
    fn default_maps_match_the_tables_and_never_take_a_hotkey() {
        let m = default_keymap();
        for (k, b) in [(Key::X, A), (Key::Z, B), (Key::C, X), (Key::S, Y), (Key::A, Z), (Key::Q, L), (Key::I, C_UP), (Key::Enter, START)] {
            assert_eq!(m.key_for(b), k);
        }
        for k in &m.keys {
            assert!(!crate::debug_ui::HOTKEYS.iter().any(|(h, _)| h == k), "{k:?} is a hotkey");
            assert_ne!(*k, Key::LeftShift, "Left Shift is the half push");
        }
        let p = default_padmap();
        assert_eq!((p.button_for(A), p.button_for(B), p.button_for(Z)), (Button::South, Button::West, Button::RightTrigger));
        assert_eq!((p.button_for(L), p.button_for(R)), (Button::LeftTrigger2, Button::RightTrigger2));
        // the menus: A (X) confirms, B (Z) backs out, L/R page, START starts
        let acts = crate::ui::input::actions(&m, &[Key::X, Key::Z, Key::Q, Key::W, Key::Enter], &[Key::Up], 0, 0);
        use crate::ui::input::Action::*;
        assert_eq!(acts, vec![Up, Confirm, Back, PrevPage, NextPage, Start]);
    }

    #[test]
    fn the_sticks_reach_yagcds_range() {
        assert_eq!(stick(0, 0), (0, 0));
        assert_eq!(stick(2000, -2000), (0, 0), "inside the dead zone");
        assert_eq!(stick(32767, 0), (96, 0));
        assert_eq!(stick(0, -32768), (0, 96), "up is negative Y on the host, positive on the GameCube");
        let (x, y) = stick(23170, 23170);
        let r = ((x as f32).powi(2) + (y as f32).powi(2)).sqrt();
        assert!(x == -y && (r - STICK_MAX).abs() <= 1.0, "a full diagonal reaches the rim: {x} {y}");
    }

    #[test]
    fn controller_mixes_keys_pad_sticks_and_triggers() {
        // the keyboard's arrows push the stick, its C keys the C-stick
        let p = controller(LEFT | UP | A | C_RIGHT, 0, [0; 4], (0.0, 0.0), false);
        assert_eq!((p.buttons, p.stick, p.c_stick), (A, (-96, 96), (96, 0)));
        assert_eq!(controller(RIGHT, 0, [0; 4], (0.0, 0.0), true).stick, (48, 0), "Left Shift: half way");
        assert_eq!(controller(LEFT | RIGHT, 0, [0; 4], (0.0, 0.0), false).stick, (0, 0), "opposites cancel");
        // the pad: basket-app folded the left stick into LEFT; the fold goes, the stick stays
        let p = controller(0, LEFT | B, [-32000, 0, 0, 0], (0.0, 0.0), false);
        assert_eq!(p.buttons, B);
        assert!(p.stick.0 < -85 && p.stick.1 == 0, "{:?}", p.stick);
        // the pad's own D-pad is the D-pad, its right stick the C-stick
        assert_eq!(controller(0, DOWN, [0; 4], (0.0, 0.0), false).buttons, DOWN);
        let p = controller(0, 0, [0, 0, 30000, -30000], (0.0, 0.0), false);
        assert_eq!(p.buttons, 0);
        assert!(p.c_stick.0 > 60 && p.c_stick.1 > 60, "{:?}", p.c_stick);
        // a pad stick wins over the keyboard's
        assert_eq!(controller(RIGHT, 0, [0, 32767, 0, 0], (0.0, 0.0), false).stick, (0, -96));
        // the triggers: analog from the watch, fully down with the digital click
        let p = controller(0, 0, [0; 4], (0.5, 0.02), false);
        assert_eq!((p.triggers, p.buttons), ((112, 0), 0), "half a pull, no click; a rest reads released");
        let p = controller(0, R, [0; 4], (0.0, 0.9), false);
        assert_eq!((p.triggers, p.buttons), ((0, 224), R), "the click reads fully down");
        assert_eq!(controller(L, 0, [0; 4], (0.0, 0.0), false).triggers, (224, 0), "the keyboard's L is a full pull");
    }

    #[test]
    fn players_two_to_four_are_their_own_pads() {
        let masks = [0, A | Y, START, Z];
        let axes = [[0; 4], [32767, 0, 0, 0], [0; 4], [0, 0, 0, 30000]];
        let watch = PadReport { connected: 0b0110, triggers: [(0.0, 0.0), (0.0, 0.0), (1.0, 0.0), (0.0, 0.0)] };
        let c = controllers(B | LEFT, false, masks, axes, &watch);
        assert_eq!((c.pads[0].buttons, c.pads[0].stick), (B, (-96, 0)), "the keyboard is player 1's");
        assert_eq!((c.pads[1].buttons, c.pads[1].stick), (A | Y, (96, 0)), "player 2: its pad's buttons and left stick");
        assert_eq!((c.pads[2].buttons, c.pads[2].triggers), (START, (224, 0)), "player 3's trigger");
        assert!(c.pads[3].c_stick.1 < -60, "the right stick is the C-stick: {:?}", c.pads[3].c_stick);
        assert_eq!(c.connected, 0b0111, "port 1 is always plugged in");
        assert!(c.is_connected(0) && c.is_connected(1) && c.is_connected(2) && !c.is_connected(3));
        let r = c.released();
        assert_eq!((r.pads, r.connected), ([PadIn::default(); PORTS], c.connected), "paused: nothing held, nothing unplugged");
        assert!(Controllers::default().is_connected(0));
    }

    #[test]
    fn connected_ports_follow_the_assignment() {
        use basket_app::pads::{Ports, assign};
        assert_eq!(connected_mask(&[]), 0b0001, "no pads: the keyboard's port");
        let (a, b, c) = ([1u8; 16], [2u8; 16], [3u8; 16]);
        let ports = Ports::Assigned { count: 4, ids: vec![] };
        assert_eq!(connected_mask(&assign(&ports, &[a, b])), 0b0011);
        // a pad pinned to player 3 takes port 3, the others fill ports 1 and 2
        let pinned = Ports::Assigned { count: 4, ids: vec![[9; 16], [8; 16], c] };
        assert_eq!(connected_mask(&assign(&pinned, &[c])), 0b0101);
        assert_eq!(connected_mask(&assign(&pinned, &[a, c, b])), 0b0111);
        assert_eq!(connected_mask(&[None, Some(7)]), 0b0001, "a fifth pad has no port");
    }

    #[test]
    fn triggers_read_released_at_rest_and_224_fully_down() {
        assert_eq!((trigger(0.0), trigger(0.04), trigger(f32::NAN)), (0, 0, 0));
        assert_eq!((trigger(1.0), trigger(1.5)), (224, 224));
        assert_eq!(trigger(0.25), 56);
    }

    #[test]
    fn rumble_runs_both_pad_motors_while_the_controller_motor_runs() {
        let calls = rumble_calls([true, false, false, true]);
        assert_eq!(calls, [(0, RUMBLE_STRENGTH, RUMBLE_STRENGTH), (1, 0.0, 0.0), (2, 0.0, 0.0), (3, RUMBLE_STRENGTH, RUMBLE_STRENGTH)]);
        assert!(rumble_calls([false; PORTS]).iter().all(|(_, s, w)| *s == 0.0 && *w == 0.0), "stopped: every port off");
    }

    #[test]
    fn sanitize_opposites() {
        assert_eq!(sanitize(LEFT | RIGHT | A), A);
        assert_eq!(sanitize(UP | DOWN | LEFT), LEFT);
    }
}
