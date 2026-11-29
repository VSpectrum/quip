//! Sidebar file tree UI (`⌘B`) backed by [`quip_project::FileTree`].
//!
//! Renders the workspace header with uniformly sized vector icon buttons (reveal active file,
//! collapse all folders, refresh file tree, close folder) and a viewport-virtualized directory
//! tree (`ScrollArea::show_rows`) so large workspaces never touch the filesystem during frame
//! rendering and only lay out visible rows.

use std::path::{Path, PathBuf};

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, Ui, Vec2,
};
use quip_project::{FileTree, RowKind};

use crate::theme::EditorColors;

const ROW_HEIGHT: f32 = 22.0;
const INDENT_WIDTH: f32 = 14.0;
/// Uniform clickable hit-box size for every header icon button in the file tree.
pub const HEADER_BUTTON_SIZE: Vec2 = Vec2::new(24.0, 24.0);
/// Uniform visual bounding box (`10x10`) for every vector icon inside [`HEADER_BUTTON_SIZE`].
const ICON_STROKE_WIDTH: f32 = 1.35;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarAction {
    None,
    OpenFile(PathBuf),
    OpenFolderDialog,
    CloseFolder,
    RevealActive,
    Refresh,
}

#[derive(Clone, Copy)]
enum HeaderIcon {
    Reveal,
    CollapseAll,
    Refresh,
    Close,
}

/// Renders the sidebar when no workspace folder is open yet.
pub fn show_empty(ui: &mut Ui, open_folder_shortcut: &str, colors: &EditorColors) -> SidebarAction {
    let mut action = SidebarAction::None;
    ui.add_space(16.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new("No folder open").size(12.5).color(colors.muted));
        ui.add_space(10.0);
        if ui.button("Open Folder…").clicked() {
            action = SidebarAction::OpenFolderDialog;
        }
        if !open_folder_shortcut.is_empty() {
            ui.add_space(6.0);
            ui.label(RichText::new(open_folder_shortcut).size(11.5).color(colors.muted));
        }
    });
    action
}

