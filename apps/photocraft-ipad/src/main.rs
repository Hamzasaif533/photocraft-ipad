//! A native iPadOS executable: the existing Rust editor, egui and wgpu/Metal.
//! Files are exchanged through the app's Documents directory, exposed in Files.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod files;
mod gestures;
mod hardware;
mod keys;
mod lifecycle;
mod palm;
mod services;
mod settings;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use photocraft_engine::Session;
use photocraft_ipad_media::{Media, PencilTap, Source};
use photocraft_ui_egui::{PhotocraftApp, canvas::ViewXform, state::Tool, theme::ThemeKind};

fn documents() -> Result<PathBuf, String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--documents" {
            return args.next().map(PathBuf::from).ok_or_else(|| "--documents needs a folder".into());
        }
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).ok_or("The application has no home directory")?;
    Ok(PathBuf::from(home).join("Documents"))
}

fn main() -> eframe::Result {
    photocraft_ipad_media::watch_launch();
    let root = documents().and_then(files::Documents::new).map_err(|error| eframe::Error::AppCreation(error.into()))?;
    // eframe's state file: `App::save` runs when iPadOS sends the app to the background (lifecycle.rs).
    let state_file = root.path().join(".photocraft-ipad").join("app-state.ron");
    let picker = Rc::new(RefCell::new(files::Picker::new(root.clone())));
    let ui_picker = picker.clone();
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("PhotoCraft · iPad development build").with_inner_size([1180.0, 820.0]),
        renderer: eframe::Renderer::Wgpu,
        run_and_return: false,
        persist_window: false,
        persistence_path: Some(state_file),
        ..Default::default()
    };
    photocraft_ui_egui::gpu_canvas::use_adapter_limits(&mut options.wgpu_options.wgpu_setup);
    #[cfg(target_os = "ios")]
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::METAL;
    }
    eframe::run_native(
        "PhotoCraft iPad",
        options,
        Box::new(move |cc| {
            PhotocraftApp::setup_context(&cc.egui_ctx, ThemeKind::Pro);
            let mut inner = PhotocraftApp::new(Session::new(), services::make(root.clone(), picker));
            inner.custom_titlebar = false;
            if let Some(state) = cc.wgpu_render_state.clone() {
                inner.set_wgpu(state);
            }
            Ok(Box::new(IpadApp::new(inner, root, ui_picker, &cc.egui_ctx)))
        }),
    )
}

struct IpadApp {
    inner: PhotocraftApp,
    picker: Rc<RefCell<files::Picker>>,
    show_help: bool,
    /// Apple Pencil palm rejection (palm.rs).
    palm: palm::PalmFilter,
    /// Finger taps for Undo and Redo, one-finger pan (gestures.rs).
    gestures: gestures::Gestures,
    /// The key bar: Ctrl, Alt, Shift, Space and more (keys.rs).
    keys: keys::Keys,
    /// A connected keyboard, mouse or trackpad (hardware.rs).
    hardware: hardware::Hardware,
    /// Text is being edited, as of the last frame.
    editing: bool,
    /// ⌘V was taken here: the editor doesn't see its release either.
    swallow_v: bool,
    /// The tool in use, and the one before it, for the Pencil's double tap.
    tools: (Tool, Tool),
    /// PhotoCraft's own folder.
    documents: files::Documents,
    /// Recovery snapshots written when the app went to the background (lifecycle.rs).
    snapshots: lifecycle::Snapshots,
    /// Commands, by id, run at the start of the next frame.
    pending: Vec<&'static str>,
    /// Drag and drop, Photos, Files and the pasteboard.
    media: Media,
    /// Where pictures are dragged or dropped, for the editor's drop targets.
    drop_at: Rc<Cell<Option<egui::Pos2>>>,
    /// What this shell remembers between launches (settings.rs).
    settings: settings::Store,
}

/// Shown while pictures are on their way.
const LOADING: &str = "Loading pictures…";

