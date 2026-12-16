//! On-screen Alt, Shift and Space keys for an iPad without a keyboard.
//!
//! PhotoCraft follows Photoshop's keyboard-modified clicks: Alt-click sets the Clone Stamp and
//! Healing Brush source and samples a colour while painting, Shift constrains lines and adds to
//! selections, and holding Space drags with the Hand tool. Each key here is a toggle: tap it to
//! hold the key down, tap again to let go. A held key is added to every input event, as a real
//! keyboard's would be.
//!
//! The Right-click key makes the next tap, with the Pencil or a finger, a right-click (context
//! menus), then lets go by itself.

use egui::{Event, Modifiers, RawInput};
use photocraft_ui_egui::i18n;

use crate::gestures::space;

#[derive(Debug, Default)]
pub struct Keys {
    pub alt: bool,
    pub shift: bool,
    pub space: bool,
    /// The next tap is a right-click.
    pub right_click: bool,
    /// A press turned into a right-click is down: its release turns too.
    right_down: bool,
    /// Space as last sent to egui, so a toggle sends exactly one press or release.
    space_sent: bool,
    /// The modifiers a hardware keyboard holds (its last `ModifiersChanged`).
    hardware: Modifiers,
    /// The modifiers last announced to egui.
    sent: Modifiers,
}

impl Keys {
    /// The modifiers the on-screen keys hold.
    pub fn modifiers(&self) -> Modifiers {
        Modifiers { alt: self.alt, shift: self.shift, ..Modifiers::NONE }
    }

    /// Add the held keys to a frame's input (egui follows modifiers through
    /// `ModifiersChanged` events and each event's own modifiers), and a Space press or release
    /// when that key was toggled. Returns the modifiers now held, keyboard and on-screen.
    pub fn apply(&mut self, input: &mut RawInput) -> Modifiers {
        let held = self.modifiers();
        let mut announced = false;
        for event in &mut input.events {
            match event {
                Event::ModifiersChanged(modifiers) => {
                    self.hardware = *modifiers;
                    *modifiers |= held;
                    announced = true;
                }
                Event::Key { modifiers, .. } | Event::PointerButton { modifiers, .. } | Event::MouseWheel { modifiers, .. } => *modifiers |= held,
                _ => {}
            }
        }
        let now = self.hardware | held;
        if now != self.sent && !announced {
            input.events.insert(0, Event::ModifiersChanged(now));
        }
        self.sent = now;
        if self.space != self.space_sent {
            self.space_sent = self.space;
            input.events.insert(0, space(self.space, now));
        }
        now
    }

    /// Turn the next primary press and its release into a right-click when the Right-click key
    /// is on, then let the key go. Runs on the finished events (after palm rejection and gestures).
    pub fn right_click(&mut self, events: &mut [Event]) {
        for event in events {
            let Event::PointerButton { button, pressed, .. } = event else { continue };
            if *button != egui::PointerButton::Primary {
                continue;
            }
            if *pressed && self.right_click && !self.right_down {
                *button = egui::PointerButton::Secondary;
                self.right_down = true;
            } else if !*pressed && self.right_down {
                *button = egui::PointerButton::Secondary;
                self.right_down = false;
                self.right_click = false;
            }
        }
    }

    /// The key bar, floating over the bottom left of the canvas area.
    pub fn show(&mut self, ctx: &egui::Context) {
        let size = egui::vec2(64.0, 44.0);
        egui::Area::new(egui::Id::new("photocraft-ipad-keys")).order(egui::Order::Foreground).anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(12.0, -40.0)).show(
            ctx,
            |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let keys = [("Alt", &mut self.alt), ("Shift", &mut self.shift), ("Space", &mut self.space), ("Right-click", &mut self.right_click)];
                        for (label, on) in keys {
                            let button = egui::Button::new(i18n::t(label).to_owned()).selected(*on).min_size(size);
                            let response = ui.add(button).on_hover_text(i18n::t("Tap to hold the key down, tap again to let go").to_owned());
                            if response.clicked() {
                                *on = !*on;
                            }
                        }
                    });
                });
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press() -> Event {
        Event::PointerButton { pos: egui::pos2(1.0, 1.0), button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }
    }

    #[test]
    fn held_keys_reach_the_frame_and_its_clicks() {
        let mut keys = Keys { alt: true, ..Default::default() };
        let mut input = RawInput { events: vec![press()], ..Default::default() };
        assert!(keys.apply(&mut input).alt);
        assert!(input.events.iter().any(|e| matches!(e, Event::ModifiersChanged(m) if m.alt)), "egui hears Alt go down");
        assert!(input.events.iter().any(|e| matches!(e, Event::PointerButton { modifiers, .. } if modifiers.alt)), "an Alt-click, as from a keyboard");
        keys.alt = false;
        let mut input = RawInput::default();
        keys.apply(&mut input);
        assert!(input.events.iter().any(|e| matches!(e, Event::ModifiersChanged(m) if !m.alt)), "and come back up");
    }

    #[test]
    fn the_right_click_key_turns_one_tap() {
        let button = |pressed| Event::PointerButton { pos: egui::pos2(1.0, 1.0), button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let secondary = |e: &Event| matches!(e, Event::PointerButton { button: egui::PointerButton::Secondary, .. });
        let mut keys = Keys { right_click: true, ..Default::default() };
        let mut events = vec![button(true), button(false)];
        keys.right_click(&mut events);
        assert!(events.iter().all(secondary), "press and release both right");
        assert!(!keys.right_click, "the key lets go after one tap");
        let mut events = vec![button(true), button(false)];
        keys.right_click(&mut events);
        assert!(!events.iter().any(secondary), "the next tap is a normal click");
    }

    #[test]
    fn space_is_pressed_once_and_released_once() {
        let mut keys = Keys { space: true, ..Default::default() };
        let count = |input: &RawInput, pressed: bool| {
            input.events.iter().filter(|e| matches!(e, Event::Key { key: egui::Key::Space, pressed: p, .. } if *p == pressed)).count()
        };
        let mut input = RawInput::default();
        keys.apply(&mut input);
        assert_eq!(count(&input, true), 1);
        let mut input = RawInput::default();
        keys.apply(&mut input);
        assert_eq!(count(&input, true), 0, "held: no repeat presses");
        keys.space = false;
        let mut input = RawInput::default();
        keys.apply(&mut input);
        assert_eq!(count(&input, false), 1);
    }
}