/// Renders the workspace folder header and virtualized file tree.
pub fn show_tree(
    ui: &mut Ui,
    tree: &mut FileTree,
    active: Option<&Path>,
    scroll_to_row: Option<usize>,
    colors: &EditorColors,
) -> SidebarAction {
    let mut action = SidebarAction::None;

    ui.add_space(3.0);
    ui.horizontal(|ui| {
        ui.set_min_height(HEADER_BUTTON_SIZE.y);
        ui.add_space(10.0);
        let root_title = truncate_chars(&tree.root_name(), 18);
        ui.add(
            egui::Label::new(RichText::new(root_title).size(12.0).strong().color(colors.text))
                .selectable(false),
        )
        .on_hover_text(tree.root().display().to_string());

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(6.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            if header_icon_button(ui, HeaderIcon::Close, "Close Folder", true, colors) {
                action = SidebarAction::CloseFolder;
            }
            if header_icon_button(ui, HeaderIcon::Refresh, "Refresh File Tree", true, colors) {
                tree.refresh();
                action = SidebarAction::Refresh;
            }
            if header_icon_button(
                ui,
                HeaderIcon::CollapseAll,
                "Collapse All Folders",
                true,
                colors,
            ) {
                tree.collapse_all();
            }
            let reveal_tip = if active.is_some() {
                "Reveal Active File"
            } else {
                "Reveal Active File (save file first)"
            };
            if header_icon_button(
                ui,
                HeaderIcon::Reveal,
                reveal_tip,
                active.is_some(),
                colors,
            ) {
                action = SidebarAction::RevealActive;
            }
        });
    });
    ui.add_space(3.0);

    let sep_w = ui.available_width();
    let (sep_rect, _) = ui.allocate_exact_size(Vec2::new(sep_w, 1.0), Sense::hover());
    ui.painter().rect_filled(sep_rect, 0.0, colors.border);

    let total_rows = tree.rows().len();
    if total_rows == 0 {
        ui.add_space(14.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("Folder is empty").size(12.0).color(colors.muted));
        });
        return action;
    }

    let mut toggle_dir: Option<PathBuf> = None;
    ui.spacing_mut().item_spacing.y = 0.0;

    let mut scroll = ScrollArea::vertical()
        .id_salt("quip-sidebar-tree")
        .auto_shrink([false, false]);
    if let Some(row_idx) = scroll_to_row {
        let target_y = (row_idx as f32 * ROW_HEIGHT - 88.0).max(0.0);
        scroll = scroll.vertical_scroll_offset(target_y);
    }

    let rows = tree.rows();
    scroll.show_rows(ui, ROW_HEIGHT, total_rows, |ui, row_range| {
        let width = ui.available_width().max(120.0);
        for index in row_range {
            let Some(row) = rows.get(index) else {
                continue;
            };
            let (rect, response) = ui.allocate_exact_size(Vec2::new(width, ROW_HEIGHT), Sense::click());
            let depth = row.depth as usize;

            match &row.kind {
                RowKind::Entry(entry) => {
                    let is_active = !entry.is_dir && active.is_some_and(|act| act == entry.path.as_path());
                    if is_active || response.hovered() {
                        let fill = if is_active { colors.selection } else { colors.hover };
                        ui.painter().rect_filled(rect, 0.0, fill);
                    }
                    if response.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }

                    // Subtle vertical indent guides for nested directories.
                    for guide in 0..depth {
                        let gx = rect.left() + 14.0 + guide as f32 * INDENT_WIDTH;
                        ui.painter().line_segment(
                            [Pos2::new(gx, rect.top()), Pos2::new(gx, rect.bottom())],
                            Stroke::new(1.0, colors.border.gamma_multiply(0.45)),
                        );
                    }

                    let base_x = rect.left() + 8.0 + depth as f32 * INDENT_WIDTH;
                    let icon_center = Pos2::new(base_x + 6.0, rect.center().y);
                    if entry.is_dir {
                        paint_chevron(ui.painter(), icon_center, row.open, colors.muted);
                        ui.painter().text(
                            Pos2::new(base_x + 16.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            &entry.name,
                            FontId::proportional(12.5),
                            colors.text,
                        );
                    } else {
                        ui.painter().text(
                            Pos2::new(base_x + 16.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            &entry.name,
                            FontId::proportional(12.5),
                            if is_active { colors.text } else { colors.text.gamma_multiply(0.92) },
                        );
                    }

                    if response.clicked() {
                        if entry.is_dir {
                            toggle_dir = Some(entry.path.clone());
                        } else {
                            action = SidebarAction::OpenFile(entry.path.clone());
                        }
                    }
                }
                RowKind::More(count) => {
                    let base_x = rect.left() + 8.0 + depth as f32 * INDENT_WIDTH + 16.0;
                    ui.painter().text(
                        Pos2::new(base_x, rect.center().y),
                        Align2::LEFT_CENTER,
                        format!("… {count} more"),
                        FontId::proportional(11.5),
                        colors.muted,
                    );
                }
            }
        }
    });

    if let Some(dir) = toggle_dir {
        tree.toggle(&dir);
    }

    action
}

fn header_icon_button(
    ui: &mut Ui,
    icon: HeaderIcon,
    tooltip: &str,
    enabled: bool,
    colors: &EditorColors,
) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(HEADER_BUTTON_SIZE, sense);
    let response = response.on_hover_text(tooltip);
    if enabled && response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(4), colors.hover);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let fg = if !enabled {
        colors.muted.gamma_multiply(0.45)
    } else if response.hovered() {
        colors.text
    } else {
        colors.muted
    };
    paint_header_icon(ui.painter(), rect.center(), icon, fg);
    enabled && response.clicked()
}

