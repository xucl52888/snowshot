//! Screenshot history: `%APPDATA%\SnowShot\history.json` plus PNG copies in
//! `%APPDATA%\SnowShot\history\` for captures that were not saved elsewhere.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    /// Local time label, e.g. `12-21 22:31`.
    pub time: String,
    pub path: String,
    pub w: u32,
    pub h: u32,
}

pub fn history_dir() -> PathBuf {
    config::config_dir().join("history")
}

pub fn index_path() -> PathBuf {
    config::config_dir().join("history.json")
}

/// Entries newest first. Missing / malformed index → empty list.
pub fn list() -> Vec<HistoryEntry> {
    let Ok(text) = fs::read_to_string(index_path()) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<HistoryEntry>>(&text).unwrap_or_default()
}

fn save(entries: &[HistoryEntry]) {
    let path = index_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(entries) {
        let _ = fs::write(path, text);
    }
}

/// Record a finished capture (newest first), keep at most `limit` entries and
/// delete history-owned PNGs that fell off the end. User files in Pictures are
/// never deleted.
pub fn record(path: &Path, w: u32, h: u32, limit: usize) {
    if limit == 0 {
        return;
    }
    let path_str = path.to_string_lossy().to_string();
    let mut entries = list();
    entries.retain(|e| e.path != path_str);
    entries.insert(
        0,
        HistoryEntry {
            time: crate::capture::short_clock(),
            path: path_str,
            w,
            h,
        },
    );
    let own_dir = history_dir();
    while entries.len() > limit {
        if let Some(old) = entries.pop() {
            prune_file(&old.path, &own_dir);
        }
    }
    save(&entries);
}

fn prune_file(path: &str, own_dir: &Path) {
    let p = Path::new(path);
    // Only files placed directly inside the history folder belong to us.
    if p.parent().map(|d| d == own_dir).unwrap_or(false) {
        let _ = fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_only_removes_files_inside_history_dir() {
        let dir = std::env::temp_dir().join(format!("snowshot-hist-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let inside = dir.join("a.png");
        let outside = dir.join("keep").join("b.png");
        let _ = fs::create_dir_all(outside.parent().unwrap());
        fs::write(&inside, b"x").unwrap();
        fs::write(&outside, b"y").unwrap();

        prune_file(&inside.to_string_lossy(), &dir);
        assert!(!inside.exists());
        prune_file(&outside.to_string_lossy(), &dir);
        assert!(outside.exists(), "files outside history dir must survive");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn entry_roundtrips_json() {
        let e = HistoryEntry {
            time: "12-21 22:31".into(),
            path: "C:\\x\\a.png".into(),
            w: 600,
            h: 400,
        };
        let text = serde_json::to_string(&vec![e.clone()]).unwrap();
        let back: Vec<HistoryEntry> = serde_json::from_str(&text).unwrap();
        assert_eq!(back, vec![e]);
        assert!(serde_json::from_str::<Vec<HistoryEntry>>("garbage").is_err());
    }
}
