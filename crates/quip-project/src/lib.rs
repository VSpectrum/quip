//! Workspace folder model for Quip, with no GUI dependency.
//!
//! - [`FileTree`]: a lazily loaded, cached directory tree for the sidebar. Each directory is read
//!   from disk once, when it is first expanded. The visible rows are flattened into a
//!   `Vec<TreeRow>` that is rebuilt only after an expand, collapse, reveal, or refresh. Painting a
//!   frame never touches the filesystem, and the sidebar draws only the rows in view.
//! - [`list_files`]: a bounded recursive file index used by the `Go to File` palette.
//! - [`fuzzy`]: case-insensitive fuzzy scoring shared by the palettes.
//!
//! The file index skips version control folders and build output (`.git`, `target`,
//! `node_modules`, `dist`, `build`) plus Quip's unnamed-buffer folder (`.tmp-quip`).
//! Other dot-files are hidden unless `show_hidden` is set.

pub mod fuzzy;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Most entries listed for a single directory. Larger folders end in a `…` row.
pub const MAX_ENTRIES_PER_DIR: usize = 5_000;
/// Deepest nesting the tree will flatten. Guards against symlink cycles.
pub const MAX_DEPTH: usize = 32;

/// Returns `true` for names that never appear in the tree or the file index.
pub fn always_skipped(name: &str) -> bool {
    matches!(
        name,
        ".git" | ".DS_Store" | "target" | "node_modules" | "dist" | "build" | ".tmp-quip"
    )
}

/// Returns `true` if `name` is excluded from the tree and the file index.
pub fn skip_name(name: &str, show_hidden: bool) -> bool {
    always_skipped(name) || (!show_hidden && name.starts_with('.'))
}

/// Recursively lists up to `limit` files under `root`, sorted by path.
///
/// Symlinked directories are not followed, so cycles can't trap the walk.
pub fn list_files(root: &Path, limit: usize, show_hidden: bool) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<(PathBuf, bool)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if skip_name(&name, show_hidden) {
                continue;
            }
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            children.push((entry.path(), is_dir));
        }
        children.sort_by(|left, right| left.0.file_name().cmp(&right.0.file_name()));
        for (path, is_dir) in children {
            if is_dir {
                stack.push(path);
            } else if files.len() < limit {
                files.push(path);
            }
        }
        if files.len() >= limit {
            break;
        }
    }
    files.sort();
    files
}

/// One file or directory in a cached listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// What a visible sidebar row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// A file or directory.
    Entry(Arc<Entry>),
    /// A placeholder for entries past [`MAX_ENTRIES_PER_DIR`] in a large directory.
    More(usize),
}

/// A visible row in the flattened tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeRow {
    pub kind: RowKind,
    pub depth: u16,
    /// `true` for an expanded directory.
    pub open: bool,
}

impl TreeRow {
    pub fn entry(&self) -> Option<&Entry> {
        match &self.kind {
            RowKind::Entry(entry) => Some(entry),
            RowKind::More(_) => None,
        }
    }
}

struct Listing {
    entries: Vec<Arc<Entry>>,
    hidden_overflow: usize,
}

/// A lazily loaded directory tree rooted at a workspace folder.
pub struct FileTree {
    root: PathBuf,
    show_hidden: bool,
    expanded: HashSet<PathBuf>,
    listings: HashMap<PathBuf, Listing>,
    rows: Vec<TreeRow>,
    dirty: bool,
    reads: u64,
}

