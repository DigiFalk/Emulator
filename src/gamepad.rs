//! Vindt controllers vanzelf (ook die van de handheld) en leest ze op een eigen thread, zodat het
//! scherm stil kan staan (en geen accu verbruikt) tot er echt iets gebeurt.

use crate::nx::input::{button, Pad};
use gilrs::{Axis, Button, EventType, Gamepad, Gilrs};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Up,
    Down,
    Left,
    Right,
    PrevSystem,
    NextSystem,
    Accept,
    Back,
    Rescan,
    SwitchEngine,
    Menu,
    Settings,
    Search,
    /// De knop waar het instellingenscherm om vroeg; hoort bij `Shared::active`.
    Captured(u32),
}

/// Switch-knop, naam, en de knop op de controller die er standaard bij hoort.
/// Op dezelfde plek als op een Switch: A zit rechts, B onder.
pub const BUTTONS: [(u64, &str, Button, &str); 16] = [
    (button::A, "A", Button::East, "rechts"),
    (button::B, "B", Button::South, "onder"),
    (button::X, "X", Button::North, "boven"),
    (button::Y, "Y", Button::West, "links"),
    (button::L, "L", Button::LeftTrigger, "schouder links"),
    (button::R, "R", Button::RightTrigger, "schouder rechts"),
    (button::ZL, "ZL", Button::LeftTrigger2, "trekker links"),
    (button::ZR, "ZR", Button::RightTrigger2, "trekker rechts"),
    (button::PLUS, "Plus", Button::Start, "menuknop rechts"),
    (button::MINUS, "Min", Button::Select, "menuknop links"),
    (button::STICK_L, "Linkerstick", Button::LeftThumb, "linkerstick indrukken"),
    (button::STICK_R, "Rechterstick", Button::RightThumb, "rechterstick indrukken"),
    (button::UP, "Omhoog", Button::DPadUp, "D-pad omhoog"),
    (button::DOWN, "Omlaag", Button::DPadDown, "D-pad omlaag"),
    (button::LEFT, "Links", Button::DPadLeft, "D-pad links"),
    (button::RIGHT, "Rechts", Button::DPadRight, "D-pad rechts"),
];

/// Eigen indeling per controller: naam van de Switch-knop naar knopcode.
pub type Layout = BTreeMap<String, u32>;
pub type Layouts = BTreeMap<String, Layout>;

/// Soort controller; bepaalt wat er op de knoppen staat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Xbox,
    DualSense,
    DualShock4,
    DualShock3,
    Switch,
    Deck,
}

impl Kind {
    /// Op het USB-kenmerk van de maker, anders op naam. De meeste andere controllers, ook die van
    /// handhelds, hebben de letters van een Xbox-controller.
    fn of(vendor: Option<u16>, product: Option<u16>, name: &str) -> Self {
        let name = name.to_lowercase();
        let named = |words: &[&str]| words.iter().any(|w| name.contains(w));
        match (vendor, product) {
            (Some(0x054C), Some(0x0268)) => Kind::DualShock3,
            (Some(0x054C), Some(0x05C4 | 0x09CC | 0x0BA0)) => Kind::DualShock4,
            (Some(0x054C), _) => Kind::DualSense,
            (Some(0x057E), _) => Kind::Switch,
            (Some(0x28DE), Some(0x1205)) => Kind::Deck,
            _ if named(&["dualsense", "ps5"]) => Kind::DualSense,
            _ if named(&["dualshock 4", "ps4"]) => Kind::DualShock4,
            _ if named(&["ps3", "playstation(r)3", "playstation 3"]) => Kind::DualShock3,
            _ if named(&["nintendo", "joy-con"]) => Kind::Switch,
            _ if named(&["steam deck"]) => Kind::Deck,
            _ => Kind::Xbox,
        }
    }
}

/// Een gevonden controller.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// Herkent dit type controller de volgende keer.
    pub key: String,
    pub name: String,
    pub kind: Kind,
    pub defaults: [Option<u32>; 16],
}

impl Info {
    /// Welke knopcode bij elke Switch-knop hoort.
    pub fn codes(&self, layout: Option<&Layout>) -> [Option<u32>; 16] {
        std::array::from_fn(|i| layout.and_then(|l| l.get(BUTTONS[i].1).copied()).or(self.defaults[i]))
    }