impl IpadApp {
    fn new(mut inner: PhotocraftApp, documents: files::Documents, picker: Rc<RefCell<files::Picker>>, ctx: &egui::Context) -> Self {
        let drop_at: Rc<Cell<Option<egui::Pos2>>> = Rc::default();
        let at = drop_at.clone();
        inner.services.cursor_pos = Some(Box::new(move |_| at.get()));
        let (settings, saved) = settings::Store::open(documents.path());
        let tool = inner.ui.tool;
        let ctx = ctx.clone();
        Self {
            media: Media::new(Some(documents.path().to_path_buf()), move || ctx.request_repaint()),
            drop_at,
            settings,
            inner,
            picker,
            show_help: !saved.welcomed,
            palm: palm::PalmFilter::new(saved.palm_rejection, saved.pencil_seen),
            gestures: gestures::Gestures::default(),
            keys: keys::Keys::new(saved.bar, saved.folded),
            hardware: hardware::Hardware::default(),
            editing: false,
            swallow_v: false,
            tools: (tool, if tool == Tool::Brush { Tool::Eraser } else { Tool::Brush }),
            documents,
            snapshots: lifecycle::Snapshots::default(),
            pending: Vec::new(),
        }
    }

    fn report(&mut self, error: String) {
        self.inner.ui.status = error;
        self.inner.ui.status_error = true;
    }

    /// Show a system picker, or paste. What it brings arrives in [`Self::receive`].
    fn choose(&mut self, source: Source, multiple: bool) {
        if let Err(error) = self.media.choose(source, multiple)
            && !self.picker.try_borrow_mut().is_ok_and(|mut p| p.fail(&error))
        {
            self.report(error);
        }
    }

