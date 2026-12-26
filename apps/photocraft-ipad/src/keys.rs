//! The key bar: a small floating pill with the keys an iPad without a keyboard lacks.
//!
//! PhotoCraft follows Photoshop's keyboard-modified clicks: Alt-click sets the Clone Stamp and
//! Healing Brush source and samples a colour while painting, Shift constrains lines and adds to
//! selections, Ctrl is the Move tool, and holding Space drags with the Hand tool. Tap a key to lock
//! it down and again to let go, or hold it with a finger while the Pencil works. A held key is
//! added to every input event, as a real keyboard's would be.
//!
//! The arrow makes the next tap a right-click, then lets go by itself. Beside it are Fit, Save,
//! pictures, the on-screen keyboard (which adds a row with Esc, Tab, the arrows and Enter) and
//! a menu. The grip moves the bar when dragged and folds it when tapped.
//!
//! The keys read the touches themselves ([`Keys::touches`]): egui follows one pointer, which is
//! the Pencil while a finger holds a key, and a tap that egui saw would take the keyboard away
//! from the text being typed.

use egui::{Color32, Event, Key, Modifiers, Pos2, RawInput, Rect, Response, Sense, TouchId, TouchPhase, Vec2};
use photocraft_ipad_media::{Media, Source};
use photocraft_ui_egui::{i18n, icons};

use crate::gestures::space;
use crate::hardware::{COMMAND, press};

/// A finger that leaves a key within this many seconds tapped it; a longer one held it.
const TAP_TIME: f64 = 0.35;
/// Height of the bar's buttons, and the least width.
const SIZE: f32 = 32.0;
const GAP: f32 = 4.0;
/// The bar keeps this far above the on-screen keyboard.
const ABOVE: f32 = 8.0;

const PILL: Color32 = Color32::from_rgb(28, 28, 32);
const EDGE: Color32 = Color32::from_rgb(62, 62, 68);
const BUTTON: Color32 = Color32::from_rgb(50, 50, 55);
const HOVERED: Color32 = Color32::from_rgb(66, 66, 72);
const ON: Color32 = Color32::from_rgb(10, 132, 255);
const INK: Color32 = Color32::from_rgb(242, 242, 245);

/// What a button on the bar asks the shell for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Picture(Source),
    /// The editor's own clipboard, or else the iPad's.
    Paste,
    /// A copy of the document in iCloud Drive or on a USB drive.
    Export,
    /// An editor command, by id.
    Command(&'static str),
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    Shift,
    Alt,
    Command,
    Space,
}

/// A key that reads touches itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pad {
    Hold(Hold),
    Send(Key),
    Keyboard,
}

/// A finger on a key.
#[derive(Clone, Copy, Debug)]
struct Finger {
    id: TouchId,
    pad: Pad,
    since: f64,
    /// Something else was touched meanwhile, so the key was held for it.
    used: bool,
}

#[derive(Debug, Default)]
pub struct Keys {
    /// Keys locked down with a tap.
    locked: Vec<Hold>,
    fingers: Vec<Finger>,
    /// Where the keys were last shown.
    pads: Vec<(Rect, Pad)>,
    /// Key events of the bar for the next frame.
    queue: Vec<Event>,
    /// The on-screen keyboard is wanted although no text is edited, for shortcuts.
    pub keyboard: bool,
    /// The keyboard button asked for the keyboard since the last [`Self::take_again`].
    again: bool,
    /// The next tap is a right-click.
    right_click: bool,
    /// A press turned into a right-click is down: its release turns too.
    right_down: bool,
    /// Where the bar was last shown: taps on it stay taps.
    bar: Option<Rect>,
    /// The bar's bottom left corner, from the window's.
    at: Vec2,
    folded: bool,
    /// The place to remember: `at` when it was last let go.
    kept: [i32; 2],
    /// Space as last sent to egui, so a toggle sends exactly one press or release.
    space_sent: bool,
    /// The modifiers a hardware keyboard holds (its last `ModifiersChanged`).
    hardware: Modifiers,
    /// The modifiers last announced to egui.
    sent: Modifiers,
}

