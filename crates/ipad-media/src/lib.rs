//! What the iPad shell needs from iPadOS beyond winit: pictures, files and input.
//!
//! winit has no drag and drop on iPadOS and no system file pickers, so this crate adds them:
//! pictures dragged in from Photos, Files or Safari, the Photos and Files pickers, and the
//! pasteboard. Each ends as a [`Delivery`]: the files' names and bytes, all read, waiting to be
//! collected with [`Media::take`] on the next frame.
//!
//! iPadOS hands over a picture some time after it was dropped or picked (it may come from
//! iCloud) and on another thread. The pictures of one drop or pick are gathered in a [`Batch`]
//! and delivered together, in their order.
//!
//! winit also leaves out much input on iPadOS. A mouse or trackpad looks like a finger, and
//! hovering, scrolling, hardware keyboards, the on-screen Return key and the Pencil's double tap
//! are missing. They are collected as [`Input`] for the shell to turn into egui's events.
//!
//! On other systems (a desktop development build of the shell) nothing is ever delivered.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg(target_os = "ios")]
mod ios;

/// The largest file read into memory, in bytes.
pub const MAX_BYTES: u64 = 1 << 30;

/// Where pictures come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Dragged onto the window.
    Drop,
    /// The Photos picker.
    Photos,
    /// The Files picker (iCloud Drive and other providers included).
    Files,
    /// The pasteboard.
    Paste,
    /// Opened with PhotoCraft from the Files app or another app.
    Open,
}

/// The modifier keys held on a hardware keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub command: bool,
}

/// What the Apple Pencil's double tap asks for (Settings › Apple Pencil).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PencilTap {
    /// Between the current tool and the eraser.
    Eraser,
    /// Between the current tool and the last one.
    Previous,
    /// Pick a colour.
    Color,
}

/// Input winit doesn't report. Positions and distances are in UIKit points.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// A mouse, trackpad or Pencil is over the window without touching it, or left it.
    Hover(Option<(f32, f32)>),
    /// A scroll wheel, or two fingers on the trackpad.
    Scroll {
        at: (f32, f32),
        by: (f32, f32),
    },
    /// Two fingers on the trackpad zoom by this factor.
    Pinch {
        at: (f32, f32),
        by: f32,
    },
    /// A hardware key, by its USB HID usage code (the key's place, whatever the layout) and the
    /// characters it types without modifiers.
    Key {
        code: u16,
        text: String,
        held: Held,
        pressed: bool,
    },
    /// The hardware keyboard's keys are no longer known to be down.
    KeysLost,
    /// Text typed on either keyboard. Return is a line feed.
    Text(String),
    /// The delete key of either keyboard, while text is edited.
    Backspace,
    Pencil(PencilTap),
}

/// The keys a text field gets as text from iPadOS (which also applies the layout, dead keys and
/// key repeat) rather than as key presses: letters, digits, punctuation, Space, Return, Delete
/// and the keypad.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
const fn is_text_key(code: u16) -> bool {
    matches!(code, 0x04..=0x28 | 0x2A | 0x2C..=0x38 | 0x54..=0x64 | 0x67)
}

/// The most touches whose kind is remembered.
const TOUCHES: usize = 32;

/// Pictures that arrived together.
#[derive(Clone, Debug, PartialEq)]
pub struct Delivery {
    pub source: Source,
    /// Where they were dropped, in UIKit points from the window's top left.
    pub at: Option<(f32, f32)>,
    /// (file name, contents)
    pub files: Vec<(String, Vec<u8>)>,
    /// Why some of them could not be read.
    pub errors: Vec<String>,
}

#[derive(Default)]
struct State {
    ready: Vec<Delivery>,
    /// Where pictures are being dragged over the window now.
    hover: Option<(f32, f32)>,
    /// Batches still being read.
    loading: usize,
    input: Vec<Input>,
    /// Touches made with a mouse or trackpad: winit's id, and whether with the secondary button.
    pointers: Vec<(u64, bool)>,
    /// Files opened from the app's own folder.
    opened: Vec<PathBuf>,
    /// The app's own folder.
    own: Option<PathBuf>,
}

type Wake = Box<dyn Fn() + Send + Sync>;

/// What the UIKit callbacks, on any thread, share with the shell.
#[derive(Clone)]
struct Shared {
    state: Arc<Mutex<State>>,
    wake: Arc<Wake>,
}

