//! Palm rejection for Apple Pencil.
//!
//! winit 0.30 reports every UITouch as `WindowEvent::Touch`, and egui-winit turns the *first*
//! touch that lands into the mouse pointer. With a hand resting on the glass that is the palm:
//! the palm paints and the Pencil that lands after it is ignored.
//!
//! On an iPad (no 3D Touch) winit gives a force only for `UITouchType::Pencil`, so an
//! `egui::Event::Touch` with `force: Some(_)` is the Pencil and one without is a finger or palm.
//! This filter drops egui-winit's emulated pointer events and makes its own:
//!
//! - Until a Pencil has been seen, any first touch drives the pointer, as before (finger painting
//!   still works for people without a Pencil).
//! - Once a Pencil has been seen, only the Pencil drives the pointer on the canvas. Fingers drive
//!   it only outside the canvas or over a window, menu or popup, so buttons, panels and dialogs
//!   keep working by touch. Finger touches still reach egui as touches, so two-finger pinch and
//!   pan keep working.
//! - While the Pencil is down, finger touches are cancelled and ignored, so a palm that lands
//!   during a stroke neither paints nor disturbs the stroke's pressure or the pinch state.
//! - A mouse or trackpad, which winit reports as a touch without force, is told apart by the
//!   caller and always draws, with the button it was pressed with. Its touches are kept from
//!   egui, so they are never half of a pinch.
//! - A touch iPadOS cancels (a system gesture took it over) lets the button go. egui-winit only
//!   reports the pointer gone, after which egui believes the button is still down and the next
//!   touch continues the old stroke from where it stopped.

use egui::{Event, Modifiers, PointerButton, Pos2, TouchDeviceId, TouchId, TouchPhase};

/// Who is driving egui's pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Driver {
    id: TouchId,
    pencil: bool,
    button: PointerButton,
    start: Pos2,
    pos: Pos2,
}

/// A finger touch forwarded to egui (Start sent, End not yet).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Finger {
    device_id: TouchDeviceId,
    id: TouchId,
    pos: Pos2,
}

/// The most finger touches remembered at once (the oldest is dropped first).
const FINGERS: usize = 16;
/// A press that moved less than this (points) is still a click to egui.
const CLICK: f32 = 8.0;
/// No widget is here.
const OUTSIDE: Pos2 = Pos2::new(-10_000.0, -10_000.0);

#[derive(Debug)]
pub struct PalmFilter {
    /// Settings: when off, fingers paint like the Pencil once more.
    pub enabled: bool,
    /// A Pencil has touched, now or in an earlier session (settings.rs).
    pub pencil_seen: bool,
    /// The Pencil contact currently down.
    pencil: Option<TouchId>,
    /// The touch whose events become pointer events.
    driver: Option<Driver>,
    /// Finger touches egui currently knows about (for pinch and pan).
    fingers: Vec<Finger>,
}

impl Default for PalmFilter {
    fn default() -> Self {
        Self { enabled: true, pencil_seen: false, pencil: None, driver: None, fingers: Vec::new() }
    }
}

impl PalmFilter {
    /// The filter as an earlier session left it.
    pub fn new(enabled: bool, pencil_seen: bool) -> Self {
        Self { enabled, pencil_seen, ..Self::default() }
    }

    /// Rewrite one frame's input events. `on_ui(pos)` is true where a finger may press: outside
    /// the canvas, or over a window, menu or popup. `mouse(id)` is the button of a touch made with
    /// a mouse or trackpad.
    pub fn process(
        &mut self,
        events: Vec<Event>,
        modifiers: Modifiers,
        on_ui: impl Fn(Pos2) -> bool,
        mouse: impl Fn(TouchId) -> Option<PointerButton>,
    ) -> Vec<Event> {
        let mut out = Vec::with_capacity(events.len());
        for event in events {
            match event {
                // egui-winit's pointer emulation of the first touch: replaced by ours.
                Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone => {}
                Event::Touch { device_id, id, phase, pos, force } => {
                    let pencil = force.is_some() || self.pencil == Some(id);
                    if let Some(button) = mouse(id).filter(|_| !pencil) {
                        self.mouse_touch(&mut out, id, phase, pos, button, modifiers, &on_ui);
                    } else if pencil {
                        self.pencil_touch(&mut out, Event::Touch { device_id, id, phase, pos, force }, modifiers, &on_ui);
                    } else {
                        self.finger_touch(&mut out, Finger { device_id, id, pos }, phase, force, modifiers, &on_ui);
                    }
                }
                other => out.push(other),
            }
        }
        out
    }

    /// Fingers are kept off the canvas: a Pencil was used and palm rejection is on.
    pub fn rejecting(&self) -> bool {
        self.enabled && self.pencil_seen
    }

