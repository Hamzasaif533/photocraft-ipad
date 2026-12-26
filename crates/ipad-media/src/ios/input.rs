//! Input winit 0.30 leaves out on iPadOS: which touches are a mouse or trackpad and with which
//! button, hovering, scrolling and trackpad pinches, a hardware keyboard, the on-screen
//! keyboard's Return key, and the Apple Pencil's double tap. All of it only reports to
//! [`Shared`]; winit's own touch handling is left as it is.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSNumber, NSObjectProtocol, NSSet, NSString};
use objc2_ui_kit::{
    UIEvent, UIEventButtonMask, UIGestureRecognizer, UIGestureRecognizerState, UIHoverGestureRecognizer, UIKeyInput, UIKeyModifierFlags,
    UIPanGestureRecognizer, UIPencilInteraction, UIPencilPreferredAction, UIPinchGestureRecognizer, UIPress, UIPressesEvent, UIScrollTypeMask,
    UITextAutocapitalizationType, UITextAutocorrectionType, UITextInputTraits, UITextSmartQuotesType, UITextSpellCheckingType, UITouch, UITouchPhase,
    UITouchType, UIView,
};

use super::Delegate;
use crate::{Held, Input, PencilTap, Shared, is_text_key};

define_class!(
    // SAFETY: a UIGestureRecognizer subclass may override `touchesBegan:withEvent:` as long as it
    // calls super. It never recognizes anything, and does not implement `Drop`.
    #[unsafe(super(UIGestureRecognizer))]
    #[thread_kind = MainThreadOnly]
    #[name = "PhotoCraftTouchObserver"]
    #[ivars = Shared]
    struct Observer;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Observer {}

    impl Observer {
        #[unsafe(method(touchesBegan:withEvent:))]
        fn began(&self, touches: &NSSet<UITouch>, event: &UIEvent) {
            for touch in touches {
                let pointer = touch.r#type() == UITouchType::IndirectPointer;
                let secondary = event.buttonMask().contains(UIEventButtonMask::Secondary);
                // winit names a touch by its address, too.
                let id = Retained::as_ptr(&touch) as u64;
                self.ivars().touch(id, pointer.then_some(secondary));
            }
            // SAFETY: the superclass's method, with the arguments this one was given.
            unsafe { msg_send![super(self), touchesBegan: touches, withEvent: event] }
        }

        #[unsafe(method(touchesEnded:withEvent:))]
        fn ended(&self, touches: &NSSet<UITouch>, event: &UIEvent) {
            // SAFETY: as above.
            unsafe { msg_send![super(self), touchesEnded: touches, withEvent: event] }
            self.rest(event);
        }

        #[unsafe(method(touchesCancelled:withEvent:))]
        fn cancelled(&self, touches: &NSSet<UITouch>, event: &UIEvent) {
            // SAFETY: as above.
            unsafe { msg_send![super(self), touchesCancelled: touches, withEvent: event] }
            self.rest(event);
        }
    }
);

impl Observer {
    /// Once every touch is over, fail, so that UIKit resets the recognizer for the next ones.
    fn rest(&self, event: &UIEvent) {
        let over = |touch: Retained<UITouch>| matches!(touch.phase(), UITouchPhase::Ended | UITouchPhase::Cancelled);
        if event.allTouches().is_none_or(|touches| touches.iter().all(over)) {
            self.setState(UIGestureRecognizerState::Failed);
        }
    }
}

/// What the keyboard keys of these presses say. `false` when some are left to iPadOS, which
/// turns them into text.
fn keys(shared: &Shared, presses: &NSSet<UIPress>, pressed: bool, typing: bool, mtm: MainThreadMarker) -> bool {
    let mut all = true;
    for press in presses {
        let Some(key) = press.key(mtm) else {
            all = false;
            continue;
        };
        let flags = key.modifierFlags();
        let held = Held {
            shift: flags.contains(UIKeyModifierFlags::Shift),
            control: flags.contains(UIKeyModifierFlags::Control),
            alt: flags.contains(UIKeyModifierFlags::Alternate),
            command: flags.contains(UIKeyModifierFlags::Command),
        };
        let code = u16::try_from(key.keyCode().0).unwrap_or_default();
        // A release is always reported: the press may have come before typing began.
        if typing && is_text_key(code) && !held.command && !held.control {
            all = false;
            if pressed {
                continue;
            }
        }
        shared.input(Input::Key { code, text: key.charactersIgnoringModifiers().to_string(), held, pressed });
    }
    all
}