#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hover(&self, at: Option<(f32, f32)>) {
        self.lock().hover = at;
        (self.wake)();
    }

    fn input(&self, input: Input) {
        self.lock().input.push(input);
        (self.wake)();
    }

    /// A touch began. `pointer`: made with a mouse or trackpad, and whether with its secondary
    /// button. iPadOS reuses ids, so a finger's forgets what the id was before.
    fn touch(&self, id: u64, pointer: Option<bool>) {
        let mut state = self.lock();
        state.pointers.retain(|(known, _)| *known != id);
        if let Some(secondary) = pointer {
            if state.pointers.len() >= TOUCHES {
                state.pointers.remove(0);
            }
            state.pointers.push((id, secondary));
        }
    }

    /// Take a file that lies in the app's own folder, to be opened there.
    fn opened(&self, path: &Path) -> bool {
        let mut state = self.lock();
        let own = path.canonicalize().ok().filter(|p| state.own.as_ref().is_some_and(|own| p.starts_with(own)));
        let taken = own.is_some();
        state.opened.extend(own);
        drop(state);
        if taken {
            (self.wake)();
        }
        taken
    }

    /// Gather `count` files that arrive one by one, in any order and on any thread.
    fn batch(&self, source: Source, at: Option<(f32, f32)>, count: usize) -> Batch {
        self.lock().loading += 1;
        (self.wake)();
        Batch(Arc::new(BatchState { shared: self.clone(), source, at, slots: Mutex::new((0..count).map(|_| None).collect()) }))
    }
}

type Loaded = Result<(String, Vec<u8>), String>;

struct BatchState {
    shared: Shared,
    source: Source,
    at: Option<(f32, f32)>,
    slots: Mutex<Vec<Option<Loaded>>>,
}

/// The files of one drop or pick while they are read. It is delivered when its last clone goes,
/// so a file iPadOS never answers for (its callback dropped uncalled) can't hold back the rest.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
#[derive(Clone)]
struct Batch(Arc<BatchState>);

#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
impl Batch {
    fn set(&self, index: usize, file: Loaded) {
        let mut slots = self.0.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = slots.get_mut(index) {
            *slot = Some(file);
        }
    }
}

impl Drop for BatchState {
    fn drop(&mut self) {
        let slots = std::mem::take(self.slots.get_mut().unwrap_or_else(PoisonError::into_inner));
        let mut delivery = Delivery { source: self.source, at: self.at, files: Vec::new(), errors: Vec::new() };
        for slot in slots {
            match slot {
                Some(Ok(file)) => delivery.files.push(file),
                Some(Err(error)) => delivery.errors.push(error),
                None => delivery.errors.push("A picture did not arrive".into()),
            }
        }
        {
            let mut state = self.shared.lock();
            state.loading = state.loading.saturating_sub(1);
            if !delivery.files.is_empty() || !delivery.errors.is_empty() {
                state.ready.push(delivery);
            }
        }
        (self.shared.wake)();
    }
}

/// The name a picture gets: the one its app suggests ("IMG_0001"), with the extension of the
/// file iPadOS wrote, which says what the bytes are.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
fn file_name(suggested: Option<&str>, written: &str) -> String {
    let ext = std::path::Path::new(written).extension().and_then(|e| e.to_str());
    let clean: String = suggested.unwrap_or_default().chars().map(|c| if c.is_control() || "/\\:".contains(c) { '-' } else { c }).collect();
    let clean = clean.trim().trim_start_matches('.');
    match ext {
        _ if clean.is_empty() => written.to_owned(),
        Some(ext) if clean.to_lowercase().ends_with(&format!(".{}", ext.to_lowercase())) => clean.to_owned(),
        Some(ext) => format!("{clean}.{ext}"),
        None => clean.to_owned(),
    }
}

/// Read a whole file of at most [`MAX_BYTES`].
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
fn read(path: &std::path::Path, name: &str) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(path).map_err(|e| format!("{name}: {e}"))?.len();
    if len > MAX_BYTES {
        return Err(format!("{name} is too large to open on this iPad"));
    }
    std::fs::read(path).map_err(|e| format!("{name}: {e}"))
}

/// Drag and drop, the pickers and the pasteboard. Lives on the main thread.
pub struct Media {
    shared: Shared,
    #[cfg(target_os = "ios")]
    native: Option<ios::Native>,
}

/// Call first thing in `main`: notes the file the app is started with ("Open in PhotoCraft").
pub fn watch_launch() {
    #[cfg(target_os = "ios")]
    ios::watch_launch();
}

