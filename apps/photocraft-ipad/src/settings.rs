//! What the iPad shell itself remembers between launches (the editor keeps its own preferences).

use std::path::{Path, PathBuf};

/// `<Documents>/.photocraft-ipad/shell.json`.
pub struct Store {
    path: PathBuf,
    saved: Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub palm_rejection: bool,
    /// A Pencil was used before: the first palm of a new session doesn't paint either.
    pub pencil_seen: bool,
    /// The start window was closed once; Help on the key bar shows it again.
    pub welcomed: bool,
    /// Where the key bar is: points from the left and from the bottom of the window.
    pub bar: [i32; 2],
    /// The key bar is folded to one button.
    pub folded: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { palm_rejection: true, pencil_seen: false, welcomed: false, bar: [12, 40], folded: false }
    }
}

impl Store {
    /// The settings as last saved, or the defaults where the file is missing or damaged.
    pub fn open(documents: &Path) -> (Self, Settings) {
        let path = documents.join(".photocraft-ipad").join("shell.json");
        let json: serde_json::Value = std::fs::read(&path).ok().and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default();
        let default = Settings::default();
        let flag = |key: &str, default: bool| json.get(key).and_then(serde_json::Value::as_bool).unwrap_or(default);
        let saved = Settings {
            palm_rejection: flag("palmRejection", default.palm_rejection),
            pencil_seen: flag("pencilSeen", default.pencil_seen),
            welcomed: flag("welcomed", default.welcomed),
            bar: serde_json::from_value(json.get("bar").cloned().unwrap_or_default()).unwrap_or(default.bar),
            folded: flag("folded", default.folded),
        };
        (Self { path, saved }, saved)
    }

    /// The start window was closed once, now or in an earlier session.
    pub fn welcomed(&self) -> bool {
        self.saved.welcomed
    }

    /// Write the settings when they changed. A failure is logged and not retried until the next
    /// change: losing one of these costs a tap.
    pub fn keep(&mut self, now: Settings) {
        if now == self.saved {
            return;
        }
        self.saved = now;
        let text = serde_json::json!({"palmRejection": now.palm_rejection, "pencilSeen": now.pencil_seen, "welcomed": now.welcomed, "bar": now.bar, "folded": now.folded}).to_string();
        if let Err(error) = photocraft_format::atomic_write(&self.path, text.as_bytes()) {
            log::warn!("Shell settings: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_a_restart_and_a_damaged_file() {
        let temp = tempfile::tempdir().unwrap();
        let (mut store, first) = Store::open(temp.path());
        assert_eq!(first, Settings::default());
        let changed = Settings { palm_rejection: false, pencil_seen: true, welcomed: true, bar: [300, 8], folded: true };
        store.keep(changed);
        assert_eq!(Store::open(temp.path()).1, changed);
        std::fs::write(temp.path().join(".photocraft-ipad/shell.json"), b"{ nonsense").unwrap();
        assert_eq!(Store::open(temp.path()).1, Settings::default());
    }
}
