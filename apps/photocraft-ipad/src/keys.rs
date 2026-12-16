//! On-screen Alt, Shift and Space keys for an iPad without a keyboard.
//!
//! PhotoCraft follows Photoshop's keyboard-modified clicks: Alt-click sets the Clone Stamp and
//! Healing Brush source and samples a colour while painting, Shift constrains lines and adds to
//! selections, and holding Space drags with the Hand tool. Each key here is a toggle: tap it to
//! hold the key down, tap again to let go. A held key is added to every input event, as a real
//! keyboard's would be.

use egui::{Event, Modifiers, RawInput};
use photocraft_ui_egui::i18n;

use crate::gestures::space;

#[derive(Debug, Default)]
pub struct Keys {
    pub alt: bool,
    pub shift: bool,
    pub space: bool,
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

    /// The key bar, floating over the bottom left of the canvas area.
    pub fn show(&mut self, ctx: &egui::Context) {
        let size = egui::vec2(64.0, 44.0);
        egui::Area::new(egui::Id::new("photocraft-ipad-keys")).order(egui::Order::Foreground).anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(12.0, -40.0)).show(
            ctx,
            |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (label, on) in [("Alt", &mut self.alt), ("Shift", &mut self.shift), ("Space", &mut self.space)] {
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
