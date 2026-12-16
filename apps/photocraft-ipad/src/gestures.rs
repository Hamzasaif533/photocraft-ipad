//! Finger gestures on the canvas, for when the Apple Pencil draws and fingers navigate
//! (palm rejection on, see `palm.rs`):
//!
//! - Two-finger tap: Undo. Three-finger tap: Redo.
//! - One finger dragged on the canvas pans the view, as holding Space and dragging does
//!   (the Hand tool's temporary switch), so it pans exactly as the desktop app does.
//! - One finger held still on the canvas right-clicks there (the canvas context menu). Off
//!   the canvas, egui's own press-and-hold already right-clicks.
//!
//! Two-finger pinch is left to egui and the canvas (`wheel_nav`), which read the touch events
//! this filter passes on unchanged.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, TouchId, TouchPhase};

/// A tap's fingers all lift within this many seconds of the first landing.
const TAP_TIME: f64 = 0.35;
/// A finger that moves further than this (points) is no tap; a single finger then pans.
const SLOP: f32 = 10.0;
/// A finger held still this long (seconds) right-clicks.
const HOLD: f64 = 0.5;
/// The most fingers a gesture follows.
const MAX_FINGERS: usize = 10;

/// What a finished gesture asks the app to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Undo,
    Redo,
}

#[derive(Clone, Copy, Debug)]
struct Contact {
    id: TouchId,
    start: Pos2,
    pos: Pos2,
}

#[derive(Debug, Default)]
pub struct Gestures {
    /// Fingers of the gesture in progress that are still down.
    down: Vec<Contact>,
    /// When the gesture's first finger landed (seconds, egui input time).
    started: f64,
    /// The most fingers down at once in this gesture.
    most: usize,
    /// A finger moved past the slop, or the gesture was cancelled: it is no tap.
    moved: bool,
    /// One-finger pan in progress.
    panning: Option<Pan>,
    /// This gesture's press-and-hold right-click has happened: the finger does nothing more.
    held: bool,
}

#[derive(Clone, Copy, Debug)]
struct Pan {
    id: TouchId,
    /// Where the finger is now: the button lets go there.
    pos: Pos2,
    /// This filter pressed Space for the pan (the on-screen key was not held).
    pressed_space: bool,
}

impl Gestures {
    /// Read one frame's events. `active`: fingers navigate rather than draw (palm rejection on).
    /// `on_canvas(pos)`: a finger landing there starts a canvas gesture. `space_down`: the
    /// on-screen Space key is already held, so a pan needs no Space press of its own.
    pub fn process(
        &mut self,
        events: Vec<Event>,
        now: f64,
        modifiers: Modifiers,
        active: bool,
        space_down: bool,
        on_canvas: impl Fn(Pos2) -> bool,
    ) -> (Vec<Event>, Option<Action>) {
        let mut out = Vec::with_capacity(events.len());
        let mut action = None;
        // A hold that ran out while no touch event came (the finger lay still).
        self.check_hold(&mut out, now, modifiers);
        for event in events {
            let Event::Touch { id, phase, pos, force, .. } = &event else {
                out.push(event);
                continue;
            };
            let (id, phase, pos, finger) = (*id, *phase, *pos, force.is_none());
            out.push(event);
            if !finger {
                // The Pencil landed: whatever the fingers were doing is over.
                if phase == TouchPhase::Start {
                    self.end_pan(&mut out, modifiers);
                    self.reset();
                }
                continue;
            }
            match phase {
                TouchPhase::Start => {
                    if !active || !on_canvas(pos) {
                        continue;
                    }
                    if self.down.is_empty() {
                        self.reset();
                        self.started = now;
                    }
                    if self.down.len() < MAX_FINGERS {
                        self.down.push(Contact { id, start: pos, pos });
                    }
                    self.most = self.most.max(self.down.len());
                    // A second finger turns a pan into a pinch.
                    if self.down.len() > 1 {
                        self.moved |= self.panning.is_some();
                        self.end_pan(&mut out, modifiers);
                    }
                }
                TouchPhase::Move => {
                    let Some(c) = self.down.iter_mut().find(|c| c.id == id) else { continue };
                    c.pos = pos;
                    let far = c.start.distance(pos) > SLOP;
                    let start = c.start;
                    self.moved |= far;
                    if let Some(pan) = self.panning.as_mut() {
                        if pan.id == id {
                            pan.pos = pos;
                            out.push(Event::PointerMoved(pos));
                        }
                    } else if far && !self.held && self.down.len() == 1 && self.most == 1 {
                        // Hold Space (unless the on-screen key already does) and drag: the Hand tool.
                        if !space_down {
                            out.push(space(true, modifiers));
                        }
                        out.push(Event::PointerMoved(start));
                        out.push(Event::PointerButton { pos: start, button: PointerButton::Primary, pressed: true, modifiers });
                        out.push(Event::PointerMoved(pos));
                        self.panning = Some(Pan { id, pos, pressed_space: !space_down });
                    }
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    let Some(i) = self.down.iter().position(|c| c.id == id) else { continue };
                    self.down.remove(i);
                    if phase == TouchPhase::Cancel {
                        self.moved = true;
                    }
                    if self.panning.is_some_and(|pan| pan.id == id) {
                        self.end_pan(&mut out, modifiers);
                    }
                    if self.down.is_empty() {
                        let quick = now - self.started <= TAP_TIME;
                        if quick && !self.moved {
                            action = match self.most {
                                2 => Some(Action::Undo),
                                3 => Some(Action::Redo),
                                _ => action,
                            };
                        }
                        self.reset();
                    }
                }
            }
        }
        self.check_hold(&mut out, now, modifiers);
        (out, action)
    }