/// The bar's layer: a touch belongs to its keys only where nothing covers them.
pub fn layer() -> egui::LayerId {
    egui::LayerId::new(egui::Order::Foreground, egui::Id::new("photocraft-ipad-keys"))
}

impl Keys {
    /// The bar where an earlier session left it.
    pub fn new(kept: [i32; 2], folded: bool) -> Self {
        Self { at: egui::vec2(kept[0] as f32, kept[1] as f32), folded, kept, ..Self::default() }
    }

    /// Where the bar is and whether it is folded, to be remembered.
    pub fn place(&self) -> ([i32; 2], bool) {
        (self.kept, self.folded)
    }

    fn holds(&self, key: Hold) -> bool {
        self.locked.contains(&key) || self.fingers.iter().any(|f| f.pad == Pad::Hold(key))
    }

    /// The Space key is held.
    pub fn space(&self) -> bool {
        self.holds(Hold::Space)
    }

    /// The modifiers the on-screen keys hold.
    pub fn modifiers(&self) -> Modifiers {
        let held = Modifiers { alt: self.holds(Hold::Alt), shift: self.holds(Hold::Shift), ..Modifiers::NONE };
        if self.holds(Hold::Command) { held | COMMAND } else { held }
    }

    /// Whether the keyboard button asked for the keyboard since the last call.
    pub fn take_again(&mut self) -> bool {
        std::mem::take(&mut self.again)
    }

    /// Take the touches on the keys out of a frame's events and act on them. `on_bar(pos)`:
    /// nothing covers the bar there.
    pub fn touches(&mut self, events: &mut Vec<Event>, now: f64, on_bar: impl Fn(Pos2) -> bool) {
        events.retain(|event| {
            let Event::Touch { id, phase, pos, .. } = event else { return true };
            match phase {
                TouchPhase::Start => {
                    let pad = self.pads.iter().find(|(rect, _)| rect.expand(GAP * 0.5).contains(*pos)).map(|(_, pad)| *pad);
                    let Some(pad) = pad.filter(|_| on_bar(*pos)) else {
                        self.fingers.iter_mut().for_each(|f| f.used = true);
                        return true;
                    };
                    self.fingers.push(Finger { id: *id, pad, since: now, used: false });
                    if let Pad::Send(key) = pad {
                        self.queue.push(press(key, true, Modifiers::NONE));
                    }
                    false
                }
                TouchPhase::Move => !self.fingers.iter().any(|f| f.id == *id),
                TouchPhase::End | TouchPhase::Cancel => {
                    let Some(i) = self.fingers.iter().position(|f| f.id == *id) else { return true };
                    let finger = self.fingers.remove(i);
                    let tapped = *phase == TouchPhase::End && !finger.used && now - finger.since < TAP_TIME;
                    match finger.pad {
                        Pad::Send(key) => self.queue.push(press(key, false, Modifiers::NONE)),
                        Pad::Hold(_) if !tapped => self.unlock(finger.pad),
                        pad if tapped => self.tap(pad),
                        _ => {}
                    }
                    false
                }
            }
        });
    }

    fn unlock(&mut self, pad: Pad) {
        self.locked.retain(|key| Pad::Hold(*key) != pad);
    }

    fn tap(&mut self, pad: Pad) {
        match pad {
            Pad::Hold(key) if self.locked.contains(&key) => self.unlock(pad),
            Pad::Hold(key) => self.locked.push(key),
            Pad::Send(key) => self.queue.extend([press(key, true, Modifiers::NONE), press(key, false, Modifiers::NONE)]),
            Pad::Keyboard => {
                self.keyboard = !self.keyboard;
                self.again = self.keyboard;
            }
        }
    }

    /// Add the held keys to a frame's input (egui follows modifiers through
    /// `ModifiersChanged` events and each event's own modifiers), and a Space press or release
    /// when that key was toggled. Returns the modifiers now held, keyboard and on-screen.
    pub fn apply(&mut self, input: &mut RawInput) -> Modifiers {
        input.events.append(&mut self.queue);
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
        if self.space() != self.space_sent {
            self.space_sent = self.space();
            input.events.insert(0, space(self.space_sent, now));
        }
        now
    }

