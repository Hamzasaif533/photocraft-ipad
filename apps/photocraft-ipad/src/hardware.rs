//! Turns the input winit leaves out on iPadOS (`photocraft_ipad_media::Input`) into egui's:
//! hardware keys and shortcuts, typed text with Return, and the mouse or trackpad's hover, scroll
//! and pinch. ⌘ and Control both count as the editor's Ctrl, as on a desktop that has no ⌘.

use egui::{Event, Key, Modifiers, MouseWheelUnit, Pos2, TouchPhase, Vec2};
use photocraft_ipad_media::{Held, Input, PencilTap};

/// A held key repeats after this long (seconds), then this often.
const REPEAT_AFTER: f64 = 0.45;
const REPEAT_EVERY: f64 = 0.06;

/// ⌘ or Control, as the editor's shortcuts expect it.
pub const COMMAND: Modifiers = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };

/// One frame's input, translated.
#[derive(Debug, Default)]
pub struct Translated {
    /// Keys and text.
    pub keys: Vec<Event>,
    /// The mouse or trackpad without a button. Added after palm rejection, which drops pointer
    /// events egui-winit makes up.
    pub pointer: Vec<Event>,
    pub taps: Vec<PencilTap>,
}

#[derive(Debug, Default)]
pub struct Hardware {
    /// Keys down: the HID usage code and the egui key its press was sent as.
    down: Vec<(u16, Key)>,
    held: Modifiers,
    /// Keys that repeat while held, and when each next does.
    repeating: Vec<(Key, f64)>,
}

impl Hardware {
    /// `typing`: text is edited. `latched`: the modifiers held on screen, which turn a typed letter
    /// into a shortcut. `points` maps UIKit's points to egui's. `pasted` reads the pasteboard.
    pub fn translate(
        &mut self,
        inputs: Vec<Input>,
        typing: bool,
        latched: Modifiers,
        points: impl Fn((f32, f32)) -> Pos2,
        pasted: impl Fn() -> Option<String>,
    ) -> Translated {
        let mut out = Translated::default();
        for input in inputs {
            match input {
                Input::Hover(Some(at)) => out.pointer.push(Event::PointerMoved(points(at))),
                Input::Hover(None) => out.pointer.push(Event::PointerGone),
                Input::Scroll { at, by } => {
                    let delta: Vec2 = points(by).to_vec2();
                    out.pointer.push(Event::PointerMoved(points(at)));
                    out.pointer.push(Event::MouseWheel { unit: MouseWheelUnit::Point, delta, phase: TouchPhase::Move, modifiers: self.held | latched });
                }
                Input::Pinch { at, by } => {
                    out.pointer.push(Event::PointerMoved(points(at)));
                    out.pointer.push(Event::Zoom(by));
                }
                Input::Key { code, text, held, pressed } => self.key(&mut out.keys, code, &text, held, pressed, typing, &pasted),
                Input::KeysLost => {
                    for (_, key) in std::mem::take(&mut self.down) {
                        out.keys.push(press(key, false, self.held));
                    }
                    self.hold(&mut out.keys, Modifiers::NONE);
                }
                Input::Text(text) => self.text(&mut out.keys, text, latched, typing, &pasted),
                Input::Backspace => tap(&mut out.keys, Key::Backspace, self.held),
                Input::Pencil(tap) => out.taps.push(tap),
            }
        }
        out
    }

    #[expect(clippy::too_many_arguments)]
    fn key(&mut self, out: &mut Vec<Event>, code: u16, text: &str, held: Held, pressed: bool, typing: bool, pasted: &impl Fn() -> Option<String>) {
        let mut now = Modifiers { alt: held.alt, shift: held.shift, ..Modifiers::NONE };
        if held.command || held.control {
            now |= COMMAND;
        }
        // A modifier key itself: its own press or release decides, whatever the flags still say.
        if let Some(own) = modifier(code) {
            now = if pressed { now | own } else { without(now, own) };
            self.hold(out, now);
            return;
        }
        if !pressed {
            // Only what was pressed as a key is released, and as the same key: the layout or
            // Shift may have changed in between.
            if let Some(i) = self.down.iter().position(|(c, _)| *c == code) {
                let (_, key) = self.down.remove(i);
                out.push(press(key, false, now));
            }
            self.hold(out, now);
            return;
        }
        self.hold(out, now);
        let physical = physical(code);
        let Some(key) = logical(text).or(physical) else { return };
        if typing && key == Key::V && now == COMMAND {
            return paste(out, pasted);
        }
        self.down.retain(|(c, _)| *c != code);
        self.down.push((code, key));
        out.push(Event::Key { key, physical_key: physical, pressed: true, repeat: false, modifiers: now });
    }