impl Media {
    /// `wake` asks for a frame when something arrived. It is called from any thread. `own` is the
    /// app's documents folder.
    pub fn new(own: Option<PathBuf>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let state = State { own, ..State::default() };
        Self {
            shared: Shared { state: Arc::new(Mutex::new(state)), wake: Arc::new(Box::new(wake)) },
            #[cfg(target_os = "ios")]
            native: None,
        }
    }

    /// Whether this system has the pickers and drag and drop.
    pub const fn available() -> bool {
        cfg!(target_os = "ios")
    }

    /// Start taking drops, once the window exists. Cheap to call every frame.
    pub fn attach(&mut self) {
        #[cfg(target_os = "ios")]
        if self.native.is_none() {
            self.native = ios::Native::attach(&self.shared);
        }
    }

    /// Show the picker for `source`, or read the pasteboard. The answer comes through
    /// [`Self::take`]; cancelling a picker delivers nothing.
    pub fn choose(&mut self, source: Source, multiple: bool) -> Result<(), String> {
        #[cfg(target_os = "ios")]
        {
            self.attach();
            self.native.as_ref().ok_or("PhotoCraft's window is not ready yet")?.choose(source, multiple)
        }
        #[cfg(not(target_os = "ios"))]
        {
            let _ = (source, multiple);
            Err("Photos and Files are available on iPad only".into())
        }
    }

    /// Everything that arrived since the last call.
    pub fn take(&self) -> Vec<Delivery> {
        std::mem::take(&mut self.shared.lock().ready)
    }

    /// The input that came since the last call, in order.
    pub fn take_input(&self) -> Vec<Input> {
        std::mem::take(&mut self.shared.lock().input)
    }

    /// Files of the app's own folder opened from the Files app since the last call.
    pub fn take_opened(&self) -> Vec<PathBuf> {
        std::mem::take(&mut self.shared.lock().opened)
    }

    /// Whether winit's touch `id` was made with a mouse or trackpad, and then whether with the
    /// secondary button.
    pub fn pointer(&self, id: u64) -> Option<bool> {
        self.shared.lock().pointers.iter().find(|(known, _)| *known == id).map(|(_, secondary)| *secondary)
    }

    /// Say each frame whether text is edited: the on-screen keyboard comes up for it, and a
    /// hardware keyboard's keys arrive as text. `again` brings back an on-screen keyboard that the
    /// user put away. False when text isn't taken, as after the user put it away.
    pub fn keyboard(&self, typing: bool, again: bool) -> bool {
        #[cfg(target_os = "ios")]
        if let Some(native) = &self.native {
            return native.keyboard(typing, again);
        }
        let _ = again;
        typing
    }

    /// The on-screen keyboard's top edge in UIKit points, or the bottom of the window.
    pub fn keyboard_top(&self) -> Option<f32> {
        #[cfg(target_os = "ios")]
        {
            self.native.as_ref().map(ios::Native::keyboard_top)
        }
        #[cfg(not(target_os = "ios"))]
        None
    }

    /// A light tap from the iPad, or from an Apple Pencil Pro.
    pub fn tap(&self) {
        #[cfg(target_os = "ios")]
        if let Some(native) = &self.native {
            native.tap();
        }
    }

    pub fn pasteboard_text(&self) -> Option<String> {
        #[cfg(target_os = "ios")]
        {
            self.native.as_ref()?.pasteboard_text()
        }
        #[cfg(not(target_os = "ios"))]
        None
    }

    pub fn copy_text(&self, text: &str) {
        #[cfg(target_os = "ios")]
        if let Some(native) = &self.native {
            native.copy_text(text);
        }
        #[cfg(not(target_os = "ios"))]
        let _ = text;
    }

    /// Ask the user where to put a copy of a saved file: iCloud Drive, a USB drive or another
    /// app's folder.
    pub fn export(&self, path: &Path) -> Result<(), String> {
        #[cfg(target_os = "ios")]
        {
            let path = path.to_str().ok_or("The file name is not valid Unicode")?;
            self.native.as_ref().ok_or("PhotoCraft's window is not ready yet")?.export(path)
        }
        #[cfg(not(target_os = "ios"))]
        {
            let _ = path;
            Err("iCloud and USB drives are available on iPad only".into())
        }
    }

    /// Where pictures are being dragged over the window now, in UIKit points.
    pub fn hovering(&self) -> Option<(f32, f32)> {
        self.shared.lock().hover
    }