impl FileTree {
    pub fn new(root: impl Into<PathBuf>, show_hidden: bool) -> Self {
        let root = root.into();
        let mut expanded = HashSet::new();
        expanded.insert(root.clone());
        Self {
            root,
            show_hidden,
            expanded,
            listings: HashMap::new(),
            rows: Vec::new(),
            dirty: true,
            reads: 0,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The display name of the workspace folder.
    pub fn root_name(&self) -> String {
        self.root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.root.display().to_string())
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn set_show_hidden(&mut self, show_hidden: bool) {
        if self.show_hidden != show_hidden {
            self.show_hidden = show_hidden;
            self.refresh();
        }
    }

    /// The number of directory reads performed so far. Tests use it to check that painting
    /// frames does not touch the filesystem.
    pub fn disk_reads(&self) -> u64 {
        self.reads
    }

    pub fn is_expanded(&self, dir: &Path) -> bool {
        self.expanded.contains(dir)
    }

    pub fn expand(&mut self, dir: &Path) {
        if self.expanded.insert(dir.to_path_buf()) {
            self.dirty = true;
        }
    }

    pub fn collapse(&mut self, dir: &Path) {
        if dir != self.root && self.expanded.remove(dir) {
            self.dirty = true;
        }
    }

    pub fn toggle(&mut self, dir: &Path) {
        if self.is_expanded(dir) {
            self.collapse(dir);
        } else {
            self.expand(dir);
        }
    }

    /// Collapses every directory below the root.
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.expanded.insert(self.root.clone());
        self.dirty = true;
    }

    /// Expands every directory up to `max_dirs` directories, reading from disk as needed.
    pub fn expand_all(&mut self, max_dirs: usize) {
        let mut stack = vec![(self.root.clone(), 0usize)];
        let mut opened = 0usize;
        while let Some((dir, depth)) = stack.pop() {
            if opened >= max_dirs || depth >= MAX_DEPTH {
                break;
            }
            self.expanded.insert(dir.clone());
            opened += 1;
            self.ensure_listing(&dir);
            if let Some(listing) = self.listings.get(&dir) {
                for entry in listing.entries.iter().rev() {
                    if entry.is_dir {
                        stack.push((entry.path.clone(), depth + 1));
                    }
                }
            }
        }
        self.dirty = true;
    }

    /// Drops every cached listing. The next [`FileTree::rows`] call re-reads the expanded
    /// directories, picking up files created, renamed, or deleted outside Quip.
    pub fn refresh(&mut self) {
        self.listings.clear();
        self.dirty = true;
    }

    /// Re-reads one directory, for example after saving a new file into it.
    pub fn refresh_dir(&mut self, dir: &Path) {
        if self.listings.remove(dir).is_some() {
            self.dirty = true;
        }
    }

    /// Expands the ancestors of `path` so it is visible. Returns its row index if it is in the tree.
    pub fn reveal(&mut self, path: &Path) -> Option<usize> {
        let relative = path.strip_prefix(&self.root).ok()?;
        let mut dir = self.root.clone();
        let components: Vec<_> = relative.components().collect();
        if components.is_empty() {
            return None;
        }
        for component in &components[..components.len() - 1] {
            dir.push(component);
            if self.expanded.insert(dir.clone()) {
                self.dirty = true;
            }
        }
        self.row_index(path)
    }

    /// Returns the row index of `path`, rebuilding the rows first if needed.
    pub fn row_index(&mut self, path: &Path) -> Option<usize> {
        self.rows();
        self.rows
            .iter()
            .position(|row| row.entry().is_some_and(|entry| entry.path == path))
    }

    /// Returns `true` if the next [`FileTree::rows`] call will rebuild.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The visible rows, depth-first. Rebuilt only after the tree changes.
    pub fn rows(&mut self) -> &[TreeRow] {
        if self.dirty {
            self.rebuild();
        }
        &self.rows
    }

    fn rebuild(&mut self) {
        let mut rows = std::mem::take(&mut self.rows);
        rows.clear();
        let root = self.root.clone();
        self.push_dir(&root, 0, &mut rows);
        self.rows = rows;
        self.dirty = false;
    }

    fn push_dir(&mut self, dir: &Path, depth: usize, rows: &mut Vec<TreeRow>) {
        if depth >= MAX_DEPTH {
            return;
        }
        self.ensure_listing(dir);
        let Some(listing) = self.listings.get(dir) else {
            return;
        };
        let entries = listing.entries.clone();
        let overflow = listing.hidden_overflow;
        for entry in entries {
            let open = entry.is_dir && self.expanded.contains(&entry.path);
            let path = entry.path.clone();
            rows.push(TreeRow {
                kind: RowKind::Entry(entry),
                depth: depth as u16,
                open,
            });
            if open {
                self.push_dir(&path, depth + 1, rows);
            }
        }
        if overflow > 0 {
            rows.push(TreeRow {
                kind: RowKind::More(overflow),
                depth: depth as u16,
                open: false,
            });
        }
    }

    fn ensure_listing(&mut self, dir: &Path) {
        if self.listings.contains_key(dir) {
            return;
        }
        self.reads += 1;
        let listing = read_listing(dir, self.show_hidden);
        self.listings.insert(dir.to_path_buf(), listing);
    }
}

fn read_listing(dir: &Path, show_hidden: bool) -> Listing {
    let mut entries = Vec::new();
    if let Ok(read) = fs::read_dir(dir) {
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if skip_name(&name, show_hidden) {
                continue;
            }
            let path = entry.path();
            let is_dir = match entry.file_type() {
                Ok(kind) if kind.is_symlink() => fs::metadata(&path).map(|meta| meta.is_dir()).unwrap_or(false),
                Ok(kind) => kind.is_dir(),
                Err(_) => false,
            };
            entries.push(Entry { name, path, is_dir });
        }
    }
    entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    let hidden_overflow = entries.len().saturating_sub(MAX_ENTRIES_PER_DIR);
    entries.truncate(MAX_ENTRIES_PER_DIR);
    Listing {
        entries: entries.into_iter().map(Arc::new).collect(),
        hidden_overflow,
    }
}