    fn hold(&mut self, out: &mut Vec<Event>, now: Modifiers) {
        if now != self.held {
            self.held = now;
            out.push(Event::ModifiersChanged(now));
        }
    }

    fn text(&self, out: &mut Vec<Event>, text: String, latched: Modifiers, typing: bool, pasted: &impl Fn() -> Option<String>) {
        let held = self.held | latched;
        match text.as_str() {
            "\n" | "\r" | "\r\n" => return tap(out, Key::Enter, held),
            "\t" => return tap(out, Key::Tab, held),
            _ => {}
        }
        let key = logical(&text);
        if held.command || held.alt {
            if typing && key == Some(Key::V) && held == COMMAND {
                return paste(out, pasted);
            }
            // ⌘ held on screen and Z typed is ⌘Z.
            if let Some(key) = key {
                return tap(out, key, held);
            }
        }
        if let Some(key) = key {
            out.push(press(key, true, held));
        }
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if !text.is_empty() {
            out.push(Event::Text(text));
        }
        if let Some(key) = key {
            out.push(press(key, false, held));
        }
    }

    /// Repeat arrows, deletes and brackets while they are held: iPadOS repeats text only. Returns
    /// when the next repeat is due, in seconds.
    pub fn repeat(&mut self, events: &mut Vec<Event>, now: f64, modifiers: Modifiers) -> Option<f64> {
        for event in events.iter() {
            let Event::Key { key, pressed, .. } = event else { continue };
            self.repeating.retain(|(k, _)| k != key);
            if *pressed && repeats(*key) {
                self.repeating.push((*key, now + REPEAT_AFTER));
            }
        }
        for (key, due) in &mut self.repeating {
            if now >= *due {
                events.push(Event::Key { key: *key, physical_key: Some(*key), pressed: true, repeat: true, modifiers });
                *due = now + REPEAT_EVERY;
            }
        }
        self.repeating.iter().map(|(_, due)| (due - now).max(0.0)).min_by(f64::total_cmp)
    }
}

pub fn press(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
    Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }
}

/// Paste the text other apps copied.
fn paste(out: &mut Vec<Event>, pasted: &impl Fn() -> Option<String>) {
    if let Some(text) = pasted().filter(|t| !t.is_empty()) {
        out.push(Event::Paste(text.replace("\r\n", "\n")));
    }
}

fn tap(out: &mut Vec<Event>, key: Key, modifiers: Modifiers) {
    out.extend([press(key, true, modifiers), press(key, false, modifiers)]);
}

const fn repeats(key: Key) -> bool {
    matches!(
        key,
        Key::ArrowLeft
            | Key::ArrowRight
            | Key::ArrowUp
            | Key::ArrowDown
            | Key::Backspace
            | Key::Delete
            | Key::OpenBracket
            | Key::CloseBracket
            | Key::PageUp
            | Key::PageDown
    )
}

fn without(held: Modifiers, own: Modifiers) -> Modifiers {
    Modifiers {
        alt: held.alt && !own.alt,
        shift: held.shift && !own.shift,
        ctrl: held.ctrl && !own.ctrl,
        command: held.command && !own.command,
        mac_cmd: false,
    }
}

fn modifier(code: u16) -> Option<Modifiers> {
    Some(match code {
        // Control and ⌘, left and right.
        0xE0 | 0xE3 | 0xE4 | 0xE7 => COMMAND,
        0xE1 | 0xE5 => Modifiers::SHIFT,
        0xE2 | 0xE6 => Modifiers::ALT,
        _ => return None,
    })
}