    /// Something is pressing: the pointer is where it says, not where a mouse hovers.
    pub fn pressing(&self) -> bool {
        self.driver.is_some()
    }

    #[expect(clippy::too_many_arguments)]
    fn mouse_touch(
        &mut self,
        out: &mut Vec<Event>,
        id: TouchId,
        phase: TouchPhase,
        pos: Pos2,
        button: PointerButton,
        modifiers: Modifiers,
        on_ui: &dyn Fn(Pos2) -> bool,
    ) {
        match phase {
            TouchPhase::Start if self.driver.is_none() => {
                out.push(Event::PointerMoved(pos));
                out.push(Event::PointerButton { pos, button, pressed: true, modifiers });
                self.driver = Some(Driver { id, pencil: false, button, start: pos, pos });
            }
            TouchPhase::Start => {}
            TouchPhase::Move => {
                if let Some(d) = self.driver.as_mut().filter(|d| d.id == id) {
                    d.pos = pos;
                    out.push(Event::PointerMoved(pos));
                }
            }
            TouchPhase::End | TouchPhase::Cancel => {
                let Some(d) = self.driver.take_if(|d| d.id == id) else { return };
                if phase == TouchPhase::End {
                    // The mouse is still there, hovering.
                    out.push(Event::PointerButton { pos, button: d.button, pressed: false, modifiers });
                } else {
                    cancel(out, d, modifiers, on_ui);
                }
            }
        }
    }

    fn pencil_touch(&mut self, out: &mut Vec<Event>, touch: Event, modifiers: Modifiers, on_ui: &dyn Fn(Pos2) -> bool) {
        let Event::Touch { id, phase, pos, .. } = touch else { return };
        match phase {
            TouchPhase::Start => {
                self.pencil_seen = true;
                self.pencil = Some(id);
                // Any finger egui knows about is cancelled first: a resting palm must not become
                // half of a pinch, and its lift must not end the Pencil's stroke pressure.
                if self.enabled {
                    for f in std::mem::take(&mut self.fingers) {
                        out.push(Event::Touch { device_id: f.device_id, id: f.id, phase: TouchPhase::Cancel, pos: f.pos, force: None });
                    }
                }
                // A finger driving the pointer lets go before the Pencil presses.
                if let Some(d) = self.driver.take() {
                    release(out, d.pos, d.button, modifiers);
                }
                out.push(touch);
                out.push(Event::PointerMoved(pos));
                out.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers });
                self.driver = Some(Driver { id, pencil: true, button: PointerButton::Primary, start: pos, pos });
            }
            TouchPhase::Move => {
                out.push(touch);
                if let Some(d) = self.driver.as_mut().filter(|d| d.id == id) {
                    d.pos = pos;
                    out.push(Event::PointerMoved(pos));
                }
            }
            TouchPhase::End | TouchPhase::Cancel => {
                if self.pencil == Some(id) {
                    self.pencil = None;
                }
                out.push(touch);
                if let Some(d) = self.driver.take_if(|d| d.id == id) {
                    if phase == TouchPhase::End {
                        release(out, pos, d.button, modifiers);
                    } else {
                        cancel(out, d, modifiers, on_ui);
                    }
                }
            }
        }
    }

    fn finger_touch(&mut self, out: &mut Vec<Event>, f: Finger, phase: TouchPhase, force: Option<f32>, modifiers: Modifiers, on_ui: &dyn Fn(Pos2) -> bool) {
        let touch = |phase| Event::Touch { device_id: f.device_id, id: f.id, phase, pos: f.pos, force };
        let known = self.fingers.iter().position(|k| k.id == f.id);
        match phase {
            TouchPhase::Start => {
                // While the Pencil is down every new contact is a palm or a stray finger.
                if self.rejecting() && self.pencil.is_some() {
                    return;
                }
                if let Some(i) = known {
                    self.fingers.remove(i);
                }
                if self.fingers.len() >= FINGERS {
                    self.fingers.remove(0);
                }
                self.fingers.push(f);
                out.push(touch(TouchPhase::Start));
                let may_drive = !self.rejecting() || on_ui(f.pos);
                if self.driver.is_none() && may_drive {
                    out.push(Event::PointerMoved(f.pos));
                    out.push(Event::PointerButton { pos: f.pos, button: PointerButton::Primary, pressed: true, modifiers });
                    self.driver = Some(Driver { id: f.id, pencil: false, button: PointerButton::Primary, start: f.pos, pos: f.pos });
                }
            }
            TouchPhase::Move => {
                let Some(k) = known.and_then(|i| self.fingers.get_mut(i)) else { return };
                k.pos = f.pos;
                out.push(touch(TouchPhase::Move));
                if let Some(d) = self.driver.as_mut().filter(|d| d.id == f.id && !d.pencil) {
                    d.pos = f.pos;
                    out.push(Event::PointerMoved(f.pos));
                }
            }
            TouchPhase::End | TouchPhase::Cancel => {
                let Some(i) = known else { return };
                self.fingers.remove(i);
                out.push(touch(phase));
                if let Some(d) = self.driver.take_if(|d| d.id == f.id && !d.pencil) {
                    if phase == TouchPhase::End {
                        release(out, f.pos, d.button, modifiers);
                    } else {
                        cancel(out, d, modifiers, on_ui);
                    }
                }
            }
        }
    }
}

