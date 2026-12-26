//! Native file chooser restricted to the application's Files-visible Documents.
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use photocraft_ipad_media::{Media, Source};
use photocraft_ui_egui::{FileDialogAnswer, FileDialogReply, FileDialogRequest};

#[derive(Clone)]
pub struct Documents {
    root: PathBuf,
    outbox: Arc<Mutex<Outbox>>,
}

/// Saved files the user wants a copy of elsewhere (iCloud Drive, a USB drive).
#[derive(Default)]
struct Outbox {
    /// The file to copy once it is written, which happens on a worker thread.
    awaited: Option<PathBuf>,
    saved: Vec<PathBuf>,
}

fn path_text(path: &Path) -> Result<String, String> {
    path.to_str().map(str::to_owned).ok_or_else(|| "The file or folder name is not valid Unicode; rename it in Files".into())
}

impl Documents {
    pub fn new(path: impl AsRef<Path>) -> Result<Self, String> {
        std::fs::create_dir_all(path.as_ref()).map_err(|e| format!("Cannot create Documents: {e}"))?;
        path.as_ref().canonicalize().map(|root| Self { root, outbox: Arc::default() }).map_err(|e| e.to_string())
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    fn outbox(&self) -> MutexGuard<'_, Outbox> {
        self.outbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Offer a copy of `path` once it is next saved. `None`: no longer.
    pub fn send_when_saved(&self, path: Option<PathBuf>) {
        self.outbox().awaited = path;
    }

    /// The files saved since the last call that the user wants a copy of.
    pub fn take_saved(&self) -> Vec<PathBuf> {
        std::mem::take(&mut self.outbox().saved)
    }

    pub fn existing(&self, path: &Path) -> Result<PathBuf, String> {
        let canonical = path.canonicalize().map_err(|e| e.to_string())?;
        if canonical.starts_with(&self.root) { Ok(canonical) } else { Err("Choose a file in PhotoCraft's Documents folder".into()) }
    }

    pub fn destination(&self, directory: &Path, name: &str) -> Result<PathBuf, String> {
        let name = name.trim();
        if name.is_empty()
            || name.contains(['/', '\\', ':', '\0'])
            || name.chars().any(char::is_control)
            || !matches!(Path::new(name).components().collect::<Vec<_>>().as_slice(), [Component::Normal(_)])
        {
            return Err("Enter a file name without a folder or path".into());
        }
        let directory = self.existing(directory)?;
        if !directory.is_dir() {
            return Err("The selected location is not a folder".into());
        }
        let path = directory.join(name);
        if std::fs::symlink_metadata(&path).is_ok() {
            self.existing(&path)?;
            if path.is_dir() {
                return Err("A folder already has that name".into());
            }
        }
        Ok(path)
    }

    pub fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        self.write_progress(path, bytes, &|_| {})
    }

    /// [`Self::write`] reporting the fraction written.
    pub fn write_progress(&self, path: &Path, bytes: &[u8], progress: &dyn Fn(f32)) -> Result<(), String> {
        let name = path.file_name().and_then(|name| name.to_str()).ok_or("The file name is not Unicode")?;
        let parent = path.parent().ok_or("The file has no folder")?;
        let destination = self.destination(parent, name)?;
        photocraft_format::atomic_write_progress(&destination, bytes, progress).map_err(|e| e.to_string())?;
        let mut outbox = self.outbox();
        if let Some(path) = outbox.awaited.take_if(|awaited| *awaited == destination) {
            outbox.saved.push(path);
        }
        Ok(())
    }
}

pub struct Picker {
    documents: Documents,
    directory: PathBuf,
    request: Option<FileDialogRequest>,
    reply: Option<FileDialogReply>,
    entries: Vec<(PathBuf, bool)>,
    selected: BTreeSet<PathBuf>,
    filename: String,
    error: Option<String>,
    /// Save was tapped on a file that exists: ask before replacing it.
    replace: Option<PathBuf>,
    /// The system picker the user asked for, and whether it may answer with several files.
    system: Option<(Source, bool)>,
    /// This save is to be copied elsewhere too.
    send: bool,
}

/// A row of the file list.
const ROW: f32 = 44.0;

fn matches_filter(name: &str, extensions: Option<&[String]>) -> bool {
    extensions.is_none_or(|list| Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(|ext| list.iter().any(|e| e.eq_ignore_ascii_case(ext))))
}

