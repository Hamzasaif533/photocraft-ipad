//! A native iPadOS executable: the existing Rust editor, egui and wgpu/Metal.
//! Files are exchanged through the app's Documents directory, exposed in Files.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod files;
mod gestures;
mod keys;
mod lifecycle;
mod palm;
mod services;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use photocraft_engine::Session;
use photocraft_ui_egui::{PhotocraftApp, theme::ThemeKind};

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
            let mut inner = PhotocraftApp::new(Session::new(), services::make(root, picker));
            inner.custom_titlebar = false;
            if let Some(state) = cc.wgpu_render_state.clone() {
                inner.set_wgpu(state);
            }
            Ok(Box::new(IpadApp::new(inner, ui_picker)))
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
    /// On-screen Alt, Shift and Space (keys.rs).
    keys: keys::Keys,
    /// Recovery snapshots written when the app went to the background (lifecycle.rs).
    snapshots: lifecycle::Snapshots,
    /// A gesture's command, run at the start of the next frame.
    pending: Option<gestures::Action>,
}

impl IpadApp {
    fn new(inner: PhotocraftApp, picker: Rc<RefCell<files::Picker>>) -> Self {
        Self {
            inner,
            picker,
            show_help: true,
            palm: palm::PalmFilter::default(),
            gestures: gestures::Gestures::default(),
            keys: keys::Keys::default(),
            snapshots: lifecycle::Snapshots::default(),
            pending: None,
        }
    }
}

impl eframe::App for IpadApp {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if let Some(action) = self.pending.take() {
            let id = match action {
                gestures::Action::Undo => "edit.undo",
                gestures::Action::Redo => "edit.redo",
            };
            if let Err(error) = photocraft_ui_egui::menus::invoke(&mut self.inner, ctx, id, serde_json::json!({})) {
                self.inner.ui.status = error;
                self.inner.ui.status_error = true;
            }
        }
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
        self.keys.show(ui.ctx());
        if self.show_help {
            egui::Window::new("PhotoCraft · native iPad preview")
                .collapsible(false).resizable(false).default_width(470.0)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ui.ctx(), |ui| {
                    ui.heading("Your files are in the Files app");
                    ui.label("Copy a photo, PNG, JPEG or PSD into On My iPad → PhotoCraft, then use File → Open here. Saves and exports appear in the same folder.");
                    ui.add_space(10.0);
                    ui.label("This development build uses the native Rust editor and Metal. Its file chooser is limited to PhotoCraft's Documents folder. iCloud document pickers, Share/Open With, and full Apple Pencil behavior still need device integration and testing.");
                    ui.add_space(10.0);
                    ui.label("When you switch apps, PhotoCraft writes a recovery snapshot of every unsaved document, and offers to recover it if iPadOS closed the app. Save your work to keep it as a file.");
                    ui.add_space(10.0);
                    ui.checkbox(&mut self.palm.enabled, "Palm rejection: once Apple Pencil is used, only the Pencil draws on the canvas");
                    ui.label("Fingers still tap the interface. On the canvas: pinch to zoom, drag one finger to pan, tap with two fingers to undo and three to redo. Turn it off to paint with a finger again.");
                    ui.label("The Alt, Shift and Space keys at the bottom left stay down until you tap them again: Alt-tap sets the Clone Stamp source.");
                    ui.label("Right-click: hold a finger still on the canvas or on a panel, or tap the Right-click key and then tap with the Pencil.");
                    if ui.add_sized([180.0, 44.0], egui::Button::new("Start editing")).clicked() {
                        self.show_help = false;
                    }
                });
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        // The on-screen keys first, so the pointer events made below carry them.
        let modifiers = self.keys.apply(input);
        // On iPadOS every pointer event is egui-winit's emulation of a touch; the palm filter
        // replaces it. A desktop development build keeps its mouse.
        if cfg!(target_os = "ios") {
            // The canvas as last laid out, when a document is open. A finger presses only outside it
            // or over a window, menu or popup (egui's panels are on the background layer).
            let canvas = self.inner.session.active_index().map(|_| self.inner.last_canvas_rect);
            let on_ui = |pos: egui::Pos2| canvas.is_none_or(|c| !c.contains(pos)) || ctx.layer_id_at(pos).is_some_and(|l| l.order != egui::Order::Background);
            let events = std::mem::take(&mut input.events);
            let events = self.palm.process(events, modifiers, on_ui);
            let now = input.time.unwrap_or_default();
            let navigate = self.palm.rejecting();
            let (events, action) = self.gestures.process(events, now, modifiers, navigate, self.keys.space, |pos| !on_ui(pos));
            input.events = events;
            if let Some(wait) = self.gestures.wake_in(now) {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
            }
            if action.is_some() {
                self.pending = action;
                ctx.request_repaint();
            }
        }
        self.keys.right_click(&mut input.events);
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