    /// Turn the next primary press and its release into a right-click when the Right-click key
    /// is on, then let the key go. Runs before the gestures add theirs, so a one-finger pan stays a
    /// pan. Taps on the bar itself stay clicks: Alt and Right-click can be combined.
    pub fn right_click(&mut self, events: &mut [Event]) {
        for event in events {
            let Event::PointerButton { pos, button, pressed, .. } = event else { continue };
            if *button != egui::PointerButton::Primary {
                continue;
            }
            if *pressed && self.right_click && !self.right_down && !self.bar.is_some_and(|bar| bar.contains(*pos)) {
                *button = egui::PointerButton::Secondary;
                self.right_down = true;
            } else if !*pressed && self.right_down {
                *button = egui::PointerButton::Secondary;
                self.right_down = false;
                self.right_click = false;
            }
        }
    }

    /// Show the bar. `typing`: the on-screen keyboard is wanted; its top edge is `keyboard`.
    pub fn show(&mut self, ctx: &egui::Context, typing: bool, keyboard: Option<f32>) -> Option<Ask> {
        let mut ask = None;
        let window = ctx.content_rect();
        let mut corner = window.left_bottom() + egui::vec2(self.at.x, -self.at.y);
        if let Some(top) = keyboard.filter(|_| typing) {
            corner.y = corner.y.min(top - ABOVE);
        }
        self.pads.clear();
        let bar = egui::Area::new(layer().id).order(layer().order).pivot(egui::Align2::LEFT_BOTTOM).fixed_pos(corner).constrain_to(window).show(ctx, |ui| {
            let frame = egui::Frame::new().fill(PILL).stroke(egui::Stroke::new(1.0, EDGE)).corner_radius(20.0).inner_margin(egui::Margin::symmetric(6, 4));
            frame.show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(GAP);
                if typing && !self.folded {
                    ui.horizontal(|ui| {
                        for (label, key, name) in TYPING {
                            self.pad(ui, label, name, Pad::Send(key), false);
                        }
                    });
                }
                ui.horizontal(|ui| self.row(ui, typing, &mut ask));
            });
        });
        let rect = bar.response.rect;
        self.bar = Some(rect);
        // Dragged past an edge, the bar stops there, and so does the place it is kept at.
        self.at = self.at.clamp(Vec2::ZERO, (window.size() - rect.size()).max(Vec2::ZERO));
        ask
    }

    fn row(&mut self, ui: &mut egui::Ui, typing: bool, ask: &mut Option<Ask>) {
        let (name, face) = if self.folded { ("Show the keys", Face::Text("Ctrl")) } else { ("Drag to move, tap to fold", Face::Icon("chevron-left")) };
        let grip = button(ui, face, name, false, Sense::click_and_drag());
        self.at += egui::vec2(grip.drag_delta().x, -grip.drag_delta().y);
        if grip.drag_stopped() {
            self.kept = [self.at.x.round() as i32, self.at.y.round() as i32];
        }
        if grip.clicked() {
            self.folded = !self.folded;
            // A key nobody can see doesn't stay down.
            self.locked.clear();
            self.right_click = false;
        }
        if self.folded {
            return;
        }
        for (label, key, name) in HOLDS {
            self.pad(ui, label, name, Pad::Hold(key), self.holds(key));
        }
        if button(ui, Face::Icon("mouse-pointer-2"), "Right-click with the next tap", self.right_click, Sense::click()).clicked() {
            self.right_click = !self.right_click;
        }
        for (label, id, name) in [("Fit", "view.fitOnScreen", "Fit on Screen"), ("Save", "file.save", "Save")] {
            if button(ui, Face::Text(label), name, false, Sense::click()).clicked() {
                *ask = Some(Ask::Command(id));
            }
        }
        if Media::available() {
            let add = button(ui, Face::Icon("plus"), "Add picture", false, Sense::click());
            menu(&add, &PICTURES, ask);
        }
        self.pad(ui, "Aa", "Keyboard", Pad::Keyboard, typing);
        let more = button(ui, Face::Icon("ellipsis"), "More", false, Sense::click());
        let more_items: &[(&str, Ask)] = if Media::available() { &MORE } else { &MORE[1..] };
        menu(&more, more_items, ask);
    }

    /// A key that reads touches itself. With a mouse on a desktop it is an ordinary button.
    fn pad(&mut self, ui: &mut egui::Ui, label: &'static str, name: &str, pad: Pad, on: bool) {
        let response = button(ui, Face::Text(label), name, on || self.fingers.iter().any(|f| f.pad == pad), Sense::click());
        self.pads.push((response.rect, pad));
        if response.clicked() {
            self.tap(pad);
        }
    }
}