impl Picker {
    pub fn new(documents: Documents) -> Self {
        Self {
            directory: documents.path().to_path_buf(),
            documents,
            request: None,
            reply: None,
            entries: Vec::new(),
            selected: BTreeSet::new(),
            filename: String::new(),
            error: None,
            replace: None,
            system: None,
            send: false,
        }
    }

    /// The next Save is to be copied elsewhere too (or, `false`, not any more).
    pub fn send_next(&mut self, send: bool) {
        self.send = send;
    }

    /// The system picker the user asked for in the chooser, once.
    pub fn take_system(&mut self) -> Option<(Source, bool)> {
        self.system.take()
    }

    /// Show why a system picker didn't open or a file didn't arrive. False when no chooser is open.
    pub fn fail(&mut self, error: &str) -> bool {
        if self.request.is_some() {
            self.error = Some(error.to_owned());
        }
        self.request.is_some()
    }

    /// Answer an Open request with files from Photos or Files. Gives them back when the chooser
    /// isn't open for reading files.
    pub fn answer(&mut self, mut files: Vec<(String, Vec<u8>)>) -> Option<Vec<(String, Vec<u8>)>> {
        let Some(FileDialogRequest::Open { multiple, extensions, .. }) = &self.request else { return Some(files) };
        files.retain(|(name, _)| matches_filter(name, extensions.as_deref()));
        if !multiple {
            files.truncate(1);
        }
        match files.len() {
            0 => self.error = Some("PhotoCraft can't use that kind of file here".into()),
            1 => self.finish(files.pop().map(|(name, bytes)| FileDialogAnswer::Contents(name, bytes))),
            _ => self.finish(Some(FileDialogAnswer::ContentsMany(files))),
        }
        None
    }

    pub fn ask(&mut self, request: FileDialogRequest, reply: FileDialogReply) {
        if self.reply.is_some() {
            reply.send(Some(FileDialogAnswer::Unavailable("A file chooser is already open".into())));
            return;
        }
        self.filename = match &request {
            FileDialogRequest::Save { suggested } => Path::new(suggested).file_name().and_then(|n| n.to_str()).unwrap_or("Untitled.psd").to_owned(),
            _ => String::new(),
        };
        // Save As starts in the document's own folder, not wherever the chooser was last.
        if let FileDialogRequest::Save { suggested } = &request
            && let Some(folder) = Path::new(suggested).parent().filter(|p| p.is_absolute()).and_then(|p| self.documents.existing(p).ok())
        {
            self.directory = folder;
        }
        self.replace = None;
        self.system = None;
        self.request = Some(request);
        self.reply = Some(reply);
        self.selected.clear();
        self.refresh();
    }

    fn refresh(&mut self) {
        self.error = None;
        self.replace = None;
        self.entries.clear();
        let listing = match std::fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let extensions = match &self.request {
            Some(FileDialogRequest::Open { extensions, .. }) => extensions.as_deref(),
            _ => None,
        };
        for entry in listing.take(10_001) {
            if self.entries.len() >= 10_000 {
                self.error = Some("This folder has too many entries. Organize files into subfolders in Files.".into());
                break;
            }
            let Ok(entry) = entry else { continue };
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            // Only a link can lead out of Documents; checking every name on disk made a large
            // folder slow to open.
            let (path, directory) = if kind.is_symlink() {
                let Ok(path) = self.documents.existing(&entry.path()) else { continue };
                let directory = path.is_dir();
                (path, directory)
            } else {
                (entry.path(), kind.is_dir())
            };
            if directory || matches_filter(&name, extensions) {
                self.entries.push((path, directory));
            }
        }
        self.entries.sort_by_cached_key(|(path, directory)| (!directory, path.file_name().map(|n| n.to_string_lossy().to_lowercase())));
    }

    fn finish(&mut self, answer: Option<FileDialogAnswer>) {
        self.request = None;
        self.replace = None;
        self.system = None;
        self.selected.clear();
        self.send = false;
        if answer.is_none() {
            self.documents.send_when_saved(None);
        }
        if let Some(reply) = self.reply.take() {
            reply.send(answer);
        }
    }

