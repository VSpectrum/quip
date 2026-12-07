//! Workspace-scoped persistence for unnamed (untitled) editor tabs.
//!
//! Backups live under `<backup_root>/.tmp-quip/`:
//! - `index.toml` — ordered tab metadata
//! - `<id>.txt` — raw UTF-8 buffer text
//!
//! `backup_root` is the open folder, else a file-only launch parent, else the home directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const TMP_DIR_NAME: &str = ".tmp-quip";
pub const IDLE_SECS: f64 = 10.0;

const INDEX_NAME: &str = "index.toml";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupIndex {
    #[serde(default)]
    pub tabs: Vec<BackupEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupEntry {
    pub id: String,
    pub title_hint: String,
    #[serde(default)]
    pub caret: usize,
    #[serde(default)]
    pub active: bool,
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn resolve_backup_root(project_root: Option<&Path>, launch_file_dir: Option<&Path>) -> PathBuf {
    if let Some(root) = project_root {
        return root.to_path_buf();
    }
    if let Some(dir) = launch_file_dir {
        return dir.to_path_buf();
    }
    home_dir()
}

pub fn temp_dir(backup_root: &Path) -> PathBuf {
    backup_root.join(TMP_DIR_NAME)
}

pub fn new_backup_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}")
}

pub fn load_index(backup_root: &Path) -> BackupIndex {
    let path = temp_dir(backup_root).join(INDEX_NAME);
    let Ok(text) = fs::read_to_string(&path) else {
        return BackupIndex::default();
    };
    toml::from_str(&text).unwrap_or_default()
}

pub fn save_index(backup_root: &Path, index: &BackupIndex) -> Result<(), String> {
    let dir = temp_dir(backup_root);
    fs::create_dir_all(&dir).map_err(|err| format!("Could not create {}: {err}", dir.display()))?;
    let path = dir.join(INDEX_NAME);
    let text = toml::to_string_pretty(index).map_err(|err| format!("Could not encode backup index: {err}"))?;
    let tmp = dir.join(format!("{INDEX_NAME}.tmp"));
    fs::write(&tmp, text).map_err(|err| format!("Could not write {}: {err}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|err| format!("Could not replace {}: {err}", path.display()))?;
    Ok(())
}

pub fn write_buffer(backup_root: &Path, id: &str, text: &str) -> Result<(), String> {
    let dir = temp_dir(backup_root);
    fs::create_dir_all(&dir).map_err(|err| format!("Could not create {}: {err}", dir.display()))?;
    let path = buffer_path(backup_root, id);
    fs::write(&path, text).map_err(|err| format!("Could not write {}: {err}", path.display()))
}

pub fn read_buffer(backup_root: &Path, id: &str) -> Result<String, String> {
    let path = buffer_path(backup_root, id);
    fs::read_to_string(&path).map_err(|err| format!("Could not read {}: {err}", path.display()))
}

pub fn delete_buffer(backup_root: &Path, id: &str) -> Result<(), String> {
    let path = buffer_path(backup_root, id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("Could not delete {}: {err}", path.display())),
    }
}

/// Removes `id` from the index and deletes its body file.
pub fn remove_entry(backup_root: &Path, id: &str) -> Result<(), String> {
    delete_buffer(backup_root, id)?;
    let mut index = load_index(backup_root);
    let before = index.tabs.len();
    index.tabs.retain(|entry| entry.id != id);
    if index.tabs.len() != before {
        save_index(backup_root, &index)?;
    }
    if index.tabs.is_empty() {
        let dir = temp_dir(backup_root);
        let _ = fs::remove_file(dir.join(INDEX_NAME));
        let _ = fs::remove_dir(&dir);
    }
    Ok(())
}

fn buffer_path(backup_root: &Path, id: &str) -> PathBuf {
    temp_dir(backup_root).join(format!("{id}.txt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "quip-backup-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn resolve_prefers_project_then_launch_then_home() {
        let project = PathBuf::from("/project");
        let launch = PathBuf::from("/launch");
        assert_eq!(
            resolve_backup_root(Some(&project), Some(&launch)),
            project
        );
        assert_eq!(resolve_backup_root(None, Some(&launch)), launch);
        assert_eq!(resolve_backup_root(None, None), home_dir());
    }

    #[test]
    fn index_and_buffer_round_trip_and_remove() {
        let root = sandbox();
        let id = "abc123".to_string();
        write_buffer(&root, &id, "hello unnamed").unwrap();
        let index = BackupIndex {
            tabs: vec![BackupEntry {
                id: id.clone(),
                title_hint: "Untitled".into(),
                caret: 3,
                active: true,
            }],
        };
        save_index(&root, &index).unwrap();
        assert_eq!(load_index(&root), index);
        assert_eq!(read_buffer(&root, &id).unwrap(), "hello unnamed");

        remove_entry(&root, &id).unwrap();
        assert!(load_index(&root).tabs.is_empty());
        assert!(read_buffer(&root, &id).is_err());
        assert!(!temp_dir(&root).exists() || temp_dir(&root).read_dir().unwrap().next().is_none());
        fs::remove_dir_all(&root).ok();
    }
}