/// The key that types `text`, on the user's own layout.
fn logical(text: &str) -> Option<Key> {
    let mut chars = text.chars();
    let (c, None) = (chars.next()?, chars.next()) else { return None };
    Key::from_name(&c.to_uppercase().to_string())
}

/// The key at a place on a US keyboard, by its USB HID usage code (page 7): what a layout without
/// Latin letters falls back to.
fn physical(code: u16) -> Option<Key> {
    let named = |first: u16, names: &str| names.get(usize::from(code - first)..).and_then(|n| n.get(..1)).and_then(Key::from_name);
    Some(match code {
        0x04..=0x1D => return named(0x04, "ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
        0x1E..=0x27 => return named(0x1E, "1234567890"),
        0x59..=0x62 => return named(0x59, "1234567890"),
        0x28 | 0x58 => Key::Enter,
        0x29 => Key::Escape,
        0x2A => Key::Backspace,
        0x2B => Key::Tab,
        0x2C => Key::Space,
        0x2D | 0x56 => Key::Minus,
        0x2E | 0x67 => Key::Equals,
        0x2F => Key::OpenBracket,
        0x30 => Key::CloseBracket,
        0x31 | 0x32 => Key::Backslash,
        0x33 => Key::Semicolon,
        0x34 => Key::Quote,
        0x35 => Key::Backtick,
        0x36 => Key::Comma,
        0x37 | 0x63 => Key::Period,
        0x38 | 0x54 => Key::Slash,
        0x3A..=0x45 => return Key::from_name(&format!("F{}", code - 0x39)),
        0x49 => Key::Insert,
        0x4A => Key::Home,
        0x4B => Key::PageUp,
        0x4C => Key::Delete,
        0x4D => Key::End,
        0x4E => Key::PageDown,
        0x4F => Key::ArrowRight,
        0x50 => Key::ArrowLeft,
        0x51 => Key::ArrowDown,
        0x52 => Key::ArrowUp,
        0x57 => Key::Plus,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CMD: Held = Held { command: true, shift: false, control: false, alt: false };
    const NONE: Held = Held { command: false, shift: false, control: false, alt: false };

    fn key(code: u16, text: &str, held: Held, pressed: bool) -> Input {
        Input::Key { code, text: text.into(), held, pressed }
    }

    fn run(h: &mut Hardware, inputs: Vec<Input>, typing: bool, latched: Modifiers) -> Vec<Event> {
        h.translate(inputs, typing, latched, |(x, y)| egui::pos2(x, y), || Some("one\r\ntwo".into())).keys
    }

    fn pressed(events: &[Event]) -> Vec<(Key, Modifiers)> {
        events.iter().filter_map(|e| if let Event::Key { key, pressed: true, modifiers, .. } = e { Some((*key, *modifiers)) } else { None }).collect()
    }

    fn texts(events: &[Event]) -> Vec<&str> {
        events.iter().filter_map(|e| if let Event::Text(t) = e { Some(t.as_str()) } else { None }).collect()
    }

    #[test]
    fn command_z_is_the_editors_undo_shortcut() {
        let mut h = Hardware::default();
        let events = run(&mut h, vec![key(0xE3, "", CMD, true), key(0x1D, "z", CMD, true)], false, Modifiers::NONE);
        assert_eq!(pressed(&events), vec![(Key::Z, COMMAND)]);
        assert!(events.iter().any(|e| matches!(e, Event::ModifiersChanged(m) if m.command)));
        let Some((_, held)) = pressed(&events).first().copied() else { panic!("pressed") };
        assert!(held.matches_logically(Modifiers::COMMAND));
        // ⌘ let go first: Z is still released once, and ⌘ no longer held.
        let events = run(&mut h, vec![key(0xE3, "", CMD, false), key(0x1D, "z", NONE, false)], false, Modifiers::NONE);
        assert_eq!(events.iter().filter(|e| matches!(e, Event::Key { key: Key::Z, pressed: false, .. })).count(), 1);
        assert!(h.down.is_empty() && h.held.is_none());
    }

    #[test]
    fn keys_follow_the_layout_and_fall_back_to_their_place() {
        let mut h = Hardware::default();
        // French: the key in Q's place types A. Arabic: no Latin letter, so its place counts.
        assert_eq!(pressed(&run(&mut h, vec![key(0x14, "a", NONE, true)], false, Modifiers::NONE)), vec![(Key::A, Modifiers::NONE)]);
        assert_eq!(pressed(&run(&mut h, vec![key(0x1D, "ئ", NONE, true)], false, Modifiers::NONE)), vec![(Key::Z, Modifiers::NONE)]);
        for (code, want) in [(0x04, Key::A), (0x1D, Key::Z), (0x1E, Key::Num1), (0x27, Key::Num0), (0x3A, Key::F1), (0x45, Key::F12), (0x52, Key::ArrowUp)] {
            assert_eq!(physical(code), Some(want), "{code:#x}");
        }
        assert_eq!(physical(0xFFFF), None);
    }

    #[test]
    fn return_reaches_the_editor_and_letters_type() {
        let mut h = Hardware::default();
        let events = run(&mut h, vec![Input::Text("a".into()), Input::Text("\n".into()), Input::Text("سلام".into()), Input::Backspace], true, Modifiers::NONE);
        assert_eq!(texts(&events), ["a", "سلام"]);
        assert_eq!(pressed(&events).iter().map(|k| k.0).collect::<Vec<_>>(), [Key::A, Key::Enter, Key::Backspace]);
    }

    #[test]
    fn a_letter_typed_with_command_held_on_screen_is_a_shortcut() {
        let events = run(&mut Hardware::default(), vec![Input::Text("s".into())], true, COMMAND);
        assert_eq!(pressed(&events), vec![(Key::S, COMMAND)]);
        assert!(texts(&events).is_empty(), "and types nothing");
    }

    #[test]
    fn command_v_pastes_text_only_while_typing() {
        let v = || vec![key(0x19, "v", CMD, true)];
        let events = run(&mut Hardware::default(), v(), true, Modifiers::NONE);
        assert!(events.iter().any(|e| matches!(e, Event::Paste(t) if t == "one\ntwo")) && pressed(&events).is_empty());
        assert_eq!(pressed(&run(&mut Hardware::default(), v(), false, Modifiers::NONE)), vec![(Key::V, COMMAND)]);
        let events = run(&mut Hardware::default(), vec![Input::Text("v".into())], true, COMMAND);
        assert!(events.iter().any(|e| matches!(e, Event::Paste(_))), "with ⌘ held on screen, too");
    }

    #[test]
    fn a_held_arrow_repeats_until_let_go() {
        let mut h = Hardware::default();
        let mut events = vec![press(Key::ArrowLeft, true, Modifiers::NONE), press(Key::B, true, Modifiers::NONE)];
        assert!(h.repeat(&mut events, 0.0, Modifiers::NONE).is_some_and(|wait| (wait - REPEAT_AFTER).abs() < 1e-9));
        let mut events = Vec::new();
        h.repeat(&mut events, REPEAT_AFTER + 0.01, Modifiers::NONE);
        assert_eq!(pressed(&events), vec![(Key::ArrowLeft, Modifiers::NONE)], "letters don't repeat: a tool key held is one press");
        let mut events = vec![press(Key::ArrowLeft, false, Modifiers::NONE)];
        assert_eq!(h.repeat(&mut events, 9.0, Modifiers::NONE), None);
        assert!(pressed(&events).is_empty());
    }

    #[test]
    fn losing_the_keyboard_lets_every_key_go() {
        let mut h = Hardware::default();
        run(&mut h, vec![key(0xE1, "", Held { shift: true, ..NONE }, true), key(0x4F, "", NONE, true)], false, Modifiers::NONE);
        let events = run(&mut h, vec![Input::KeysLost], false, Modifiers::NONE);
        assert!(events.iter().any(|e| matches!(e, Event::Key { key: Key::ArrowRight, pressed: false, .. })));
        assert!(h.held.is_none() && h.down.is_empty());
    }
}
