//! The UIKit side: a drop interaction on winit's view, the Photos and Files pickers, files opened
//! from the Files app, and the pasteboard (`input` has the mouse, keyboard and Pencil). The only
//! module of the iPad shell that allows `unsafe`: declaring the Objective-C
//! delegate class, and the calls objc2 can't prove sound on its own (each has a `SAFETY:`
//! comment). What arrives is handed to the safe, tested [`Shared`] and [`Batch`].
//!
//! Everything here runs on the main thread, where winit runs its event loop, except the item
//! providers' completion blocks: those touch only the batch, which is `Send` and `Sync`.

#![allow(unsafe_code)]
// Objective-C selectors keep their names.
#![allow(non_snake_case)]

mod input;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::{Mutex, PoisonError};

use block2::RcBlock;
use objc2::rc::Allocated;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, extern_class, extern_methods, msg_send};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSItemProvider, NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_photos_ui::{PHPickerConfiguration, PHPickerConfigurationAssetRepresentationMode, PHPickerFilter, PHPickerResult, PHPickerViewControllerDelegate};
use objc2_ui_kit::{
    UIApplication, UIApplicationDelegate, UIApplicationDidFinishLaunchingNotification, UIDocumentPickerDelegate, UIDocumentPickerViewController,
    UIDragDropSession, UIDropInteraction, UIDropInteractionDelegate, UIDropOperation, UIDropProposal, UIDropSession, UIGestureRecognizer,
    UIGestureRecognizerDelegate, UIHoverGestureRecognizer, UIImpactFeedbackGenerator, UIImpactFeedbackStyle, UIPanGestureRecognizer, UIPasteboard,
    UIPencilInteraction, UIPencilInteractionDelegate, UIPinchGestureRecognizer, UIResponder, UIView, UIViewController,
};
use objc2_uniform_type_identifiers::UTType;

use crate::{Batch, Shared, Source, file_name, read};

/// Every image type, PSD and camera raw included.
const IMAGE: &str = "public.image";
/// Any file: the Files picker shows PhotoCraft's own formats too, which iPadOS has no type for.
const ANY: &str = "public.item";
/// The most photos picked at once: each is held in memory until it is placed.
const MOST: isize = 20;

extern_class!(
    /// The Photos picker. objc2-photos-ui declares it for macOS only.
    // SAFETY: PhotosUI declares it as a subclass of UIViewController, used on the main thread.
    #[unsafe(super(UIViewController, UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    struct PHPickerViewController;
);

impl PHPickerViewController {
    extern_methods!(
        // SAFETY: PhotosUI's designated initializer, with its declared argument.
        #[unsafe(method(initWithConfiguration:))]
        #[unsafe(method_family = init)]
        fn initWithConfiguration(this: Allocated<Self>, configuration: &PHPickerConfiguration) -> Retained<Self>;

        // SAFETY: a weak property of this type.
        #[unsafe(method(setDelegate:))]
        fn setDelegate(&self, delegate: Option<&ProtocolObject<dyn PHPickerViewControllerDelegate>>);
    );
}

