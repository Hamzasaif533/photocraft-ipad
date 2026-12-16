//! Keep unsaved work when iPadOS sends PhotoCraft to the background.
//!
//! iPadOS can end a background app at any time without asking. winit reports the app resigning
//! active (switching apps, the Home gesture, Control Centre, a call) as `Suspended`, and eframe
//! answers that by calling `App::save`. There the shell writes a crash-recovery snapshot of every
//! document with unsaved changes and waits for the writes, through the same recovery store as the
//! timed autosave (Preferences › File Handling), so the next launch offers to recover them.
//!
//! The editor's own autosave bookkeeping doesn't see these snapshots, so this module drops a
//! snapshot itself once its document is saved or closed (otherwise a saved document would be
//! offered for recovery at the next launch).

use photocraft_ui_egui::PhotocraftApp;

#[derive(Debug, Default)]
pub struct Snapshots {
    /// (document id, revision) of each snapshot this module wrote.
    taken: Vec<(u64, u64)>,
}

impl Snapshots {
    /// Snapshot every document with unsaved changes and wait until the files are written.
    /// Returns the errors, if any.
    pub fn take_all(&mut self, app: &mut PhotocraftApp) -> Vec<String> {
        let jobs: Vec<_> = app
            .session
            .documents()
            .iter()
            .filter(|d| d.is_dirty() && !self.taken.contains(&(d.doc.id.0, d.revision)))
            .map(|d| (d.doc.clone(), d.revision, d.path.clone()))
            .collect();
        let mut errors = Vec::new();
        let Some(save) = app.services.autosave.as_mut() else { return errors };
        for (doc, revision, path) in jobs {
            match save(&doc, revision, path.as_deref()) {
                Ok(()) => {
                    self.taken.retain(|(id, _)| *id != doc.id.0);
                    self.taken.push((doc.id.0, revision));
                }
                Err(e) => errors.push(e),
            }
        }
        if let Some(flush) = app.services.flush_autosaves.as_mut() {
            errors.extend(flush().into_iter().filter_map(|(_, _, result)| result.err()));
        }
        errors
    }

    /// Drop the snapshots of documents that were saved or closed since.
    pub fn prune(&mut self, app: &mut PhotocraftApp) {
        if self.taken.is_empty() {
            return;
        }
        let dirty: Vec<u64> = app.session.documents().iter().filter(|d| d.is_dirty()).map(|d| d.doc.id.0).collect();
        let (keep, gone): (Vec<_>, Vec<_>) = self.taken.iter().copied().partition(|(id, _)| dirty.contains(id));
        self.taken = keep;
        if let Some(discard) = app.services.discard_autosave.as_mut() {
            for (id, _) in gone {
                discard(id);
            }
        }
    }
}