fn paint_header_icon(painter: &egui::Painter, c: Pos2, icon: HeaderIcon, color: Color32) {
    let stroke = Stroke::new(ICON_STROKE_WIDTH, color);
    match icon {
        HeaderIcon::Reveal => {
            painter.circle_stroke(c, 3.8, stroke);
            painter.circle_filled(c, 1.25, color);
            for (dx, dy) in [(0.0f32, -1.0f32), (0.0, 1.0), (-1.0, 0.0), (1.0, 0.0)] {
                painter.line_segment(
                    [
                        Pos2::new(c.x + dx * 3.2, c.y + dy * 3.2),
                        Pos2::new(c.x + dx * 5.0, c.y + dy * 5.0),
                    ],
                    stroke,
                );
            }
        }
        HeaderIcon::CollapseAll => {
            let box_rect = Rect::from_center_size(c, Vec2::splat(10.0));
            painter.rect_stroke(box_rect, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.line_segment(
                [Pos2::new(c.x - 2.6, c.y), Pos2::new(c.x + 2.6, c.y)],
                stroke,
            );
        }
        HeaderIcon::Refresh => {
            let r = 4.3f32;
            let start_deg = 45.0f32;
            let end_deg = 320.0f32;
            let steps = 12usize;
            let mut prev: Option<Pos2> = None;
            for step in 0..=steps {
                let t = step as f32 / steps as f32;
                let angle = (start_deg + (end_deg - start_deg) * t).to_radians();
                let pt = Pos2::new(c.x + r * angle.cos(), c.y + r * angle.sin());
                if let Some(p0) = prev {
                    painter.line_segment([p0, pt], stroke);
                }
                prev = Some(pt);
            }
            if let Some(tip) = prev {
                let end_rad = end_deg.to_radians();
                // Unit vector pointing backward along the clockwise tangent (-sin, cos), plus normal.
                let back = Vec2::new(end_rad.sin(), -end_rad.cos());
                let norm = Vec2::new(end_rad.cos(), end_rad.sin());
                let wing_a = tip + back * 2.2 + norm * 1.9;
                let wing_b = tip + back * 2.2 - norm * 1.9;
                painter.line_segment([tip, wing_a], stroke);
                painter.line_segment([tip, wing_b], stroke);
            }
        }
        HeaderIcon::Close => {
            let d = 3.8f32;
            painter.line_segment([Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)], stroke);
            painter.line_segment([Pos2::new(c.x - d, c.y + d), Pos2::new(c.x + d, c.y - d)], stroke);
        }
    }
}

fn paint_chevron(painter: &egui::Painter, c: Pos2, open: bool, color: Color32) {
    let stroke = Stroke::new(ICON_STROKE_WIDTH, color);
    if open {
        let a = Pos2::new(c.x - 3.4, c.y - 1.5);
        let tip = Pos2::new(c.x, c.y + 1.9);
        let b = Pos2::new(c.x + 3.4, c.y - 1.5);
        painter.line_segment([a, tip], stroke);
        painter.line_segment([tip, b], stroke);
    } else {
        let a = Pos2::new(c.x - 1.5, c.y - 3.4);
        let tip = Pos2::new(c.x + 1.9, c.y);
        let b = Pos2::new(c.x - 1.5, c.y + 3.4);
        painter.line_segment([a, tip], stroke);
        painter.line_segment([tip, b], stroke);
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_buttons_use_uniform_dimensions_and_render_cleanly() {
        let root = std::env::temp_dir().join(format!("quip-tree-ui-test-{}", std::process::id()));
        quip_project::make_fixture(&root, 10).expect("fixture");
        let mut tree = FileTree::new(&root, false);
        let colors = EditorColors::classic();
        let ctx = egui::Context::default();
        assert_eq!(HEADER_BUTTON_SIZE, Vec2::new(24.0, 24.0));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let action = show_tree(ui, &mut tree, Some(&root.join("README.md")), None, &colors);
            assert_eq!(action, SidebarAction::None);
        });
        out.textures_delta.clear();
        std::fs::remove_dir_all(&root).ok();
    }
}