struct Ivars {
    shared: Shared,
    view: Retained<UIView>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Delegate` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PhotoCraftMediaDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the methods have the signatures UIDropInteractionDelegate declares.
    unsafe impl UIDropInteractionDelegate for Delegate {
        #[unsafe(method(dropInteraction:canHandleSession:))]
        fn can_handle(&self, _interaction: &UIDropInteraction, session: &ProtocolObject<dyn UIDropSession>) -> bool {
            session.hasItemsConformingToTypeIdentifiers(&NSArray::from_retained_slice(&[NSString::from_str(IMAGE)]))
        }

        #[unsafe(method_id(dropInteraction:sessionDidUpdate:))]
        fn update(&self, _interaction: &UIDropInteraction, session: &ProtocolObject<dyn UIDropSession>) -> Retained<UIDropProposal> {
            self.ivars().shared.hover(Some(self.location(session)));
            UIDropProposal::initWithDropOperation(UIDropProposal::alloc(self.mtm()), UIDropOperation::Copy)
        }

        #[unsafe(method(dropInteraction:sessionDidExit:))]
        fn exit(&self, _interaction: &UIDropInteraction, _session: &ProtocolObject<dyn UIDropSession>) {
            self.ivars().shared.hover(None);
        }

        #[unsafe(method(dropInteraction:sessionDidEnd:))]
        fn end(&self, _interaction: &UIDropInteraction, _session: &ProtocolObject<dyn UIDropSession>) {
            self.ivars().shared.hover(None);
        }

        #[unsafe(method(dropInteraction:performDrop:))]
        fn perform(&self, _interaction: &UIDropInteraction, session: &ProtocolObject<dyn UIDropSession>) {
            let at = self.location(session);
            self.ivars().shared.hover(None);
            let providers: Vec<_> = session.items().iter().map(|item| item.itemProvider()).collect();
            load(&self.ivars().shared, Source::Drop, Some(at), &providers);
        }
    }

    // SAFETY: the method has the signature PHPickerViewControllerDelegate declares.
    unsafe impl PHPickerViewControllerDelegate for Delegate {
        #[unsafe(method(picker:didFinishPicking:))]
        fn picked_photos(&self, picker: &PHPickerViewController, results: &NSArray<PHPickerResult>) {
            // The picker leaves the screen to its delegate, on Cancel too (no results).
            picker.dismissViewControllerAnimated_completion(true, None);
            // SAFETY: PhotosUI calls its delegate on the main thread, where reading a result is allowed.
            let providers: Vec<_> = results.iter().map(|r| unsafe { r.itemProvider() }).collect();
            load(&self.ivars().shared, Source::Photos, None, &providers);
        }
    }

    // SAFETY: the method has the signature UIGestureRecognizerDelegate declares.
    unsafe impl UIGestureRecognizerDelegate for Delegate {
        #[unsafe(method(gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:))]
        fn together(&self, _gesture: &UIGestureRecognizer, _other: &UIGestureRecognizer) -> bool {
            true
        }
    }

    // SAFETY: the method has the signature UIPencilInteractionDelegate declares.
    unsafe impl UIPencilInteractionDelegate for Delegate {
        #[unsafe(method(pencilInteractionDidTap:))]
        fn pencil_tapped(&self, _interaction: &UIPencilInteraction) {
            input::pencil_tapped(&self.ivars().shared, self.mtm());
        }
    }

    // SAFETY: the method has the signature UIApplicationDelegate declares.
    unsafe impl UIApplicationDelegate for Delegate {
        #[unsafe(method(application:openURL:options:))]
        fn open_url(&self, _app: &UIApplication, url: &NSURL, _options: &NSDictionary<NSString, AnyObject>) -> bool {
            open(&self.ivars().shared, url)
        }
    }

    /// The gesture recognizers' actions (`input::listen`).
    impl Delegate {
        #[unsafe(method(photocraftHovered:))]
        fn hovered(&self, gesture: &UIHoverGestureRecognizer) {
            input::hovered(&self.ivars().shared, gesture, &self.ivars().view);
        }

        #[unsafe(method(photocraftScrolled:))]
        fn scrolled(&self, gesture: &UIPanGestureRecognizer) {
            input::scrolled(&self.ivars().shared, gesture, &self.ivars().view);
        }

        #[unsafe(method(photocraftPinched:))]
        fn pinched(&self, gesture: &UIPinchGestureRecognizer) {
            input::pinched(&self.ivars().shared, gesture, &self.ivars().view);
        }
    }

    // SAFETY: the method has the signature UIDocumentPickerDelegate declares.
    unsafe impl UIDocumentPickerDelegate for Delegate {
        #[unsafe(method(documentPicker:didPickDocumentsAtURLs:))]
        fn picked_files(&self, _picker: &UIDocumentPickerViewController, urls: &NSArray<NSURL>) {
            let paths: Vec<Option<PathBuf>> = urls.iter().map(|url| url.path().map(|p| PathBuf::from(p.to_string()))).collect();
            let batch = self.ivars().shared.batch(Source::Files, None, paths.len());
            // Off the main thread: the files can be large.
            std::thread::spawn(move || {
                for (i, path) in paths.into_iter().enumerate() {
                    let Some(path) = path else { continue };
                    batch.set(i, load_file(&path, None));
                    // `asCopy` made this copy for us, in the app's temporary folder.
                    if path.starts_with(std::env::temp_dir()) {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            });
        }
    }
);

impl Delegate {
    fn new(shared: Shared, view: Retained<UIView>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars { shared, view });
        // SAFETY: NSObject's designated initializer, on a freshly allocated instance whose
        // instance variables are set.
        unsafe { msg_send![super(this), init] }
    }

    fn location(&self, session: &ProtocolObject<dyn UIDropSession>) -> (f32, f32) {
        let p = session.locationInView(&self.ivars().view);
        (p.x as f32, p.y as f32)
    }
}

fn load_file(path: &Path, suggested: Option<&str>) -> Result<(String, Vec<u8>), String> {
    let written = path.file_name().and_then(|n| n.to_str()).unwrap_or("Picture");
    let name = file_name(suggested, written);
    read(path, &name).map(|bytes| (name, bytes))
}

/// The files PhotoCraft was started with, until its window is ready for them.
static LAUNCHED: Mutex<Vec<Retained<NSURL>>> = Mutex::new(Vec::new());

/// Before the event loop runs: note the file iPadOS starts the app with. The delegate, which
/// hears of later ones, is only there once the window is.
pub fn watch_launch() {
    let launched = RcBlock::new(|notification: NonNull<NSNotification>| {
        // SAFETY: the notification center passes a valid notification for the call's duration.
        let Some(info) = (unsafe { notification.as_ref() }).userInfo() else { return };
        // SAFETY: a constant string of UIKit's. Deprecated for scenes, which winit doesn't use.
        #[allow(deprecated)]
        let key = unsafe { objc2_ui_kit::UIApplicationLaunchOptionsURLKey };
        if let Some(url) = info.objectForKey(key).and_then(|url| url.downcast::<NSURL>().ok()) {
            LAUNCHED.lock().unwrap_or_else(PoisonError::into_inner).push(url);
        }
    });
    // SAFETY: the name is UIKit's own; without a queue the block runs where the notification is
    // posted, the main thread, and it captures nothing.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(UIApplicationDidFinishLaunchingNotification),
            None,
            None,
            &launched,
        );
    }
}

/// A file tapped in the Files app, or shared to PhotoCraft. One in PhotoCraft's own folder is
/// opened where it is, so Save writes it back; any other is read, on another thread as iCloud
/// may still have to fetch it.
fn open(shared: &Shared, url: &NSURL) -> bool {
    let Some(path) = url.path().map(|p| PathBuf::from(p.to_string())) else { return false };
    if !url.isFileURL() {
        return false;
    }
    if shared.opened(&path) {
        return true;
    }
    let batch = shared.batch(Source::Open, None, 1);
    let url = url.retain();
    std::thread::spawn(move || {
        // SAFETY: paired with the stop below, on the same URL; both may run on any thread.
        let scoped = unsafe { url.startAccessingSecurityScopedResource() };
        batch.set(0, load_file(&path, None));
        if scoped {
            // SAFETY: as above.
            unsafe { url.stopAccessingSecurityScopedResource() };
        }
    });
    true
}

/// Read what each provider offers as an image file, into one batch.
fn load(shared: &Shared, source: Source, at: Option<(f32, f32)>, providers: &[Retained<NSItemProvider>]) {
    // A picker closed with Cancel.
    if providers.is_empty() {
        return;
    }
    let image = NSString::from_str(IMAGE);
    let batch = shared.batch(source, at, providers.len());
    for (i, provider) in providers.iter().enumerate() {
        let suggested = provider.suggestedName().map(|n| n.to_string());
        if !provider.hasItemConformingToTypeIdentifier(&image) {
            batch.set(i, Err(format!("{} is not a picture", suggested.as_deref().unwrap_or("An item"))));
            continue;
        }
        let batch: Batch = batch.clone();
        let done = RcBlock::new(move |url: *mut NSURL, error: *mut NSError| {
            // SAFETY: the provider passes a valid URL or null, alive for the length of this call.
            let path = unsafe { url.as_ref() }.and_then(NSURL::path);
            // The file is deleted when this block returns, so it is read here.
            let file = match path {
                Some(path) => load_file(Path::new(&path.to_string()), suggested.as_deref()),
                None => {
                    // SAFETY: as above, a valid error or null.
                    let why = unsafe { error.as_ref() }.map_or_else(|| "it could not be read".into(), |e| e.localizedDescription().to_string());
                    Err(format!("{}: {why}", suggested.as_deref().unwrap_or("Picture")))
                }
            };
            batch.set(i, file);
        });
        // SAFETY: the block must be sendable, as it runs on another thread. It owns a `Batch`
        // (Send + Sync), an index and a String.
        let _progress = unsafe { provider.loadFileRepresentationForTypeIdentifier_completionHandler(&image, &done) };
    }
}

pub struct Native {
    delegate: Retained<Delegate>,
    root: Retained<UIViewController>,
    view: Retained<UIView>,
    keys: Retained<input::KeyView>,
    text: Retained<input::TextView>,
    /// Text was being edited when [`Self::keyboard`] was last called.
    typing: Cell<bool>,
    mtm: MainThreadMarker,
}

impl Native {
    /// `None` off the main thread or before winit has made its window.
    pub fn attach(shared: &Shared) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        // winit makes its one window without a scene, which only this list has.
        #[expect(deprecated)]
        let windows = UIApplication::sharedApplication(mtm).windows();
        let root = windows.iter().find_map(|w| w.rootViewController())?;
        let view = root.view()?;
        let delegate = Delegate::new(shared.clone(), view.clone(), mtm);
        let drops = UIDropInteraction::initWithDelegate(UIDropInteraction::alloc(mtm), ProtocolObject::from_ref(&*delegate));
        view.addInteraction(ProtocolObject::from_ref(&*drops));
        input::listen(shared, &view, &delegate, mtm);
        // SAFETY: the application keeps its delegate weakly; `Native` owns it for as long as the
        // app runs. winit sets none, so that an app can.
        unsafe { UIApplication::sharedApplication(mtm).setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        for url in std::mem::take(&mut *LAUNCHED.lock().unwrap_or_else(PoisonError::into_inner)) {
            open(shared, &url);
        }
        let keys = input::KeyView::new(shared, &view, mtm);
        let text = input::TextView::new(shared, &view, mtm);
        Some(Self { delegate, root, view, keys, text, typing: Cell::new(false), mtm })
    }

    /// Give the keyboard to the view that wants it: the on-screen one comes up for `typing`.
    /// `again`: bring it back should the user have put it away.
    /// Whether text is still being typed: the user can put the keyboard away.
    pub fn keyboard(&self, typing: bool, again: bool) -> bool {
        if self.root.presentedViewController().is_some() {
            return typing;
        }
        let was = self.typing.replace(typing);
        let began = typing && !was;
        if !typing {
            if !self.keys.isFirstResponder() {
                self.keys.becomeFirstResponder();
            }
        } else if !self.text.isFirstResponder() && (began || again || self.view.isFirstResponder()) {
            self.text.becomeFirstResponder();
        }
        typing && self.text.isFirstResponder()
    }

    /// The on-screen keyboard's top edge, or the bottom of the view when there is none.
    pub fn keyboard_top(&self) -> f32 {
        self.view.keyboardLayoutGuide().layoutFrame().origin.y as f32
    }

    pub fn tap(&self) {
        let generator = UIImpactFeedbackGenerator::alloc(self.mtm);
        // SAFETY: the initializer UIKit declares since iOS 10 (the one objc2 offers needs 17.5).
        let generator: Retained<UIImpactFeedbackGenerator> = unsafe { msg_send![generator, initWithStyle: UIImpactFeedbackStyle::Light] };
        generator.impactOccurred();
    }

    pub fn pasteboard_text(&self) -> Option<String> {
        // SAFETY: the pasteboard is used on the main thread only.
        unsafe { UIPasteboard::generalPasteboard().string() }.map(|s| s.to_string())
    }

    pub fn copy_text(&self, text: &str) {
        // SAFETY: as above.
        unsafe { UIPasteboard::generalPasteboard().setString(Some(&NSString::from_str(text))) };
    }

    /// Ask where to put a copy of `path`: iCloud Drive, a USB drive, another app's folder.
    pub fn export(&self, path: &str) -> Result<(), String> {
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        let urls = NSArray::from_retained_slice(&[url]);
        // No delegate: the answer to this picker is not a file to open.
        self.show(&UIDocumentPickerViewController::initForExportingURLs_asCopy(UIDocumentPickerViewController::alloc(self.mtm), &urls, true))
    }

    pub fn choose(&self, source: Source, multiple: bool) -> Result<(), String> {
        match source {
            Source::Photos => self.show(&self.photos(multiple)),
            Source::Files => self.show(&*self.files(multiple)?),
            Source::Paste => self.paste(),
            Source::Drop | Source::Open => Ok(()),
        }
    }

    fn show(&self, picker: &UIViewController) -> Result<(), String> {
        if self.root.presentedViewController().is_some() {
            return Err("Another picker is already open".into());
        }
        self.root.presentViewController_animated_completion(picker, true, None);
        Ok(())
    }

    fn photos(&self, multiple: bool) -> Retained<PHPickerViewController> {
        // SAFETY: plain setters on a configuration made here, on the main thread. The picker keeps
        // its delegate weakly; `self` owns it for as long as the app runs.
        unsafe {
            let config = PHPickerConfiguration::new();
            config.setFilter(Some(&PHPickerFilter::imagesFilter()));
            config.setSelectionLimit(if multiple { MOST } else { 1 });
            // HEIC photos arrive as JPEG, which decodes faster and everywhere.
            config.setPreferredAssetRepresentationMode(PHPickerConfigurationAssetRepresentationMode::Compatible);
            let picker = PHPickerViewController::initWithConfiguration(PHPickerViewController::alloc(self.mtm), &config);
            picker.setDelegate(Some(ProtocolObject::from_ref(&*self.delegate)));
            picker
        }
    }

    fn files(&self, multiple: bool) -> Result<Retained<UIDocumentPickerViewController>, String> {
        let any = UTType::typeWithIdentifier(&NSString::from_str(ANY)).ok_or("iPadOS offered no file types")?;
        let types = NSArray::from_retained_slice(&[any]);
        let picker = UIDocumentPickerViewController::initForOpeningContentTypes_asCopy(UIDocumentPickerViewController::alloc(self.mtm), &types, true);
        picker.setAllowsMultipleSelection(multiple);
        picker.setDelegate(Some(ProtocolObject::from_ref(&*self.delegate)));
        Ok(picker)
    }

    fn paste(&self) -> Result<(), String> {
        let board = UIPasteboard::generalPasteboard();
        // SAFETY: the pasteboard is read on the main thread only.
        let providers: Vec<_> = unsafe { board.itemProviders() }.iter().collect();
        let image = NSString::from_str(IMAGE);
        let pictures: Vec<_> = providers.into_iter().filter(|p| p.hasItemConformingToTypeIdentifier(&image)).collect();
        if pictures.is_empty() {
            return Err("There is no picture to paste. Copy one in another app first.".into());
        }
        load(&self.delegate.ivars().shared, Source::Paste, None, &pictures);
        Ok(())
    }
}