    /// Zet `code` op Switch-knop `target`. Had een andere knop die code, dan ruilen ze,
    /// zodat er nooit een knop onbereikbaar wordt.
    pub fn assign(&self, layout: &mut Layout, target: usize, code: u32) {
        let codes = self.codes(Some(layout));
        for (i, (_, name, ..)) in BUTTONS.iter().enumerate() {
            if i != target && codes[i] == Some(code) {
                match codes[target] {
                    Some(old) => layout.insert(name.to_string(), old),
                    None => layout.remove(*name),
                };
            }
        }
        layout.insert(BUTTONS[target].1.into(), code);
        layout.retain(|name, code| BUTTONS.iter().zip(&self.defaults).any(|(b, d)| b.1 == name && *d != Some(*code)));
    }

    /// Op welke plek (nummer in `BUTTONS`) de knop met deze code zit; extra knoppen hebben er geen.
    pub fn place(&self, code: u32) -> Option<usize> {
        self.defaults.iter().position(|d| *d == Some(code))
    }

    pub fn describe(&self, code: Option<u32>) -> String {
        let Some(code) = code else { return "–".into() };
        self.place(code).map_or_else(|| format!("knop {code}"), |i| BUTTONS[i].3.into())
    }
}

/// Wat het scherm en de controllerthread delen.
#[derive(Default)]
pub struct Shared {
    /// Aan zolang een externe engine draait; dan negeren we alle knoppen.
    pub paused: AtomicBool,
    /// De eerstvolgende knop hoort bij het instellingenscherm.
    pub capture: AtomicBool,
    /// Stand van alle controllers samen, voor spellen in onze eigen kern.
    pub pad: Mutex<Pad>,
    pub layouts: Mutex<Layouts>,
    /// De controller die het laatst is gebruikt.
    pub active: Mutex<Option<Info>>,
}

pub fn listen(shared: Arc<Shared>, wake: impl Fn() + Send + 'static) -> Receiver<Action> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let Ok(mut gilrs) = Gilrs::new() else { return };
        *shared.active.lock().unwrap() = gilrs.gamepads().next().map(|(_, pad)| info(pad));
        wake();
        let mut held: Option<(Action, Instant)> = None;
        let (mut stick, mut at) = (None, [0.0f32; 2]);
        loop {
            let timeout = held.map(|(_, at)| at.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
            let event = gilrs.next_event_blocking(Some(timeout.unwrap_or(Duration::from_secs(60))));
            if let Some(event) = &event {
                *shared.pad.lock().unwrap() = read_all(&gilrs, &shared.layouts.lock().unwrap());
                let mut active = shared.active.lock().unwrap();
                let before = active.as_ref().map(|i| i.key.clone());
                match event.event {
                    EventType::Connected | EventType::ButtonPressed(..) => *active = Some(info(gilrs.gamepad(event.id))),
                    EventType::Disconnected => *active = gilrs.gamepads().next().map(|(_, pad)| info(pad)),
                    _ => {}
                }
                if active.as_ref().map(|i| &i.key) != before.as_ref() || matches!(event.event, EventType::Connected | EventType::Disconnected) {
                    wake();
                }
            }
            let mut action = None;
            match event.map(|e| e.event) {
                Some(EventType::ButtonPressed(_, code)) if shared.capture.swap(false, Ordering::Relaxed) => {
                    action = Some(Action::Captured(code.into_u32()));
                }
                Some(EventType::ButtonPressed(button, _)) => action = map(button),
                Some(EventType::ButtonReleased(Button::DPadUp | Button::DPadDown | Button::DPadLeft | Button::DPadRight, _) | EventType::Disconnected) => held = None,
                Some(EventType::AxisChanged(axis @ (Axis::LeftStickX | Axis::LeftStickY), value, _)) => {
                    at[(axis == Axis::LeftStickY) as usize] = value;
                    let now = direction(at, stick);
                    if now != stick {
                        stick = now;
                        held = None;
                        action = now;
                    }
                }
                _ => {}
            }
            if shared.paused.load(Ordering::Relaxed) {
                held = None;
                continue;
            }
            let now = Instant::now();
            if let Some(a) = action {
                held = matches!(a, Action::Up | Action::Down | Action::Left | Action::Right).then_some((a, now + Duration::from_millis(400)));
            } else if let Some((a, at)) = held.filter(|(_, at)| *at <= now) {
                action = Some(a);
                held = Some((a, at.max(now) + Duration::from_millis(90)));
            }
            if let Some(a) = action {
                if tx.send(a).is_err() {
                    return;
                }
                wake();
            }
        }
    });
    rx
}

fn key(pad: Gamepad<'_>) -> String {
    pad.uuid().iter().map(|b| format!("{b:02x}")).collect()
}

fn info(pad: Gamepad<'_>) -> Info {
    let defaults = BUTTONS.map(|(_, _, b, _)| pad.button_code(b).map(|c| c.into_u32()));
    // De naam van het systeem zelf telt ook mee: die uit de lijst is soms algemeen.
    let kind = Kind::of(pad.vendor_id(), pad.product_id(), &format!("{} {}", pad.name(), pad.os_name()));
    Info { key: key(pad), name: pad.name().into(), kind, defaults }
}