    /// Pictures are on their way (large ones, or from iCloud).
    pub fn loading(&self) -> bool {
        self.shared.lock().loading > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn media() -> (Media, Arc<AtomicUsize>) {
        let woken = Arc::new(AtomicUsize::new(0));
        let count = woken.clone();
        (
            Media::new(None, move || {
                count.fetch_add(1, Ordering::SeqCst);
            }),
            woken,
        )
    }

    #[test]
    fn a_mouse_is_told_from_a_finger_even_when_its_id_is_reused() {
        let (media, _) = media();
        media.shared.touch(7, Some(true));
        media.shared.touch(8, Some(false));
        assert_eq!((media.pointer(7), media.pointer(8), media.pointer(9)), (Some(true), Some(false), None));
        media.shared.touch(7, None);
        assert_eq!(media.pointer(7), None, "now a finger");
        for id in 100..200 {
            media.shared.touch(id, Some(false));
        }
        assert!(media.shared.lock().pointers.len() <= TOUCHES);
    }

    #[test]
    fn only_a_file_of_the_apps_own_folder_is_opened_in_place() {
        let base = std::env::temp_dir().join(format!("photocraft-own-{}", std::process::id()));
        let own = base.join("Documents");
        std::fs::create_dir_all(&own).unwrap();
        for file in [own.join("a.psd"), base.join("b.psd")] {
            std::fs::write(file, b"x").unwrap();
        }
        let media = Media::new(own.canonicalize().ok(), || {});
        assert!(media.shared.opened(&own.join("a.psd")));
        assert!(!media.shared.opened(&base.join("b.psd")) && !media.shared.opened(&own.join("../b.psd")));
        assert_eq!(media.take_opened().len(), 1);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn typing_leaves_letters_and_return_to_ipados_but_not_arrows() {
        for (code, text) in [(0x04, true), (0x28, true), (0x2A, true), (0x2C, true), (0x29, false), (0x2B, false), (0x4F, false), (0xE3, false)] {
            assert_eq!(is_text_key(code), text, "{code:#x}");
        }
    }

    #[test]
    fn a_drop_is_delivered_whole_and_in_order() {
        let (media, woken) = media();
        let batch = media.shared.batch(Source::Drop, Some((3.0, 4.0)), 3);
        assert!(media.loading());
        // The callbacks answer out of order, on other threads.
        let threads: Vec<_> = [(2, "c"), (0, "a")]
            .into_iter()
            .map(|(i, name)| {
                let batch = batch.clone();
                std::thread::spawn(move || batch.set(i, Ok((format!("{name}.png"), vec![1]))))
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        batch.set(1, Err("b.png: broken".into()));
        assert!(media.take().is_empty(), "not before the last one is in");
        let before = woken.load(Ordering::SeqCst);
        drop(batch);
        let got = media.take();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].at, Some((3.0, 4.0)));
        assert_eq!(got[0].files.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["a.png", "c.png"]);
        assert_eq!(got[0].errors, ["b.png: broken"]);
        assert!(woken.load(Ordering::SeqCst) > before && !media.loading());
        assert!(media.take().is_empty(), "delivered once");
    }

    #[test]
    fn a_file_that_never_answers_does_not_hold_back_the_others() {
        let (media, _) = media();
        let batch = media.shared.batch(Source::Photos, None, 2);
        batch.set(0, Ok(("a.jpeg".into(), vec![])));
        drop(batch);
        let got = media.take();
        assert_eq!((got[0].files.len(), got[0].errors.len()), (1, 1));
    }

    #[test]
    fn cancelling_a_picker_delivers_nothing() {
        let (media, _) = media();
        drop(media.shared.batch(Source::Photos, None, 0));
        assert!(media.take().is_empty() && !media.loading());
    }

    #[test]
    fn names_keep_the_suggestion_and_the_real_extension() {
        assert_eq!(file_name(Some("IMG_0001"), "6F2A.jpeg"), "IMG_0001.jpeg");
        assert_eq!(file_name(Some("cat.PNG"), "cat.png"), "cat.PNG");
        assert_eq!(file_name(Some("v1.2"), "x.heic"), "v1.2.heic");
        assert_eq!(file_name(None, "photo.jpeg"), "photo.jpeg");
        assert_eq!(file_name(Some("a/b:c"), "x.png"), "a-b-c.png");
        assert_eq!(file_name(Some("  "), "x.png"), "x.png");
    }
}