/// As egui-winit ends a touch: the button lets go and the pointer vanishes (no hover effects).
fn release(out: &mut Vec<Event>, pos: Pos2, button: PointerButton, modifiers: Modifiers) {
    out.push(Event::PointerButton { pos, button, pressed: false, modifiers });
    out.push(Event::PointerGone);
}

/// A cancelled touch lets go where it last was. On the interface, one that hasn't moved would
/// be a click there, so it is dragged off first, as a finger sliding off a button is.
fn cancel(out: &mut Vec<Event>, d: Driver, modifiers: Modifiers, on_ui: &dyn Fn(Pos2) -> bool) {
    if on_ui(d.pos) && d.start.distance(d.pos) < CLICK {
        out.push(Event::PointerMoved(OUTSIDE));
        release(out, OUTSIDE, d.button, modifiers);
    } else {
        release(out, d.pos, d.button, modifiers);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TouchPhase::{Cancel, End, Move, Start};
    use egui::pos2;

    const PENCIL: u64 = 1;
    const PALM: u64 = 2;
    const MOUSE: u64 = 70;
    const MOUSE_RIGHT: u64 = 71;

    fn t(id: u64, phase: TouchPhase, x: f32, force: Option<f32>) -> Event {
        Event::Touch { device_id: TouchDeviceId(7), id: TouchId(id), phase, pos: pos2(x, 100.0), force }
    }

    fn pen(phase: TouchPhase, x: f32) -> Event {
        t(PENCIL, phase, x, Some(0.5))
    }

    fn finger(id: u64, phase: TouchPhase, x: f32) -> Event {
        t(id, phase, x, None)
    }

    /// The canvas is x >= 100; left of it is the tool bar.
    fn run(f: &mut PalmFilter, events: Vec<Event>) -> Vec<Event> {
        f.process(
            events,
            Modifiers::NONE,
            |p| p.x < 100.0,
            |id| match id.0 {
                MOUSE => Some(PointerButton::Primary),
                MOUSE_RIGHT => Some(PointerButton::Secondary),
                _ => None,
            },
        )
    }

    #[test]
    fn a_mouse_draws_after_the_pencil_was_used_and_keeps_its_button() {
        let mut f = PalmFilter::new(true, true);
        let out = run(&mut f, vec![finger(MOUSE, Start, 200.0), finger(MOUSE, Move, 240.0), finger(MOUSE, End, 250.0)]);
        assert_eq!(presses(&out), vec![(200.0, true), (250.0, false)]);
        assert!(!out.iter().any(|e| matches!(e, Event::Touch { .. } | Event::PointerGone)), "no finger to egui, and it goes on hovering");
        assert!(presses(&run(&mut f, vec![finger(5, Start, 200.0), finger(5, End, 200.0)])).is_empty(), "fingers are still kept off");
        let out = run(&mut f, vec![finger(MOUSE_RIGHT, Start, 200.0), finger(MOUSE_RIGHT, End, 200.0)]);
        assert_eq!(out.iter().filter(|e| matches!(e, Event::PointerButton { button: PointerButton::Secondary, .. })).count(), 2);
    }

    fn presses(events: &[Event]) -> Vec<(f32, bool)> {
        let press = |e: &Event| if let Event::PointerButton { pos, pressed, .. } = e { Some((pos.x, *pressed)) } else { None };
        events.iter().filter_map(press).collect()
    }

    fn moves(events: &[Event]) -> Vec<f32> {
        events.iter().filter_map(|e| if let Event::PointerMoved(p) = e { Some(p.x) } else { None }).collect()
    }

    #[test]
    fn before_any_pencil_a_finger_paints_as_before() {
        let mut f = PalmFilter::default();
        let out = run(&mut f, vec![finger(5, Start, 300.0), Event::PointerMoved(pos2(300.0, 100.0)), finger(5, Move, 310.0), finger(5, End, 310.0)]);
        assert_eq!(presses(&out), vec![(300.0, true), (310.0, false)]);
        assert_eq!(moves(&out), vec![300.0, 310.0], "egui-winit's own pointer move is replaced, not doubled");
    }

    #[test]
    fn a_palm_landing_before_the_pencil_does_not_paint_once_a_pencil_was_seen() {
        let mut f = PalmFilter::default();
        run(&mut f, vec![pen(Start, 200.0), pen(End, 200.0)]);
        let out = run(&mut f, vec![finger(PALM, Start, 400.0), finger(PALM, Move, 405.0)]);
        assert!(presses(&out).is_empty(), "the palm on the canvas presses nothing");
        assert!(out.iter().any(|e| matches!(e, Event::Touch { id: TouchId(PALM), phase: Start, .. })), "it still reaches egui for pinch");
        let out = run(&mut f, vec![pen(Start, 250.0), pen(Move, 260.0), pen(End, 260.0)]);
        assert_eq!(presses(&out), vec![(250.0, true), (260.0, false)], "the pencil draws");
        assert!(out.iter().any(|e| matches!(e, Event::Touch { id: TouchId(PALM), phase: Cancel, .. })), "the resting palm is cancelled");
        let out = run(&mut f, vec![finger(PALM, Move, 410.0), finger(PALM, End, 410.0)]);
        assert!(out.is_empty(), "the cancelled palm's later events are dropped");
    }

    #[test]
    fn a_palm_landing_during_a_stroke_is_ignored() {
        let mut f = PalmFilter::default();
        let out = run(
            &mut f,
            vec![pen(Start, 200.0), finger(PALM, Start, 500.0), pen(Move, 210.0), finger(PALM, Move, 505.0), pen(End, 220.0), finger(PALM, End, 505.0)],
        );
        assert_eq!(presses(&out), vec![(200.0, true), (220.0, false)]);
        assert_eq!(moves(&out), vec![200.0, 210.0]);
        assert!(!out.iter().any(|e| matches!(e, Event::Touch { id: TouchId(PALM), .. })), "no palm touch reaches egui");
    }

    #[test]
    fn the_first_pencil_touch_takes_over_from_a_finger() {
        let mut f = PalmFilter::default();
        let out = run(&mut f, vec![finger(PALM, Start, 400.0)]);
        assert_eq!(presses(&out), vec![(400.0, true)], "no Pencil yet: the finger drives");
        let out = run(&mut f, vec![pen(Start, 200.0)]);
        assert_eq!(presses(&out), vec![(400.0, false), (200.0, true)], "the finger lets go, then the Pencil presses");
    }

    #[test]
    fn fingers_still_work_on_the_interface() {
        let mut f = PalmFilter::default();
        run(&mut f, vec![pen(Start, 200.0), pen(End, 200.0)]);
        let out = run(&mut f, vec![finger(9, Start, 50.0), finger(9, End, 50.0)]);
        assert_eq!(presses(&out), vec![(50.0, true), (50.0, false)], "a tap on the tool bar is a click");
    }

    #[test]
    fn turning_it_off_lets_fingers_paint_again() {
        let mut f = PalmFilter::default();
        run(&mut f, vec![pen(Start, 200.0), pen(End, 200.0)]);
        f.enabled = false;
        let out = run(&mut f, vec![finger(9, Start, 300.0), finger(9, End, 300.0)]);
        assert_eq!(presses(&out), vec![(300.0, true), (300.0, false)]);
    }

    #[test]
    fn a_cancelled_stroke_lets_the_button_go_where_it_was() {
        let mut f = PalmFilter::default();
        let out = run(&mut f, vec![pen(Start, 200.0), pen(Move, 230.0), pen(Cancel, 0.0)]);
        assert_eq!(presses(&out), vec![(200.0, true), (230.0, false)], "the next stroke starts afresh");
        assert!(matches!(out.last(), Some(Event::PointerGone)));
    }

    #[test]
    fn a_cancelled_tap_on_a_button_is_no_click() {
        let mut f = PalmFilter::default();
        for start in [pen(Start, 50.0), finger(9, Start, 50.0)] {
            let Event::Touch { id, force, .. } = start else { continue };
            let out = run(&mut f, vec![start, t(id.0, Cancel, 50.0, force)]);
            let up = presses(&out);
            assert_eq!(up.len(), 2, "pressed and let go");
            assert!(up[1].0 < 0.0, "but not over the button");
        }
    }

    #[test]
    fn other_events_pass_through_in_order() {
        let mut f = PalmFilter::default();
        let key = Event::Text("a".into());
        let out = run(&mut f, vec![key.clone(), Event::PointerGone]);
        assert_eq!(out, vec![key]);
    }
}