    /// Seconds until a finger now lying still would right-click, so the app can wake for it
    /// (no input arrives while a finger doesn't move).
    pub fn wake_in(&self, now: f64) -> Option<f64> {
        self.hold_pending().then(|| (HOLD - (now - self.started)).max(0.0))
    }

    fn hold_pending(&self) -> bool {
        self.down.len() == 1 && self.most == 1 && !self.moved && !self.held && self.panning.is_none()
    }

    /// Right-click where a single finger has lain still for [`HOLD`].
    fn check_hold(&mut self, out: &mut Vec<Event>, now: f64, modifiers: Modifiers) {
        if !self.hold_pending() || now - self.started < HOLD {
            return;
        }
        let Some(pos) = self.down.first().map(|c| c.pos) else { return };
        self.held = true;
        out.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            out.push(Event::PointerButton { pos, button: PointerButton::Secondary, pressed, modifiers });
        }
        out.push(Event::PointerGone);
    }

    fn reset(&mut self) {
        self.down.clear();
        self.most = 0;
        self.moved = false;
        self.held = false;
    }

    /// Let go of the pan: the button, then Space if this filter pressed it.
    fn end_pan(&mut self, out: &mut Vec<Event>, modifiers: Modifiers) {
        let Some(pan) = self.panning.take() else { return };
        out.push(Event::PointerButton { pos: pan.pos, button: PointerButton::Primary, pressed: false, modifiers });
        out.push(Event::PointerGone);
        if pan.pressed_space {
            out.push(space(false, modifiers));
        }
    }
}

