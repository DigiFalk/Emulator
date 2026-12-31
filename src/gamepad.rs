//! Leest de controller op een eigen thread, zodat het scherm stil kan staan (en geen accu
//! verbruikt) tot er echt iets gebeurt.

use gilrs::{Axis, Button, EventType, Gilrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Up,
    Down,
    PrevSystem,
    NextSystem,
    Accept,
    Back,
    Rescan,
    SwitchEngine,
    Menu,
}

/// `paused` staat aan zolang een game draait; dan negeren we alle knoppen.
pub fn listen(paused: Arc<AtomicBool>, wake: impl Fn() + Send + 'static) -> Receiver<Action> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let Ok(mut gilrs) = Gilrs::new() else { return };
        let mut held: Option<(Action, Instant)> = None;
        let mut stick = 0i8;
        loop {
            let timeout = held.map(|(_, at)| at.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
            let event = gilrs.next_event_blocking(Some(timeout.unwrap_or(Duration::from_secs(60))));
            let mut action = None;
            match event.map(|e| e.event) {
                Some(EventType::ButtonPressed(button, _)) => action = map(button),
                Some(EventType::ButtonReleased(Button::DPadUp | Button::DPadDown, _) | EventType::Disconnected) => held = None,
                Some(EventType::AxisChanged(Axis::LeftStickY, value, _)) => {
                    // Verschillende drempels voor in en uit, tegen trillen rond het midden.
                    let limit = if stick == 0 { 0.6 } else { 0.4 };
                    let now = if value > limit { 1 } else if value < -limit { -1 } else { 0 };
                    if now != stick {
                        stick = now;
                        held = None;
                        action = match now {
                            1 => Some(Action::Up),
                            -1 => Some(Action::Down),
                            _ => None,
                        };
                    }
                }
                _ => {}
            }
            if paused.load(Ordering::Relaxed) {
                held = None;
                continue;
            }
            let now = Instant::now();
            if let Some(a) = action {
                held = matches!(a, Action::Up | Action::Down).then_some((a, now + Duration::from_millis(400)));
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

fn map(button: Button) -> Option<Action> {
    Some(match button {
        Button::DPadUp => Action::Up,
        Button::DPadDown => Action::Down,
        Button::DPadLeft | Button::LeftTrigger => Action::PrevSystem,
        Button::DPadRight | Button::RightTrigger => Action::NextSystem,
        Button::South => Action::Accept,
        Button::East => Action::Back,
        Button::North => Action::Rescan,
        Button::West => Action::SwitchEngine,
        Button::Start => Action::Menu,
        _ => return None,
    })
}
