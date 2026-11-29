//! Workspace folder file scanner and collapsible sidebar file tree (`⌘B`).
//!
//! Skips hidden directories and build artifacts (`.git`, `target`, `node_modules`, `dist`, `build`),
//! caps project file listings for fast fuzzy search in the `Go to File` palette (`⌘T`),
//! and renders the hierarchical directory tree in the left sidebar.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::theme::EditorColors;
use egui::{Align2, Color32, FontId, RichText, Sense, Ui};

pub fn skip_name(name: &str) -> bool {
    name.starts_with('.')
        || name == "target"
        || name == "node_modules"
        || name == "dist"
        || name == "build"
}

pub fn list_files(root: &Path, limit: usize) -> Vec<PathBuf> {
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
            if skip_name(&name) {
                continue;
            }
            let path = entry.path();
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            children.push((path, is_dir));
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

pub fn show_tree(
    ui: &mut Ui,
    root: &Path,
    expanded: &mut HashSet<PathBuf>,
    active: Option<&Path>,
    colors: &EditorColors,
) -> Option<PathBuf> {
    expanded.insert(root.to_path_buf());
    let mut opened = None;
    ui.add_space(8.0);
    ui.add(
        egui::Label::new(
            RichText::new(root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(
                || root.display().to_string(),
            ))
            .size(12.0)
            .color(colors.muted),
        )
        .selectable(false),
    );
    ui.add_space(4.0);
    show_dir(ui, root, 0, expanded, active, colors, &mut opened);
    opened
}

fn show_dir(
    ui: &mut Ui,
    dir: &Path,
    depth: usize,
    expanded: &mut HashSet<PathBuf>,
    active: Option<&Path>,
    colors: &EditorColors,
    opened: &mut Option<PathBuf>,
) {
    if depth > 12 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<(String, PathBuf, bool)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if skip_name(&name) {
            continue;
        }
        let path = entry.path();
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        children.push((name, path, is_dir));
    }
    children.sort_by(|left, right| match (left.2, right.2) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => left.0.to_lowercase().cmp(&right.0.to_lowercase()),
    });
    let truncated = children.len() > 200;
    children.truncate(200);

    for (name, path, is_dir) in children {
        let open = is_dir && expanded.contains(&path);
        let label = if is_dir {
            if open {
                format!("▾  {name}")
            } else {
                format!("▸  {name}")
            }
        } else {
            name
        };
        let is_active = !is_dir && active == Some(path.as_path());
        let width = ui.available_width();
        let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 22.0), Sense::click());
        if is_active || response.hovered() {
            let fill = if is_active {
                colors.selection
            } else {
                colors.hover
            };
            ui.painter().rect_filled(rect, 0.0, fill);
        }
        let color = if is_dir { colors.muted } else { colors.text };
        ui.painter().text(
            rect.left_center() + egui::vec2(8.0 + depth as f32 * 12.0, 0.0),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.5),
            color,
        );
        if response.clicked() {
            if is_dir {
                if open {
                    expanded.remove(&path);
                } else {
                    expanded.insert(path.clone());
                }
            } else {
                *opened = Some(path.clone());
            }
        }
        if open {
            show_dir(ui, &path, depth + 1, expanded, active, colors, opened);
        }
    }
    if truncated {
        ui.label(RichText::new("  …").color(Color32::from_rgb(140, 140, 140)));
    }
}