/// A Space key press or release.
pub fn space(pressed: bool, modifiers: Modifiers) -> Event {
    Event::Key { key: Key::Space, physical_key: Some(Key::Space), pressed, repeat: false, modifiers }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TouchPhase::{End, Move, Start};
    use egui::{TouchDeviceId, pos2};

    fn f(id: u64, phase: TouchPhase, x: f32) -> Event {
        Event::Touch { device_id: TouchDeviceId(1), id: TouchId(id), phase, pos: pos2(x, 300.0), force: None }
    }

    /// Everything is canvas; fingers navigate.
    fn run(g: &mut Gestures, now: f64, events: Vec<Event>) -> (Vec<Event>, Option<Action>) {
        g.process(events, now, Modifiers::NONE, true, false, |_| true)
    }

    fn has_space(events: &[Event], pressed: bool) -> bool {
        events.iter().any(|e| matches!(e, Event::Key { key: Key::Space, pressed: p, .. } if *p == pressed))
    }

    #[test]
    fn a_quick_two_finger_tap_undoes_and_three_redo() {
        let mut g = Gestures::default();
        assert_eq!(run(&mut g, 0.0, vec![f(1, Start, 200.0), f(2, Start, 260.0)]).1, None);
        assert_eq!(run(&mut g, 0.1, vec![f(1, End, 200.0), f(2, End, 260.0)]).1, Some(Action::Undo));
        run(&mut g, 1.0, vec![f(3, Start, 200.0), f(4, Start, 240.0), f(5, Start, 280.0)]);
        assert_eq!(run(&mut g, 1.2, vec![f(3, End, 200.0), f(4, End, 240.0), f(5, End, 280.0)]).1, Some(Action::Redo));
    }

    #[test]
    fn a_slow_or_moving_touch_is_no_tap() {
        let mut g = Gestures::default();
        run(&mut g, 0.0, vec![f(1, Start, 200.0), f(2, Start, 260.0)]);
        assert_eq!(run(&mut g, 1.0, vec![f(1, End, 200.0), f(2, End, 260.0)]).1, None, "a hold is no tap");
        run(&mut g, 2.0, vec![f(1, Start, 200.0), f(2, Start, 260.0), f(2, Move, 320.0)]);
        assert_eq!(run(&mut g, 2.1, vec![f(1, End, 200.0), f(2, End, 320.0)]).1, None, "a pinch is no tap");
    }

    #[test]
    fn one_finger_drag_pans_with_space_held() {
        let mut g = Gestures::default();
        let (out, _) = run(&mut g, 0.0, vec![f(1, Start, 200.0), f(1, Move, 203.0)]);
        assert!(!out.iter().any(|e| matches!(e, Event::PointerButton { .. })), "within the slop nothing pans yet");
        let (out, _) = run(&mut g, 0.1, vec![f(1, Move, 260.0)]);
        assert!(has_space(&out, true));
        assert!(out.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. })));
        let (out, action) = run(&mut g, 0.2, vec![f(1, End, 260.0)]);
        assert!(out.iter().any(|e| matches!(e, Event::PointerButton { pressed: false, .. })));
        assert!(has_space(&out, false), "Space is let go after the pan");
        assert_eq!(action, None);
    }

    #[test]
    fn a_second_finger_ends_the_pan() {
        let mut g = Gestures::default();
        run(&mut g, 0.0, vec![f(1, Start, 200.0), f(1, Move, 260.0)]);
        let (out, _) = run(&mut g, 0.1, vec![f(2, Start, 400.0)]);
        assert!(has_space(&out, false) && out.iter().any(|e| matches!(e, Event::PointerButton { pressed: false, .. })));
        let (_, action) = run(&mut g, 0.15, vec![f(1, End, 260.0), f(2, End, 400.0)]);
        assert_eq!(action, None, "a pan turned pinch is no tap");
    }

    fn right_clicks(events: &[Event]) -> usize {
        events.iter().filter(|e| matches!(e, Event::PointerButton { button: PointerButton::Secondary, pressed: true, .. })).count()
    }

    #[test]
    fn holding_one_finger_still_right_clicks_once() {
        let mut g = Gestures::default();
        let (out, _) = run(&mut g, 0.0, vec![f(1, Start, 200.0)]);
        assert_eq!(right_clicks(&out), 0);
        assert!(g.wake_in(0.1).is_some_and(|s| s > 0.0), "the app is woken for the hold");
        let (out, _) = run(&mut g, 0.6, vec![]);
        assert_eq!(right_clicks(&out), 1, "fires on a frame with no touch events");
        let (out, action) = run(&mut g, 0.8, vec![f(1, Move, 260.0), f(1, End, 260.0)]);
        assert_eq!(right_clicks(&out), 0, "once per hold");
        assert!(!out.iter().any(|e| matches!(e, Event::Key { .. })), "and the finger no longer pans");
        assert_eq!(action, None);
    }

    #[test]
    fn a_moving_or_second_finger_is_no_hold() {
        let mut g = Gestures::default();
        run(&mut g, 0.0, vec![f(1, Start, 200.0), f(1, Move, 260.0)]);
        assert_eq!(right_clicks(&run(&mut g, 1.0, vec![]).0), 0, "a pan");
        run(&mut g, 1.1, vec![f(1, End, 260.0)]);
        run(&mut g, 2.0, vec![f(2, Start, 200.0), f(3, Start, 300.0)]);
        assert_eq!(right_clicks(&run(&mut g, 3.0, vec![]).0), 0, "two fingers");
    }

    #[test]
    fn the_held_space_key_is_not_pressed_twice() {
        let mut g = Gestures::default();
        let (out, _) = g.process(vec![f(1, Start, 200.0), f(1, Move, 260.0), f(1, End, 260.0)], 0.0, Modifiers::NONE, true, true, |_| true);
        assert!(!out.iter().any(|e| matches!(e, Event::Key { .. })));
    }

    #[test]
    fn nothing_happens_while_fingers_draw_or_off_the_canvas() {
        let mut g = Gestures::default();
        let events = vec![f(1, Start, 200.0), f(2, Start, 260.0)];
        g.process(events.clone(), 0.0, Modifiers::NONE, false, false, |_| true);
        let (_, action) = g.process(vec![f(1, End, 200.0), f(2, End, 260.0)], 0.1, Modifiers::NONE, false, false, |_| true);
        assert_eq!(action, None, "inactive");
        g.process(events, 1.0, Modifiers::NONE, true, false, |_| false);
        let (_, action) = g.process(vec![f(1, End, 200.0), f(2, End, 260.0)], 1.1, Modifiers::NONE, true, false, |_| false);
        assert_eq!(action, None, "on the interface");
    }
}