    /// The answer to Save, or `None` when the file exists and the user hasn't agreed to replace it.
    fn save_to(&mut self) -> Result<Option<FileDialogAnswer>, String> {
        self.error = None;
        let path = self.documents.destination(&self.directory, &self.filename)?;
        if path.exists() && self.replace.as_ref() != Some(&path) {
            self.replace = Some(path);
            return Ok(None);
        }
        let answer = path_text(&path)?;
        self.documents.send_when_saved(self.send.then_some(path));
        Ok(Some(FileDialogAnswer::SaveTo(answer)))
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let Some(request) = &self.request else { return };
        let save = matches!(request, FileDialogRequest::Save { .. });
        let folder = matches!(request, FileDialogRequest::Folder { .. });
        let multiple = matches!(request, FileDialogRequest::Open { multiple: true, .. });
        // Photos has only pictures to offer.
        let photos = matches!(request, FileDialogRequest::Open { extensions, .. } if matches_filter("a.jpg", extensions.as_deref()));
        let title = if save {
            "Save in PhotoCraft"
        } else if folder {
            "Choose a PhotoCraft folder"
        } else {
            "Open from PhotoCraft"
        };
        let mut open = true;
        egui::Window::new(title)
            .id(egui::Id::new("ipad_files"))
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .open(&mut open)
            .collapsible(false)
            .default_size([620.0, 460.0])
            .min_size([280.0, 220.0])
            .show(ctx, |ui| {
                if !save && !folder && Media::available() {
                    ui.horizontal(|ui| {
                        for (label, source, shown) in [("From Photos…", Source::Photos, photos), ("From Files or iCloud…", Source::Files, true)] {
                            if shown && ui.add(egui::Button::new(label).min_size(egui::vec2(150.0, ROW))).clicked() {
                                self.error = None;
                                self.system = Some((source, multiple));
                            }
                        }
                    });
                    ui.label("Or choose a file saved in PhotoCraft's own folder:");
                } else {
                    ui.label("Files saved here appear in Files → On My iPad → PhotoCraft.");
                    if save && Media::available() {
                        ui.checkbox(&mut self.send, "Then put a copy in iCloud Drive or on a USB drive");
                    }
                }
                ui.horizontal(|ui| {
                    if ui.add_enabled(self.directory != self.documents.path(), egui::Button::new("Up").min_size(egui::vec2(56.0, 44.0))).clicked()
                        && let Some(parent) = self.directory.parent().and_then(|p| self.documents.existing(p).ok())
                    {
                        self.directory = parent;
                        self.selected.clear();
                        self.refresh();
                    }
                    if ui.add_sized([84.0, 44.0], egui::Button::new("Refresh")).clicked() {
                        self.refresh();
                    }
                    ui.label(
                        self.directory
                            .strip_prefix(self.documents.path())
                            .ok()
                            .filter(|p| !p.as_os_str().is_empty())
                            .map_or_else(|| "Documents".to_owned(), |p| p.display().to_string()),
                    );
                });
                let mut enter = None;
                if self.entries.is_empty() {
                    ui.label("No matching files in this folder.");
                }
                // Only the rows in view are laid out, whatever the size of the folder.
                egui::ScrollArea::vertical().max_height(280.0).show_rows(ui, ROW, self.entries.len(), |ui, rows| {
                    for (path, directory) in self.entries.get(rows).unwrap_or_default() {
                        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue };
                        if *directory {
                            if ui.add_sized([ui.available_width(), 44.0], egui::Button::new(format!("Folder · {name}"))).clicked() {
                                enter = Some(path.clone());
                            }
                        } else if !folder
                            && ui.add_sized([ui.available_width(), 44.0], egui::Button::new(name).selected(self.selected.contains(path))).clicked()
                        {
                            if save {
                                self.filename = name.to_owned();
                                self.replace = None;
                            } else if self.selected.contains(path) {
                                self.selected.remove(path);
                            } else {
                                if !multiple {
                                    self.selected.clear();
                                }
                                self.selected.insert(path.clone());
                            }
                        }
                    }
                });
                if let Some(path) = enter {
                    self.directory = path;
                    self.selected.clear();
                    self.refresh();
                }
                if save {
                    ui.label("File name (the extension chooses the format):");
                    if ui.add_sized([ui.available_width(), 44.0], egui::TextEdit::singleline(&mut self.filename)).changed() {
                        self.replace = None;
                    }
                }
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if let Some(path) = &self.replace {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    ui.colored_label(ui.visuals().warn_fg_color, format!("“{name}” already exists. Replace it, or type another name."));
                }
                ui.horizontal(|ui| {
                    if ui.add_sized([100.0, 44.0], egui::Button::new("Cancel")).clicked() {
                        self.finish(None);
                    }
                    let enabled = save || folder || !self.selected.is_empty();
                    if ui
                        .add_enabled(
                            enabled,
                            egui::Button::new(if self.replace.is_some() {
                                "Replace"
                            } else if save {
                                "Save"
                            } else if folder {
                                "Choose folder"
                            } else {
                                "Open"
                            })
                            .min_size(egui::vec2(130.0, 44.0)),
                        )
                        .clicked()
                    {
                        let answer = if save {
                            self.save_to()
                        } else if folder {
                            path_text(&self.directory).map(|p| Some(FileDialogAnswer::FolderTo(p)))
                        } else {
                            self.selected.iter().map(|p| path_text(p)).collect::<Result<Vec<_>, _>>().map(|paths| Some(FileDialogAnswer::Paths(paths)))
                        };
                        match answer {
                            Ok(Some(answer)) => self.finish(Some(answer)),
                            // Waiting for Replace.
                            Ok(None) => {}
                            Err(error) => self.error = Some(error),
                        }
                    }
                });
            });
        if !open {
            self.finish(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saves_are_atomic_and_restricted_to_documents() {
        let temp = tempfile::tempdir().unwrap();
        let docs = Documents::new(temp.path().join("Documents")).unwrap();
        let file = docs.destination(docs.path(), "drawing.psd").unwrap();
        docs.write(&file, b"first").unwrap();
        docs.write(&file, b"second").unwrap();
        assert_eq!(std::fs::read(file).unwrap(), b"second");
        assert!(docs.write(&temp.path().join("outside.psd"), b"no").is_err());
        for bad in ["", ".", "..", "../escape.png", "folder/file.png", "folder\\file.png", "bad\0.png", "a:b.png", "bad\n.png"] {
            assert!(docs.destination(docs.path(), bad).is_err(), "{bad:?}");
        }
    }
    #[test]
    fn nested_files_are_available_and_folders_cannot_be_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let docs = Documents::new(temp.path()).unwrap();
        std::fs::create_dir(docs.path().join("Sketches")).unwrap();
        let file = docs.destination(&docs.path().join("Sketches"), "été.png").unwrap();
        docs.write(&file, b"image").unwrap();
        assert!(docs.existing(&file).is_ok());
        assert!(docs.destination(docs.path(), "Sketches").is_err());
    }
    #[test]
    fn saving_over_a_file_asks_first() {
        let temp = tempfile::tempdir().unwrap();
        let docs = Documents::new(temp.path()).unwrap();
        std::fs::write(docs.path().join("Art.psd"), b"old").unwrap();
        let mut picker = Picker::new(docs);
        picker.filename = "New.psd".into();
        assert!(matches!(picker.save_to(), Ok(Some(FileDialogAnswer::SaveTo(_)))), "a new name saves at once");
        picker.filename = "Art.psd".into();
        assert_eq!(picker.save_to(), Ok(None), "an existing one asks");
        assert!(matches!(picker.save_to(), Ok(Some(FileDialogAnswer::SaveTo(_)))), "and saves on the second tap");
        std::fs::write(picker.documents.path().join("Other.psd"), b"old").unwrap();
        picker.filename = "Other.psd".into();
        assert_eq!(picker.save_to(), Ok(None), "agreeing to one file is not agreeing to another");
    }

    #[test]
    fn a_save_to_be_copied_elsewhere_is_offered_once_written() {
        let temp = tempfile::tempdir().unwrap();
        let docs = Documents::new(temp.path()).unwrap();
        let mut picker = Picker::new(docs.clone());
        picker.filename = "Art.psd".into();
        picker.send_next(true);
        picker.save_to().unwrap();
        let path = docs.path().join("Art.psd");
        docs.write(&docs.path().join("Other.psd"), b"x").unwrap();
        assert!(docs.take_saved().is_empty(), "nothing yet: it isn't written");
        docs.write(&path, b"x").unwrap();
        assert_eq!(docs.take_saved(), std::slice::from_ref(&path));
        docs.write(&path, b"x").unwrap();
        assert!(docs.take_saved().is_empty(), "a later save is only a save");
    }

    #[test]
    fn files_from_the_system_pickers_answer_an_open_request() {
        let temp = tempfile::tempdir().unwrap();
        let mut picker = Picker::new(Documents::new(temp.path()).unwrap());
        let photo = || vec![("IMG_1.jpeg".to_owned(), vec![1u8]), ("IMG_2.jpeg".to_owned(), vec![2u8])];
        assert_eq!(picker.answer(photo()), Some(photo()), "no chooser is open: the shell adds them itself");
        let open = |extensions: &[&str]| FileDialogRequest::Open {
            multiple: false,
            initial_dir: None,
            extensions: Some(extensions.iter().map(|e| (*e).to_owned()).collect()),
        };
        picker.request = Some(open(&["cube"]));
        assert_eq!(picker.answer(photo()), None);
        assert!(picker.request.is_some() && picker.error.is_some(), "a photo is no LUT: the chooser stays and says so");
        picker.request = Some(open(&["jpg", "jpeg"]));
        assert_eq!(picker.answer(photo()), None);
        assert!(picker.request.is_none(), "answered");
    }

    #[test]
    fn folders_come_first_and_names_sort_without_case() {
        let temp = tempfile::tempdir().unwrap();
        let docs = Documents::new(temp.path()).unwrap();
        for name in ["b.png", "A.png", ".hidden.png"] {
            std::fs::write(docs.path().join(name), []).unwrap();
        }
        std::fs::create_dir(docs.path().join("Zoo")).unwrap();
        let mut picker = Picker::new(docs);
        picker.refresh();
        let names: Vec<_> = picker.entries.iter().map(|(p, _)| p.file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, ["Zoo", "A.png", "b.png"]);
    }

    #[cfg(not(target_os = "ios"))]
    #[test]
    #[ignore = "Offscreen visual QA: writes portrait and landscape PNGs to PHOTOCRAFT_IPAD_QA_DIR"]
    fn render_native_file_chooser() {
        use std::cell::RefCell;
        use std::rc::Rc;
        let output = std::env::var_os("PHOTOCRAFT_IPAD_QA_DIR").map(PathBuf::from).expect("set PHOTOCRAFT_IPAD_QA_DIR");
        std::fs::create_dir_all(&output).unwrap();
        for (name, width, height) in [("landscape", 1180.0, 820.0), ("portrait", 820.0, 1180.0), ("compact", 768.0, 1024.0)] {
            let temp = tempfile::tempdir().unwrap();
            let docs = Documents::new(temp.path()).unwrap();
            std::fs::create_dir(docs.path().join("Sketches")).unwrap();
            std::fs::write(docs.path().join("Landscape.psd"), []).unwrap();
            std::fs::write(docs.path().join("Portrait.png"), []).unwrap();
            let picker = Rc::new(RefCell::new(Picker::new(docs.clone())));
            let mut harness = egui_kittest::Harness::builder().with_size([width, height]).wgpu().build_eframe(move |cc| {
                photocraft_ui_egui::PhotocraftApp::setup_context(&cc.egui_ctx, photocraft_ui_egui::theme::ThemeKind::Pro);
                let mut inner = photocraft_ui_egui::PhotocraftApp::new(photocraft_engine::Session::new(), crate::services::make(docs.clone(), picker.clone()));
                inner.custom_titlebar = false;
                if let Some(state) = cc.wgpu_render_state.clone() {
                    inner.set_wgpu(state);
                }
                crate::IpadApp::new(inner, docs, picker, &cc.egui_ctx)
            });
            harness.state_mut().show_help = false;
            let context = harness.ctx.clone();
            photocraft_ui_egui::menus::invoke(&mut harness.state_mut().inner, &context, "file.open", Default::default()).unwrap();
            harness.run_steps(6);
            assert!(harness.state().picker.try_borrow().unwrap().request.is_some(), "File → Open reaches the native chooser");
            let image = harness.render().unwrap();
            let pixels = photocraft_codecs::Image::from_u8(image.width(), image.height(), photocraft_codecs::ChannelLayout::Rgba, image.into_raw()).unwrap();
            let bytes = photocraft_codecs::encode(&pixels, photocraft_codecs::Format::Png, &Default::default()).unwrap();
            std::fs::write(output.join(format!("PhotoCraft-iPad-{name}.png")), bytes).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_cannot_escape_the_container() {
        let temp = tempfile::tempdir().unwrap();
        let docs = Documents::new(temp.path().join("Documents")).unwrap();
        std::fs::write(temp.path().join("outside"), b"keep").unwrap();
        std::os::unix::fs::symlink(temp.path().join("outside"), docs.path().join("link")).unwrap();
        assert!(docs.existing(&docs.path().join("link")).is_err());
        assert!(docs.destination(docs.path(), "link").is_err());
    }
}