/// Alle controllers tellen mee; zo stoort een stille controller nooit een andere.
fn read_all(gilrs: &Gilrs, layouts: &Layouts) -> Pad {
    let mut all = Pad::default();
    let furthest = |a: [f32; 2], b: [f32; 2]| if a[0].hypot(a[1]) >= b[0].hypot(b[1]) { a } else { b };
    for (_, pad) in gilrs.gamepads() {
        let codes = info(pad).codes(layouts.get(&key(pad)));
        for (code, _) in pad.state().buttons().filter(|(_, data)| data.is_pressed()) {
            let code = Some(code.into_u32());
            all.buttons |= BUTTONS.iter().zip(codes).filter(|(_, c)| *c == code).fold(0, |all, (b, _)| all | b.0);
        }
        all.left = furthest(all.left, [pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY)]);
        all.right = furthest(all.right, [pad.value(Axis::RightStickX), pad.value(Axis::RightStickY)]);
    }
    all
}

/// Richting van de stick in het menu. Loslaten vraagt minder uitslag dan indrukken, tegen trillen.
fn direction([x, y]: [f32; 2], now: Option<Action>) -> Option<Action> {
    let limit = if now.is_none() { 0.6 } else { 0.4 };
    if x.abs().max(y.abs()) <= limit {
        return None;
    }
    Some(match (x.abs() > y.abs(), x > 0.0, y > 0.0) {
        (true, true, _) => Action::Right,
        (true, false, _) => Action::Left,
        (false, _, true) => Action::Up,
        (false, _, false) => Action::Down,
    })
}

fn map(button: Button) -> Option<Action> {
    Some(match button {
        Button::DPadUp => Action::Up,
        Button::DPadDown => Action::Down,
        Button::DPadLeft => Action::Left,
        Button::DPadRight => Action::Right,
        Button::LeftTrigger => Action::PrevSystem,
        Button::RightTrigger => Action::NextSystem,
        Button::LeftTrigger2 => Action::Search,
        Button::South => Action::Accept,
        Button::East => Action::Back,
        Button::North => Action::Rescan,
        Button::West => Action::SwitchEngine,
        Button::Start => Action::Menu,
        Button::Select => Action::Settings,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stick_directions() {
        assert_eq!(direction([0.5, 0.0], None), None);
        assert_eq!(direction([0.5, 0.1], Some(Action::Right)), Some(Action::Right));
        assert_eq!(direction([-0.7, 0.3], None), Some(Action::Left));
        assert_eq!(direction([0.2, -0.9], None), Some(Action::Down));
        assert_eq!(direction([0.2, 0.9], None), Some(Action::Up));
    }

    #[test]
    fn controllers_are_recognised() {
        assert_eq!(Kind::of(Some(0x054C), Some(0x0CE6), "Wireless Controller"), Kind::DualSense);
        assert_eq!(Kind::of(Some(0x054C), Some(0x09CC), "Wireless Controller"), Kind::DualShock4);
        assert_eq!(Kind::of(Some(0x057E), Some(0x2009), "Pro Controller"), Kind::Switch);
        assert_eq!(Kind::of(Some(0x045E), Some(0x028E), "Xbox 360 Controller"), Kind::Xbox);
        assert_eq!(Kind::of(Some(0x17EF), Some(0x6182), "Legion Controller for Windows"), Kind::Xbox);
        assert_eq!(Kind::of(None, None, "PS5 Controller"), Kind::DualSense);
    }

    #[test]
    fn remapping_swaps_and_forgets_defaults() {
        let info = Info { key: "k".into(), name: "n".into(), kind: Kind::Xbox, defaults: std::array::from_fn(|i| (i < 15).then_some(100 + i as u32)) };
        let mut layout = Layout::new();
        info.assign(&mut layout, 0, 101); // A op de knop van B
        let codes = info.codes(Some(&layout));
        assert_eq!((codes[0], codes[1]), (Some(101), Some(100)));
        info.assign(&mut layout, 0, 100); // en weer terug
        assert!(layout.is_empty(), "{layout:?}");

        info.assign(&mut layout, 2, 999); // extra knop achterop
        assert_eq!(info.codes(Some(&layout))[2], Some(999));
        assert_eq!(info.describe(Some(999)), "knop 999");
        info.assign(&mut layout, 2, 102);
        assert!(layout.is_empty());
        info.assign(&mut layout, 15, 104); // had zelf geen knop
        assert_eq!(info.codes(Some(&layout))[15], Some(104));
    }
}