const HOLDS: [(&str, Hold, &str); 4] =
    [("Ctrl", Hold::Command, "Ctrl"), ("Alt", Hold::Alt, "Alt"), ("Shift", Hold::Shift, "Shift"), ("Space", Hold::Space, "Space")];

/// The row above the bar while the keyboard is up.
const TYPING: [(&str, Key, &str); 7] = [
    ("Esc", Key::Escape, "Escape"),
    ("Tab", Key::Tab, "Tab"),
    ("←", Key::ArrowLeft, "Left"),
    ("↑", Key::ArrowUp, "Up"),
    ("↓", Key::ArrowDown, "Down"),
    ("→", Key::ArrowRight, "Right"),
    ("Enter", Key::Enter, "Enter"),
];

/// The Add picture menu.
const PICTURES: [(&str, Ask); 3] =
    [("From Photos…", Ask::Picture(Source::Photos)), ("From Files…", Ask::Picture(Source::Files)), ("Paste", Ask::Picture(Source::Paste))];

const MORE: [(&str, Ask); 7] = [
    ("Copy to iCloud or USB…", Ask::Export),
    ("Undo", Ask::Command("edit.undo")),
    ("Redo", Ask::Command("edit.redo")),
    ("Copy", Ask::Command("edit.copy")),
    ("Paste", Ask::Paste),
    ("Select All", Ask::Command("select.all")),
    ("Help", Ask::Help),
];

#[derive(Clone, Copy)]
enum Face {
    Text(&'static str),
    Icon(&'static str),
}

fn button(ui: &mut egui::Ui, face: Face, name: &str, on: bool, sense: Sense) -> Response {
    let text = if let Face::Text(text) = face {
        // Signs are drawn larger than words, which are as small as the rest of the interface.
        let size = if text.chars().count() == 1 { 16.0 } else { 12.5 };
        Some(ui.painter().layout_no_wrap(i18n::t(text).to_owned(), egui::FontId::proportional(size), INK))
    } else {
        None
    };
    let width = text.as_ref().map_or(SIZE, |t| (t.size().x + 14.0).max(SIZE));
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, SIZE), sense);
    let fill = if on {
        ON
    } else if response.hovered() {
        HOVERED
    } else {
        BUTTON
    };
    ui.painter().rect_filled(rect, SIZE * 0.5, fill);
    match (face, text) {
        (Face::Icon(icon), _) => icons::paint(ui, rect, icon, 16.0, INK),
        (Face::Text(_), Some(text)) => {
            let at = rect.center() - text.size() * 0.5;
            ui.painter().galley(at, text, INK);
        }
        (Face::Text(_), None) => {}
    }
    let name = i18n::t(name);
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, name));
    response.on_hover_text(name)
}