macro_rules! key_view {
    ($(#[$doc:meta])* $name:ident, $objc:literal, $typing:literal, { $($more:tt)* }) => {
        define_class!(
            $(#[$doc])*
            // SAFETY: UIView has no subclassing requirements for these overrides, and the class
            // does not implement `Drop`.
            #[unsafe(super(UIView))]
            #[thread_kind = MainThreadOnly]
            #[name = $objc]
            #[ivars = Shared]
            pub(super) struct $name;

            // SAFETY: NSObjectProtocol has no safety requirements.
            unsafe impl NSObjectProtocol for $name {}

            impl $name {
                #[unsafe(method(canBecomeFirstResponder))]
                fn can_become_first_responder(&self) -> bool {
                    true
                }

                #[unsafe(method(pressesBegan:withEvent:))]
                fn began(&self, presses: &NSSet<UIPress>, event: Option<&UIPressesEvent>) {
                    if !keys(self.ivars(), presses, true, $typing, self.mtm()) {
                        // SAFETY: the superclass's method, with the arguments this one was given.
                        unsafe { msg_send![super(self), pressesBegan: presses, withEvent: event] }
                    }
                }

                #[unsafe(method(pressesEnded:withEvent:))]
                fn ended(&self, presses: &NSSet<UIPress>, event: Option<&UIPressesEvent>) {
                    if !keys(self.ivars(), presses, false, $typing, self.mtm()) {
                        // SAFETY: as above.
                        unsafe { msg_send![super(self), pressesEnded: presses, withEvent: event] }
                    }
                }

                #[unsafe(method(pressesCancelled:withEvent:))]
                fn cancelled(&self, presses: &NSSet<UIPress>, event: Option<&UIPressesEvent>) {
                    self.ivars().input(Input::KeysLost);
                    // SAFETY: as above.
                    unsafe { msg_send![super(self), pressesCancelled: presses, withEvent: event] }
                }
            }

            $($more)*
        );

        impl $name {
            pub fn new(shared: &Shared, parent: &UIView, mtm: MainThreadMarker) -> Retained<Self> {
                let this = Self::alloc(mtm).set_ivars(shared.clone());
                let nowhere = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 0.0));
                // SAFETY: UIView's designated initializer, on a freshly allocated instance whose
                // instance variables are set.
                let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: nowhere] };
                parent.addSubview(&this);
                this
            }
        }
    };
}

key_view!(
    /// Takes a hardware keyboard's keys while no text is edited. It asks for no text, so the
    /// on-screen keyboard stays away.
    KeyView,
    "PhotoCraftKeyView",
    false,
    {}
);

key_view!(
    /// Takes text, in place of winit's view: winit drops the Return key.
    TextView,
    "PhotoCraftTextView",
    true,
    {
        // SAFETY: the methods have the types UITextInputTraits declares for its properties.
        unsafe impl UITextInputTraits for TextView {
            #[unsafe(method(autocorrectionType))]
            fn autocorrection(&self) -> UITextAutocorrectionType {
                UITextAutocorrectionType::No
            }

            #[unsafe(method(autocapitalizationType))]
            fn autocapitalization(&self) -> UITextAutocapitalizationType {
                UITextAutocapitalizationType::None
            }

            #[unsafe(method(spellCheckingType))]
            fn spell_checking(&self) -> UITextSpellCheckingType {
                UITextSpellCheckingType::No
            }

            #[unsafe(method(smartQuotesType))]
            fn smart_quotes(&self) -> UITextSmartQuotesType {
                UITextSmartQuotesType::No
            }
        }

        // SAFETY: the methods have the signatures UIKeyInput declares.
        unsafe impl UIKeyInput for TextView {
            #[unsafe(method(hasText))]
            fn has_text(&self) -> bool {
                true
            }

            #[unsafe(method(insertText:))]
            fn insert_text(&self, text: &NSString) {
                self.ivars().input(Input::Text(text.to_string()));
            }

            #[unsafe(method(deleteBackward))]
            fn delete_backward(&self) {
                self.ivars().input(Input::Backspace);
            }
        }
    }
);