    /// Hand the pictures that arrived to whoever waits for them: the open file chooser, or the
    /// editor, which adds them to the document as layers or opens them.
    fn receive(&mut self, ctx: &egui::Context) {
        self.media.attach();
        let opened: Vec<String> = self.media.take_opened().iter().filter_map(|p| p.to_str().map(str::to_owned)).collect();
        if !opened.is_empty() {
            self.inner.open_paths(&opened);
        }
        for delivery in self.media.take() {
            let mut files = delivery.files;
            // Opened from the Files app: a document of its own, whatever is going on here.
            if delivery.source == Source::Open
                && let Some(inbox) = &self.inner.services.inbox
            {
                inbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner).append(&mut files);
            }
            // A chooser that is open asked for what the pickers bring. A drop goes where it falls.
            if delivery.source != Source::Drop
                && !files.is_empty()
                && let Ok(mut picker) = self.picker.try_borrow_mut()
            {
                files = picker.answer(files).unwrap_or_default();
            }
            if !files.is_empty() {
                self.add(ctx, files, delivery.at);
            }
            if let Some(error) = delivery.errors.first()
                && !self.picker.try_borrow_mut().is_ok_and(|mut p| p.fail(error))
            {
                self.report(error.clone());
            }
        }
        if self.media.loading() {
            if !self.inner.ui.status_error {
                self.inner.ui.status = photocraft_ui_egui::i18n::t(LOADING).to_owned();
            }
        } else if self.inner.ui.status == photocraft_ui_egui::i18n::t(LOADING) {
            self.inner.ui.status.clear();
        }
    }

    /// Dropped on the canvas, or brought in while a document is open: new layers, each in Free
    /// Transform. Dropped elsewhere, or with no document open: new documents.
    fn add(&mut self, ctx: &egui::Context, files: Vec<(String, Vec<u8>)>, at: Option<(f32, f32)>) {
        let dropped = at.map(|p| points(ctx, p));
        self.drop_at.set(dropped.or_else(|| Some(self.inner.last_canvas_rect.center())));
        let names: Vec<String> = files.iter().map(|(name, _)| name.clone()).collect();
        let on_canvas = self.inner.dropped_on_canvas(ctx, &names);
        self.drop_at.set(None);
        let document = self.inner.session.active_index().is_some();
        for (file, on_canvas) in files.into_iter().zip(on_canvas) {
            let place = on_canvas || (dropped.is_none() && document && is_picture(&file.0));
            let inbox = if place { &self.inner.services.place_inbox } else { &self.inner.services.inbox };
            if let Some(inbox) = inbox {
                inbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(file);
            }
        }
    }

    fn run(&mut self, ctx: &egui::Context, id: &str) -> bool {
        let result = photocraft_ui_egui::menus::invoke(&mut self.inner, ctx, id, serde_json::json!({}));
        result.map_err(|error| self.report(error)).is_ok()
    }

    fn ask(&mut self, ctx: &egui::Context, ask: keys::Ask) {
        match ask {
            keys::Ask::Picture(source) => self.choose(source, true),
            keys::Ask::Paste if self.inner.session.clipboard.is_none() && Media::available() => self.choose(Source::Paste, true),
            keys::Ask::Paste => self.pending.push("edit.paste"),
            keys::Ask::Command(id) => self.pending.push(id),
            keys::Ask::Export => self.export(ctx),
            keys::Ask::Help => self.show_help = true,
        }
    }

    /// Save the document in PhotoCraft's folder, then ask where a copy goes ([`Self::send`]).
    fn export(&mut self, ctx: &egui::Context) {
        let path = self.inner.session.active().and_then(|d| d.path.clone());
        self.documents.send_when_saved(path.and_then(|p| self.documents.existing(std::path::Path::new(&p)).ok()));
        // A document never saved asks for a name first.
        if let Ok(mut picker) = self.picker.try_borrow_mut() {
            picker.send_next(true);
        }
        if !self.run(ctx, "file.save") {
            self.keep_here();
        }
    }

    fn keep_here(&mut self) {
        self.documents.send_when_saved(None);
        if let Ok(mut picker) = self.picker.try_borrow_mut() {
            picker.send_next(false);
        }
    }

    /// Offer the files just saved to iCloud Drive, a USB drive or another app.
    fn send(&mut self) {
        // One at a time: iPadOS shows one such window.
        let Some(path) = self.documents.take_saved().pop() else { return };
        self.keep_here();
        if let Err(error) = self.media.export(&path) {
            self.report(error);
        }
    }

    fn pencil_tap(&mut self, tap: PencilTap) {
        let ui = &mut self.inner.ui;
        // Changing the tool would end what is being edited.
        if ui.text_edit.is_none() && ui.transform.is_none() && ui.dialogs.is_empty() {
            ui.tool = tapped(tap, ui.tool, self.tools.1);
            self.media.tap();
        }
    }

    /// Two fingers moved the canvas by `by` points.
    fn pan(&mut self, by: egui::Vec2) {
        if by != egui::Vec2::ZERO
            && let Some(shown) = ViewXform::active(&self.inner)
            && let Some(view) = self.inner.session.active_index().and_then(|i| self.inner.ui.views.get_mut(i))
            && shown.zoom > 0.0
        {
            let by = shown.unmap_vec(by) / shown.zoom;
            view.center[0] -= by.x;
            view.center[1] -= by.y;
        }
    }

    /// ⌘V with nothing copied in PhotoCraft pastes the picture on the iPad's pasteboard.
    fn paste_picture(&mut self, input: &mut egui::RawInput) {
        let mut paste = false;
        let take = !self.editing && self.inner.session.clipboard.is_none() && Media::available();
        let swallow = &mut self.swallow_v;
        input.events.retain(|event| match event {
            egui::Event::Key { key: egui::Key::V, pressed: true, modifiers, .. } if take && modifiers.command && !modifiers.shift && !modifiers.alt => {
                paste = !*swallow;
                *swallow = true;
                false
            }
            egui::Event::Key { key: egui::Key::V, pressed: false, .. } => !std::mem::take(swallow),
            _ => true,
        });
        if paste {
            self.choose(Source::Paste, true);
        }
    }

    /// Bring up the on-screen keyboard while text is edited, or while the key bar asks for it, and
    /// share copied text with other apps.
    fn keyboard(&mut self, ctx: &egui::Context) {
        let (editing, copied) = ctx.output(|o| {
            let copied = o.commands.iter().rev().find_map(|c| if let egui::OutputCommand::CopyText(text) = c { Some(text.clone()) } else { None });
            (o.ime.is_some(), copied)
        });
        if let Some(text) = copied {
            self.media.copy_text(&text);
        }
        if editing != self.editing {
            self.editing = editing;
            // winit takes the keyboard when egui starts editing; the next frame takes it back.
            ctx.request_repaint();
        }
        let again = self.keys.take_again() || (editing && ctx.input(|i| i.pointer.any_pressed()));
        let typing = self.media.keyboard(editing || self.keys.keyboard, again);
        // Put away with the keyboard's own key.
        self.keys.keyboard &= typing;
        if typing {
            // The keyboard slides in without telling egui, and the key bar keeps above it.
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
    }

    /// While pictures are dragged over the window: what letting go will do.
    fn show_drop_hint(&self, ctx: &egui::Context) {
        let Some(at) = self.drop_at.get() else { return };
        let canvas = self.inner.last_canvas_rect;
        let place = self.inner.session.active_index().is_some() && canvas.contains(at);
        let area = if place { canvas } else { ctx.content_rect() };
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("photocraft-ipad-drop")));
        let visuals = &ctx.global_style().visuals;
        painter.rect_stroke(area.shrink(3.0), 6.0, egui::Stroke::new(3.0, visuals.selection.bg_fill), egui::StrokeKind::Inside);
        let text = photocraft_ui_egui::i18n::t(if place { "Drop to add as a layer" } else { "Drop to open" });
        let text = painter.layout_no_wrap(text.to_owned(), egui::FontId::proportional(20.0), visuals.strong_text_color());
        let label = egui::Rect::from_center_size(area.center_top() + egui::vec2(0.0, 40.0), text.size() + egui::vec2(28.0, 16.0));
        painter.rect_filled(label, 8.0, visuals.window_fill);
        painter.galley(label.min + egui::vec2(14.0, 8.0), text, visuals.strong_text_color());
    }
}