fn menu(button: &Response, items: &[(&str, Ask)], ask: &mut Option<Ask>) {
    egui::Popup::menu(button).show(|ui| {
        for (label, what) in items {
            if ui.add(egui::Button::new(i18n::t(label).to_owned()).min_size(egui::vec2(190.0, 38.0))).clicked() {
                *ask = Some(*what);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use TouchPhase::{Cancel, End, Start};

    fn press_at(pressed: bool) -> Event {
        Event::PointerButton { pos: egui::pos2(1.0, 1.0), button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
    }

    fn touch(id: u64, phase: TouchPhase, x: f32) -> Event {
        Event::Touch { device_id: egui::TouchDeviceId(1), id: TouchId(id), phase, pos: egui::pos2(x, 10.0), force: None }
    }

    /// Ctrl at x 0–20, ← at 40–60 and the keyboard button at 80–100.
    fn keys() -> Keys {
        let at = |x: f32| Rect::from_min_size(egui::pos2(x, 0.0), Vec2::splat(20.0));
        Keys { pads: vec![(at(0.0), Pad::Hold(Hold::Command)), (at(40.0), Pad::Send(Key::ArrowLeft)), (at(80.0), Pad::Keyboard)], ..Default::default() }
    }

    fn send(keys: &mut Keys, now: f64, events: Vec<Event>) -> Vec<Event> {
        let mut events = events;
        keys.touches(&mut events, now, |_| true);
        events
    }

    #[test]
    fn a_tap_locks_a_key_and_a_second_lets_go() {
        let mut k = keys();
        assert!(send(&mut k, 0.0, vec![touch(1, Start, 5.0)]).is_empty(), "nothing else sees the finger");
        assert_eq!(k.modifiers(), COMMAND, "down at once");
        send(&mut k, 0.1, vec![touch(1, End, 5.0)]);
        assert_eq!(k.modifiers(), COMMAND, "and stays");
        send(&mut k, 1.0, vec![touch(1, Start, 5.0), touch(1, End, 5.0)]);
        assert!(k.modifiers().is_none());
    }

    #[test]
    fn a_key_held_while_the_pencil_draws_is_let_go_with_the_finger() {
        let mut k = keys();
        send(&mut k, 0.0, vec![touch(1, Start, 5.0)]);
        assert_eq!(send(&mut k, 0.1, vec![touch(2, Start, 300.0)]).len(), 1, "the Pencil goes on");
        send(&mut k, 0.2, vec![touch(1, End, 5.0)]);
        assert!(k.modifiers().is_none(), "even after a short hold");
        send(&mut k, 1.0, vec![touch(1, Start, 5.0)]);
        send(&mut k, 3.0, vec![touch(1, End, 5.0)]);
        assert!(k.modifiers().is_none(), "a long hold doesn't lock");
        send(&mut k, 4.0, vec![touch(1, Start, 5.0), touch(1, Cancel, 5.0)]);
        assert!(k.modifiers().is_none());
    }

    #[test]
    fn a_covered_key_is_left_alone() {
        let mut k = keys();
        let mut events = vec![touch(1, Start, 5.0)];
        k.touches(&mut events, 0.0, |_| false);
        assert!(events.len() == 1 && k.modifiers().is_none());
    }

    #[test]
    fn an_arrow_is_down_for_as_long_as_its_finger_and_carries_the_held_keys() {
        let mut k = keys();
        k.locked.push(Hold::Shift);
        send(&mut k, 0.0, vec![touch(1, Start, 45.0)]);
        let mut input = RawInput::default();
        k.apply(&mut input);
        assert!(input.events.iter().any(|e| matches!(e, Event::Key { key: Key::ArrowLeft, pressed: true, modifiers, .. } if modifiers.shift)));
        send(&mut k, 2.0, vec![touch(1, End, 45.0)]);
        let mut input = RawInput::default();
        k.apply(&mut input);
        assert!(input.events.iter().any(|e| matches!(e, Event::Key { key: Key::ArrowLeft, pressed: false, .. })));
    }

    #[test]
    fn the_keyboard_button_calls_the_keyboard_and_sends_it_away() {
        let mut k = keys();
        send(&mut k, 0.0, vec![touch(1, Start, 85.0), touch(1, End, 85.0)]);
        assert!(k.keyboard && k.take_again() && !k.take_again());
        send(&mut k, 1.0, vec![touch(1, Start, 85.0), touch(1, End, 85.0)]);
        assert!(!k.keyboard && !k.take_again());
    }

    #[test]
    fn held_keys_reach_the_frame_and_its_clicks() {
        let mut keys = Keys { locked: vec![Hold::Alt], ..Default::default() };
        let mut input = RawInput { events: vec![press_at(true)], ..Default::default() };
        assert!(keys.apply(&mut input).alt);
        assert!(input.events.iter().any(|e| matches!(e, Event::ModifiersChanged(m) if m.alt)), "egui hears Alt go down");
        assert!(input.events.iter().any(|e| matches!(e, Event::PointerButton { modifiers, .. } if modifiers.alt)), "an Alt-click, as from a keyboard");
        keys.locked.clear();
        let mut input = RawInput::default();
        keys.apply(&mut input);
        assert!(input.events.iter().any(|e| matches!(e, Event::ModifiersChanged(m) if !m.alt)), "and come back up");
    }

    #[test]
    fn the_right_click_key_turns_one_tap() {
        let secondary = |e: &Event| matches!(e, Event::PointerButton { button: egui::PointerButton::Secondary, .. });
        let tap = || vec![press_at(true), press_at(false)];
        let mut keys = Keys { right_click: true, ..Default::default() };
        let mut events = tap();
        keys.right_click(&mut events);
        assert!(events.iter().all(secondary), "press and release both right");
        assert!(!keys.right_click, "the key lets go after one tap");
        let mut events = tap();
        keys.right_click(&mut events);
        assert!(!events.iter().any(secondary), "the next tap is a normal click");
        let mut keys = Keys { right_click: true, bar: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(9.0))), ..Default::default() };
        let mut events = tap();
        keys.right_click(&mut events);
        assert!(!events.iter().any(secondary) && keys.right_click, "a tap on the bar is a click, and the key waits");
    }

    #[test]
    fn space_is_pressed_once_and_released_once() {
        let mut keys = Keys { locked: vec![Hold::Space], ..Default::default() };
        let count = |input: &RawInput, pressed: bool| {
            input.events.iter().filter(|e| matches!(e, Event::Key { key: Key::Space, pressed: p, .. } if *p == pressed)).count()
        };
        let mut input = RawInput::default();
        keys.apply(&mut input);
        assert_eq!(count(&input, true), 1);
        let mut input = RawInput::default();
        keys.apply(&mut input);
        assert_eq!(count(&input, true), 0, "held: no repeat presses");
        keys.locked.clear();
        let mut input = RawInput::default();
        keys.apply(&mut input);
        assert_eq!(count(&input, false), 1);
    }

    #[test]
    fn the_bar_stays_in_the_window_above_the_keyboard_and_folds() {
        let ctx = egui::Context::default();
        let window = Rect::from_min_size(Pos2::ZERO, egui::vec2(1180.0, 820.0));
        let mut keys = Keys::new([5000, 40], false);
        let show = |keys: &mut Keys, typing: bool, keyboard: Option<f32>| {
            for _ in 0..3 {
                let input = RawInput { screen_rect: Some(window), ..Default::default() };
                let mut output = ctx.run_ui(input, |ui| {
                    keys.show(ui.ctx(), typing, keyboard);
                });
                output.textures_delta.clear();
            }
            keys.bar.unwrap()
        };
        let bar = show(&mut keys, false, None);
        assert!(window.contains_rect(bar), "{bar:?}");
        assert!(bar.height() < 44.0 && bar.width() < 460.0, "small: {bar:?}");
        let typing = show(&mut keys, true, Some(420.0));
        assert!(typing.bottom() <= 420.0 && typing.height() > bar.height(), "above the keyboard, with Esc, Tab and arrows: {typing:?}");
        assert!(keys.pads.iter().any(|(_, pad)| *pad == Pad::Send(Key::Escape)));
        keys.folded = true;
        let folded = show(&mut keys, false, None);
        assert!(folded.width() < 60.0 && keys.pads.is_empty(), "{folded:?}");
    }
}