/// A mouse, trackpad or Pencil moved over the window without touching.
pub fn hovered(shared: &Shared, gesture: &UIHoverGestureRecognizer, view: &UIView) {
    let over = matches!(gesture.state(), UIGestureRecognizerState::Began | UIGestureRecognizerState::Changed);
    shared.input(Input::Hover(over.then(|| location(gesture, view))));
}

pub fn scrolled(shared: &Shared, gesture: &UIPanGestureRecognizer, view: &UIView) {
    let by = gesture.translationInView(Some(view));
    // The next call then reports only what is new.
    gesture.setTranslation_inView(CGPoint::new(0.0, 0.0), Some(view));
    if by.x != 0.0 || by.y != 0.0 {
        shared.input(Input::Scroll { at: location(gesture, view), by: (by.x as f32, by.y as f32) });
    }
}

pub fn pinched(shared: &Shared, gesture: &UIPinchGestureRecognizer, view: &UIView) {
    let by = gesture.scale() as f32;
    gesture.setScale(1.0);
    if by.is_finite() && by > 0.0 && by != 1.0 {
        shared.input(Input::Pinch { at: location(gesture, view), by });
    }
}

pub fn pencil_tapped(shared: &Shared, mtm: MainThreadMarker) {
    // What the double tap does is chosen in Settings › Apple Pencil.
    let tap = match UIPencilInteraction::preferredTapAction(mtm) {
        UIPencilPreferredAction::SwitchEraser => PencilTap::Eraser,
        UIPencilPreferredAction::SwitchPrevious => PencilTap::Previous,
        UIPencilPreferredAction::ShowColorPalette | UIPencilPreferredAction::ShowInkAttributes => PencilTap::Color,
        _ => return,
    };
    shared.input(Input::Pencil(tap));
}

fn location(gesture: &UIGestureRecognizer, view: &UIView) -> (f32, f32) {
    let p = gesture.locationInView(Some(view));
    (p.x as f32, p.y as f32)
}

/// Add the recognizers and the Pencil interaction to winit's view.
pub fn listen(shared: &Shared, view: &UIView, delegate: &Delegate, mtm: MainThreadMarker) {
    let add = |gesture: &UIGestureRecognizer| {
        // winit goes on getting every touch, at once.
        gesture.setCancelsTouchesInView(false);
        gesture.setDelaysTouchesBegan(false);
        gesture.setDelaysTouchesEnded(false);
        gesture.setDelegate(Some(ProtocolObject::from_ref(delegate)));
        view.addGestureRecognizer(gesture);
    };
    let observer = Observer::alloc(mtm).set_ivars(shared.clone());
    // SAFETY: UIGestureRecognizer's initializer; no target means no action either.
    let observer: Retained<Observer> = unsafe { msg_send![super(observer), init] };
    add(&observer);
    // SAFETY: the delegate implements each action below with its recognizer as the argument, and
    // `Native` owns it for as long as the app runs.
    let (hover, scroll, pinch) = unsafe {
        (
            UIHoverGestureRecognizer::initWithTarget_action(UIHoverGestureRecognizer::alloc(mtm), Some(delegate), Some(sel!(photocraftHovered:))),
            UIPanGestureRecognizer::initWithTarget_action(UIPanGestureRecognizer::alloc(mtm), Some(delegate), Some(sel!(photocraftScrolled:))),
            UIPinchGestureRecognizer::initWithTarget_action(UIPinchGestureRecognizer::alloc(mtm), Some(delegate), Some(sel!(photocraftPinched:))),
        )
    };
    // No touches at all: only scroll wheels and the trackpad, not fingers on the glass.
    let none = NSArray::<NSNumber>::new();
    scroll.setAllowedTouchTypes(&none);
    scroll.setAllowedScrollTypesMask(UIScrollTypeMask::All);
    pinch.setAllowedTouchTypes(&none);
    add(&hover);
    add(&scroll);
    add(&pinch);
    let pencil = UIPencilInteraction::new(mtm);
    pencil.setDelegate(Some(ProtocolObject::from_ref(delegate)));
    view.addInteraction(ProtocolObject::from_ref(&*pencil));
}