/// Builds a synthetic workspace of `files` files spread across nested folders. Used by tests
/// and by `quip-bench` so both measure the same shape of tree.
///
/// The layout is `pkg_{a}/mod_{b}/file_{n}.rs` with up to 20 files per folder and 10 folders
/// per package, plus a hidden `.config` folder and a `target` folder that the tree skips.
pub fn make_fixture(root: &Path, files: usize) -> std::io::Result<()> {
    if root.exists() {
        fs::remove_dir_all(root)?;
    }
    fs::create_dir_all(root)?;
    fs::write(root.join("README.md"), "fixture\n")?;
    fs::create_dir_all(root.join(".config"))?;
    fs::write(root.join(".config/settings.toml"), "x = 1\n")?;
    fs::create_dir_all(root.join("target/debug"))?;
    fs::write(root.join("target/debug/skip.rs"), "\n")?;
    for index in 0..files {
        let folder = index / 20;
        let dir = root.join(format!("pkg_{:03}", folder / 10)).join(format!("mod_{:03}", folder % 10));
        if index % 20 == 0 {
            fs::create_dir_all(&dir)?;
        }
        fs::write(dir.join(format!("file_{index:05}.rs")), "fn main() {}\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str, files: usize) -> PathBuf {
        let root = std::env::temp_dir().join(format!("quip-project-test-{name}-{}", std::process::id()));
        make_fixture(&root, files).expect("fixture");
        root
    }

    fn names(tree: &mut FileTree) -> Vec<String> {
        tree.rows()
            .iter()
            .map(|row| match &row.kind {
                RowKind::Entry(entry) => format!("{}{}", "  ".repeat(row.depth as usize), entry.name),
                RowKind::More(count) => format!("+{count}"),
            })
            .collect()
    }

    #[test]
    fn lists_dirs_first_and_skips_hidden_and_build_output() {
        let root = fixture("order", 45);
        let mut tree = FileTree::new(&root, false);
        assert_eq!(names(&mut tree), vec!["pkg_000", "README.md"]);

        tree.set_show_hidden(true);
        assert_eq!(names(&mut tree), vec![".config", "pkg_000", "README.md"]);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn always_skips_tmp_quip_backup_folder() {
        assert!(always_skipped(".tmp-quip"));
        assert!(skip_name(".tmp-quip", true));
        assert!(skip_name(".tmp-quip", false));
    }

    #[test]
    fn expand_collapse_and_cached_rows_do_not_reread_disk() {
        let root = fixture("toggle", 45);
        let mut tree = FileTree::new(&root, false);
        tree.rows();
        let pkg = root.join("pkg_000");
        tree.toggle(&pkg);
        assert_eq!(names(&mut tree), vec!["pkg_000", "  mod_000", "  mod_001", "  mod_002", "README.md"]);
        let reads = tree.disk_reads();
        for _ in 0..100 {
            tree.rows();
        }
        assert_eq!(tree.disk_reads(), reads, "cached rows must not touch the filesystem");

        tree.toggle(&pkg);
        assert_eq!(names(&mut tree), vec!["pkg_000", "README.md"]);
        tree.toggle(&pkg);
        assert_eq!(tree.disk_reads(), reads, "re-expanding uses the cached listing");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn reveal_expands_ancestors_and_refresh_picks_up_new_files() {
        let root = fixture("reveal", 45);
        let mut tree = FileTree::new(&root, false);
        let target = root.join("pkg_000/mod_001/file_00025.rs");
        let index = tree.reveal(&target).expect("revealed");
        assert_eq!(tree.rows()[index].entry().unwrap().path, target);
        assert!(tree.is_expanded(&root.join("pkg_000/mod_001")));

        fs::write(root.join("NEW.md"), "").unwrap();
        assert!(tree.row_index(&root.join("NEW.md")).is_none());
        tree.refresh_dir(&root);
        assert!(tree.row_index(&root.join("NEW.md")).is_some());

        assert!(tree.reveal(Path::new("/definitely/not/inside")).is_none());
        tree.collapse_all();
        assert_eq!(tree.rows().len(), 3);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn expand_all_and_file_index_match_fixture() {
        let root = fixture("all", 200);
        let mut tree = FileTree::new(&root, false);
        tree.expand_all(10_000);
        let file_rows = tree
            .rows()
            .iter()
            .filter(|row| row.entry().is_some_and(|entry| !entry.is_dir))
            .count();
        assert_eq!(file_rows, 201);
        assert_eq!(list_files(&root, 10_000, false).len(), 201);
        assert_eq!(list_files(&root, 10_000, true).len(), 202);
        assert_eq!(list_files(&root, 50, false).len(), 50);
        fs::remove_dir_all(&root).ok();
    }
}