/// The tool after a double tap on the Pencil with `now` in use and `before` used last.
fn tapped(tap: PencilTap, now: Tool, before: Tool) -> Tool {
    let switch = |to: Tool| if now == to { before } else { to };
    match tap {
        PencilTap::Eraser => switch(Tool::Eraser),
        PencilTap::Color => switch(Tool::Eyedropper),
        PencilTap::Previous => before,
    }
}

/// UIKit points to egui points, which differ when the interface is zoomed.
fn points(ctx: &egui::Context, (x, y): (f32, f32)) -> egui::Pos2 {
    let zoom = ctx.zoom_factor().max(0.01);
    egui::pos2(x / zoom, y / zoom)
}

/// Brushes, gradients and other presets go to their libraries, not onto the canvas.
fn is_picture(name: &str) -> bool {
    !photocraft_ui_egui::preset_files_ui::is_preset_file(name)
}

impl eframe::App for IpadApp {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        for id in std::mem::take(&mut self.pending) {
            self.run(ctx, id);
        }
        if self.inner.ui.tool != self.tools.0 {
            self.tools = (self.inner.ui.tool, self.tools.0);
        }
        self.receive(ctx);
        self.send();
        let welcomed = self.settings.welcomed() || !self.show_help;
        let (bar, folded) = self.keys.place();
        self.settings.keep(settings::Settings { palm_rejection: self.palm.enabled, pencil_seen: self.palm.pencil_seen, welcomed, bar, folded });
        self.snapshots.prune(&mut self.inner);
        self.inner.logic(ctx, frame);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.inner.ui(ui, frame);
        // PhotoCraft installs named fonts at startup; egui applies them on a later pass.
        // Its own editor waits for those fonts, and shell dialogs must wait as well.
        if ui.ctx().cumulative_pass_nr() < 2 {
            ui.ctx().request_repaint();
            return;
        }
        if let Ok(mut picker) = self.picker.try_borrow_mut() {
            picker.show(ui.ctx());
        }
        let system = self.picker.try_borrow_mut().ok().and_then(|mut p| p.take_system());
        if let Some((source, multiple)) = system {
            self.choose(source, multiple);
        }
        let top = self.media.keyboard_top().map(|y| points(ui.ctx(), (0.0, y)).y);
        if let Some(ask) = self.keys.show(ui.ctx(), self.editing || self.keys.keyboard, top) {
            self.ask(ui.ctx(), ask);
            ui.ctx().request_repaint();
        }
        self.show_drop_hint(ui.ctx());
        if self.show_help {
            let mut open = None;
            egui::Window::new("PhotoCraft · native iPad preview")
                .collapsible(false).resizable(false).default_width(470.0)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ui.ctx(), |ui| {
                    ui.heading("Add your pictures");
                    ui.label("Drag a picture here from Photos, Files or Safari, or tap + on the key bar. With a document open it becomes a new layer; otherwise it opens by itself. File → Open reaches Photos and Files too.");
                    if Media::available() {
                        ui.horizontal(|ui| {
                            for (label, source) in [("Open from Photos…", Source::Photos), ("Open from Files…", Source::Files)] {
                                if ui.add_sized([170.0, 44.0], egui::Button::new(label)).clicked() {
                                    open = Some(source);
                                }
                            }
                        });
                    }
                    ui.label("Saves and exports go to Files → On My iPad → PhotoCraft. To keep a copy in iCloud Drive or on a USB drive, use … → Copy to iCloud or USB.");
                    ui.add_space(10.0);
                    ui.label("When you switch apps, PhotoCraft writes a recovery snapshot of every unsaved document, and offers to recover it if iPadOS closed the app. Save your work to keep it as a file.");
                    ui.add_space(10.0);
                    ui.checkbox(&mut self.palm.enabled, "Palm rejection: once Apple Pencil is used, only the Pencil draws on the canvas");
                    ui.label("Fingers still tap the interface. On the canvas: two fingers move and zoom, one finger moves, tap with two fingers to undo and three to redo. Turn it off to paint with a finger again.");
                    ui.label("Key bar: tap Ctrl, Alt, Shift or Space to lock it, tap again to let go, or hold it while the Pencil draws. Alt and a tap sets the Clone Stamp source. Drag the arrow at its left to move the bar, tap it to fold the bar away.");
                    ui.label("Aa opens the keyboard: with Ctrl on, Z is Undo and T is Free Transform. A connected keyboard, mouse or trackpad works too.");
                    ui.label("Right-click: hold a finger still on the canvas or on a panel, or tap the pointer on the key bar and then tap with the Pencil. Double-tap the Pencil for the eraser, as set in Settings → Apple Pencil.");
                    if ui.add_sized([180.0, 44.0], egui::Button::new("Start editing")).clicked() {
                        self.show_help = false;
                    }
                });
            if let Some(source) = open {
                self.show_help = false;
                self.choose(source, true);
            }
        }
        self.keyboard(ui.ctx());
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        // Pictures dragged over the window: UIKit's positions, as winit has no iPadOS drag and drop.
        self.drop_at.set(self.media.hovering().map(|p| points(ctx, p)));
        if self.drop_at.get().is_some() {
            input.hovered_files.push(egui::HoveredFile::default());
        }
        let now = input.time.unwrap_or_default();
        let read = || self.media.pasteboard_text();
        let made = self.hardware.translate(self.media.take_input(), self.editing, self.keys.modifiers(), |p| points(ctx, p), read);
        input.events.extend(made.keys);
        for tap in made.taps {
            self.pencil_tap(tap);
        }
        if cfg!(target_os = "ios") {
            self.keys.touches(&mut input.events, now, |pos| ctx.layer_id_at(pos) == Some(keys::layer()));
        }
        // The on-screen keys first, so the pointer events made below carry them.
        let modifiers = self.keys.apply(input);
        self.paste_picture(input);
        // On iPadOS every pointer event is egui-winit's emulation of a touch; the palm filter
        // replaces it. A desktop development build keeps its mouse.
        if cfg!(target_os = "ios") {
            // The canvas as last laid out, when a document is open. A finger presses only outside it
            // or over a window, menu or popup (egui's panels are on the background layer).
            let canvas = self.inner.session.active_index().map(|_| self.inner.last_canvas_rect);
            let on_ui = |pos: egui::Pos2| canvas.is_none_or(|c| !c.contains(pos)) || ctx.layer_id_at(pos).is_some_and(|l| l.order != egui::Order::Background);
            let events = std::mem::take(&mut input.events);
            let mouse =
                |id: egui::TouchId| self.media.pointer(id.0).map(|right| if right { egui::PointerButton::Secondary } else { egui::PointerButton::Primary });
            let mut events = self.palm.process(events, modifiers, on_ui, mouse);
            // Before the gestures add their own presses, so a pan is never taken for a tap.
            self.keys.right_click(&mut events);
            let navigate = self.palm.rejecting();
            let (events, action) = self.gestures.process(events, now, modifiers, navigate, self.keys.space(), |pos| !on_ui(pos));
            input.events = events;
            // A mouse or trackpad hovers and scrolls while nothing presses.
            if !self.palm.pressing() {
                input.events.extend(made.pointer);
            }
            let repeat = self.hardware.repeat(&mut input.events, now, modifiers);
            for wait in [self.gestures.wake_in(now), repeat].into_iter().flatten() {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
            }
            let pan = self.gestures.take_pan();
            self.pan(pan);
            if let Some(action) = action {
                self.pending.push(match action {
                    gestures::Action::Undo => "edit.undo",
                    gestures::Action::Redo => "edit.redo",
                });
                self.media.tap();
                ctx.request_repaint();
            }
        } else {
            self.keys.right_click(&mut input.events);
        }
        self.inner.raw_input_hook(ctx, input);
    }

    /// eframe calls this when iPadOS sends the app to the background (winit's `Suspended`).
    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        let errors = self.snapshots.take_all(&mut self.inner);
        if let Some(error) = errors.first() {
            log::warn!("Recovery snapshot: {error}");
            self.inner.ui.status = format!("{} {error}", photocraft_ui_egui::i18n::t("Recovery snapshot failed:"));
            self.inner.ui.status_error = true;
        }
    }

    /// Only the background save matters here, not a periodic one.
    fn auto_save_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60 * 60 * 24 * 365)
    }

    /// The editor keeps its own layout; egui's memory is not restored between launches.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn on_exit(&mut self) {
        self.inner.on_exit();
        if let Some(flush) = self.inner.services.flush_autosaves.as_mut() {
            for (_, _, result) in flush() {
                if let Err(error) = result {
                    log::warn!("Recovery snapshot: {error}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(inbox: &Option<photocraft_ui_egui::Inbox>) -> Vec<String> {
        std::mem::take(&mut *inbox.as_ref().unwrap().lock().unwrap()).into_iter().map(|(name, _)| name).collect()
    }

    #[test]
    fn pictures_become_layers_of_an_open_document_and_documents_otherwise() {
        let temp = tempfile::tempdir().unwrap();
        let root = files::Documents::new(temp.path()).unwrap();
        let picker = Rc::new(RefCell::new(files::Picker::new(root.clone())));
        let ctx = egui::Context::default();
        let mut app = IpadApp::new(PhotocraftApp::new(Session::new(), services::make(root.clone(), picker.clone())), root, picker, &ctx);
        let photos = |names: &[&str]| names.iter().map(|n| ((*n).to_owned(), vec![0u8])).collect::<Vec<_>>();

        app.add(&ctx, photos(&["a.jpeg", "b.png"]), None);
        assert_eq!(waiting(&app.inner.services.inbox), ["a.jpeg", "b.png"], "no document: each opens");
        assert!(waiting(&app.inner.services.place_inbox).is_empty());

        app.inner.session.execute("file.new", serde_json::json!({"width": 64, "height": 64})).unwrap();
        app.add(&ctx, photos(&["a.jpeg", "soft.abr"]), None);
        assert_eq!(waiting(&app.inner.services.place_inbox), ["a.jpeg"], "a document is open: a new layer");
        assert_eq!(waiting(&app.inner.services.inbox), ["soft.abr"], "brushes go to their library");

        app.add(&ctx, photos(&["c.png"]), Some((-50.0, -50.0)));
        assert_eq!(waiting(&app.inner.services.inbox), ["c.png"], "dropped beside the canvas: opened");
    }
    #[test]
    fn a_double_tap_goes_to_the_eraser_and_back() {
        assert_eq!(tapped(PencilTap::Eraser, Tool::Brush, Tool::Move), Tool::Eraser);
        assert_eq!(tapped(PencilTap::Eraser, Tool::Eraser, Tool::Brush), Tool::Brush);
        assert_eq!(tapped(PencilTap::Previous, Tool::Move, Tool::Brush), Tool::Brush);
        assert_eq!(tapped(PencilTap::Color, Tool::Brush, Tool::Eraser), Tool::Eyedropper);
    }

    #[test]
    fn two_fingers_move_the_document_with_them() {
        let temp = tempfile::tempdir().unwrap();
        let root = files::Documents::new(temp.path()).unwrap();
        let picker = Rc::new(RefCell::new(files::Picker::new(root.clone())));
        let ctx = egui::Context::default();
        let mut app = IpadApp::new(PhotocraftApp::new(Session::new(), services::make(root.clone(), picker.clone())), root, picker, &ctx);
        app.pan(egui::vec2(10.0, 0.0));
        app.inner.session.execute("file.new", serde_json::json!({"width": 64, "height": 64})).unwrap();
        app.inner.last_canvas_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 400.0));
        // Views are made for new documents by the editor's own frame.
        if app.inner.ui.views.is_empty() {
            app.inner.ui.views.push(Default::default());
        }
        let screen = |app: &IpadApp| ViewXform::active(&app.inner).unwrap().to_screen(0.0, 0.0);
        let before = screen(&app);
        app.pan(egui::vec2(30.0, -20.0));
        let moved = screen(&app) - before;
        assert!((moved - egui::vec2(30.0, -20.0)).length() < 1.5, "{moved:?}");
    }
}
