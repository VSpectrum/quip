//! Window chrome and overlay panels surrounding the central editor canvas:
//! - **Tab bar** ([`tabs`]): Active tab selection, dirty indicators (`●`), and close buttons.
//! - **Status bar** ([`status`]): Active language, clickable Python interpreter selector,
//!   LSP connection status, caret `Ln, Col`, line ending (`LF`/`CRLF`/`CR`), and diagnostics.
//! - **Command / File / Feature / Interpreter Palette** ([`palette`]): Fuzzy-filtered
//!   modal overlay (`⌘⇧P`, `⌘T`).
//! - **Find bar** ([`find_bar`] & [`FindState`]): Incremental substring search (`⌘F`, `⌘G`, `⌘⇧G`).
//! - **Syntax Tree inspector** ([`syntax_tree`]): Bottom collapsible panel (`⌘⇧A`) showing
//!   the Tree-sitter S-expression AST.
//! - **Unsaved changes dialog** ([`unsaved`]) & **Empty state** ([`empty_state`]).

use std::path::PathBuf;

use quip_core::{Diagnostic, Document, Severity};
use quip_syntax::SyntaxTree;
use egui::{
    Align2, Color32, CornerRadius, Frame, Id, Key, Margin, Rect, RichText, ScrollArea, Sense,
    Stroke, TextEdit, Ui, Vec2,
};

use crate::input::Command;
use crate::theme::EditorColors;
use crate::{FIND_ID, PALETTE_ID};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteMode {
    Commands,
    Files,
    Features,
    Interpreters,
}

#[derive(Clone, Debug)]
pub struct Palette {
    pub open: bool,
    pub query: String,
    pub mode: PaletteMode,
    pub index: usize,
    pub focus: bool,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            mode: PaletteMode::Commands,
            index: 0,
            focus: false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum PaletteChoice {
    Command(Command),
    Open(PathBuf),
    Python(PathBuf),
}

pub struct CommandRow {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub command: Command,
}

pub fn command_rows() -> &'static [CommandRow] {
    &[
        CommandRow { label: "Go to File", shortcut: "⌘T", command: Command::GoToFile },
        CommandRow { label: "Open File…", shortcut: "⌘O", command: Command::OpenFile },
        CommandRow { label: "Open Folder…", shortcut: "⌘⇧O", command: Command::OpenFolder },
        CommandRow { label: "New File", shortcut: "⌘N", command: Command::NewFile },
        CommandRow { label: "Save", shortcut: "⌘S", command: Command::Save },
        CommandRow { label: "Save As…", shortcut: "⌘⇧S", command: Command::SaveAs },
        CommandRow { label: "Close Tab", shortcut: "⌘W", command: Command::CloseTab },
        CommandRow { label: "Find", shortcut: "⌘F", command: Command::Find },
        CommandRow { label: "Find Next", shortcut: "⌘G", command: Command::FindNext },
        CommandRow { label: "Find Previous", shortcut: "⌘⇧G", command: Command::FindPrev },
        CommandRow { label: "Toggle Sidebar", shortcut: "⌘B", command: Command::ToggleSidebar },
        CommandRow { label: "Toggle Syntax Tree", shortcut: "⌘⇧A", command: Command::ToggleSyntax },
        CommandRow { label: "Reload Features", shortcut: "", command: Command::ReloadFeatures },
        CommandRow { label: "Restart Language Server", shortcut: "", command: Command::RestartLanguageServer },
        CommandRow { label: "Select Python Interpreter", shortcut: "", command: Command::SelectPython },
        CommandRow { label: "Show Loaded Features", shortcut: "", command: Command::ShowFeatures },
    ]
}

pub struct FeatureRow {
    pub name: String,
    pub detail: String,
}

pub struct InterpreterRow {
    pub label: String,
    pub detail: String,
    pub choice: PaletteChoice,
}

#[derive(Clone, Debug)]
pub struct FindState {
    pub open: bool,
    pub query: String,
    pub matches: Vec<usize>,
    pub index: usize,
    pub needle: usize,
    pub focus: bool,
}

impl Default for FindState {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            matches: Vec::new(),
            index: 0,
            needle: 0,
            focus: false,
        }
    }
}

impl FindState {
    pub fn recompute(&mut self, doc: &Document) {
        self.needle = self.query.chars().count();
        self.matches.clear();
        if self.needle == 0 {
            self.index = 0;
            return;
        }
        let sensitive = self.query.chars().any(|ch| ch.is_uppercase());
        let text = doc.text();
        let is_ascii_doc = text.len() == doc.len_chars();
        if self.query.is_ascii() {
            if sensitive {
                for (byte_idx, _) in text.match_indices(&self.query) {
                    let char_idx = if is_ascii_doc {
                        byte_idx
                    } else {
                        doc.byte_to_char(byte_idx)
                    };
                    self.matches.push(char_idx);
                    if self.matches.len() >= 5_000 {
                        break;
                    }
                }
            } else {
                let q = self.query.as_bytes();
                let hay = text.as_bytes();
                let mut cursor = 0usize;
                while cursor + q.len() <= hay.len() {
                    if hay[cursor..cursor + q.len()].eq_ignore_ascii_case(q)
                        && (is_ascii_doc || text.is_char_boundary(cursor))
                    {
                        let char_idx = if is_ascii_doc {
                            cursor
                        } else {
                            doc.byte_to_char(cursor)
                        };
                        self.matches.push(char_idx);
                        if self.matches.len() >= 5_000 {
                            break;
                        }
                        cursor += q.len();
                    } else {
                        cursor += 1;
                    }
                }
            }
        } else {
            let query: Vec<char> = self.query.chars().collect();
            let hay: Vec<char> = text.chars().collect();
            let mut cursor = 0;
            while cursor + query.len() <= hay.len() {
                let window = &hay[cursor..cursor + query.len()];
                let matched = window.iter().zip(&query).all(|(left, right)| {
                    if sensitive {
                        left == right
                    } else {
                        left.to_ascii_lowercase() == right.to_ascii_lowercase()
                    }
                });
                if matched {
                    self.matches.push(cursor);
                    if self.matches.len() >= 5_000 {
                        break;
                    }
                    cursor += query.len().max(1);
                } else {
                    cursor += 1;
                }
            }
        }
        if self.index >= self.matches.len() {
            self.index = 0;
        }
    }

    pub fn arm_from_caret(&mut self, caret: usize) {
        if let Some(position) = self.matches.iter().position(|start| *start >= caret) {
            self.index = position;
        } else if !self.matches.is_empty() {
            self.index = 0;
        }
    }

    pub fn jump(&mut self, doc: &mut Document, forward: bool) -> bool {
        if self.matches.is_empty() {
            return false;
        }
        if forward {
            self.index = (self.index + 1) % self.matches.len();
        } else {
            self.index = if self.index == 0 {
                self.matches.len() - 1
            } else {
                self.index - 1
            };
        }
        self.select(doc);
        true
    }

    pub fn select(&self, doc: &mut Document) {
        let Some(&start) = self.matches.get(self.index) else {
            return;
        };
        doc.place(start, false);
        doc.place(start + self.needle, true);
    }
}

pub struct TabView<'a> {
    pub title: &'a str,
    pub active: bool,
    pub dirty: bool,
}

pub fn tabs(ui: &mut Ui, views: &[TabView<'_>], colors: &EditorColors) -> TabAction {
    let mut action = TabAction::None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(8.0);
        for (index, tab) in views.iter().enumerate() {
            let name = if tab.dirty {
                format!("●  {}", tab.title)
            } else {
                tab.title.to_string()
            };
            let width = (name.chars().count() as f32 * 7.3 + 28.0).clamp(72.0, 220.0);
            let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 30.0), Sense::click());
            if tab.active {
                ui.painter().rect_filled(rect, 0.0, colors.editor_bg);
            } else if response.hovered() {
                ui.painter().rect_filled(rect, 0.0, colors.hover);
            }
            ui.painter().text(
                rect.left_center() + Vec2::new(12.0, 0.0),
                Align2::LEFT_CENTER,
                name,
                egui::FontId::proportional(12.5),
                if tab.active { colors.text } else { colors.muted },
            );
            let close = Rect::from_center_size(
                egui::pos2(rect.right() - 12.0, rect.center().y),
                Vec2::new(16.0, 16.0),
            );
            let close_response = ui.interact(close, Id::unique(("tab-close", index)), Sense::click());
            if close_response.hovered() || tab.active {
                ui.painter().text(
                    close.center(),
                    Align2::CENTER_CENTER,
                    "×",
                    egui::FontId::proportional(13.0),
                    colors.muted,
                );
            }
            if close_response.clicked() {
                action = TabAction::Close(index);
            } else if response.clicked() {
                action = TabAction::Select(index);
            }
        }
    });
    action
}

pub enum TabAction {
    None,
    Select(usize),
    Close(usize),
}

pub enum StatusAction {
    None,
    SelectInterpreter,
}

pub fn status(
    ui: &mut Ui,
    language: &str,
    interpreter: Option<&str>,
    server: &str,
    position: &str,
    ending: &str,
    diagnostic: Option<&Diagnostic>,
    note: &str,
    colors: &EditorColors,
) -> StatusAction {
    let mut action = StatusAction::None;
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(RichText::new(language).size(11.5).color(colors.text));
        if let Some(interpreter) = interpreter {
            dot(ui, colors);
            let response = ui.add(
                egui::Label::new(RichText::new(interpreter).size(11.5).color(colors.text)).sense(Sense::click()),
            );
            if response.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if response.clicked() {
                action = StatusAction::SelectInterpreter;
            }
        }
        dot(ui, colors);
        ui.label(RichText::new(server).size(11.5).color(colors.muted));
        dot(ui, colors);
        ui.label(RichText::new(position).size(11.5).color(colors.muted));
        dot(ui, colors);
        ui.label(RichText::new(ending).size(11.5).color(colors.muted));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(10.0);
            if let Some(diagnostic) = diagnostic {
                let color = severity_color(diagnostic.severity, colors);
                let text = format!("{}  {}", diagnostic.source, diagnostic.message);
                ui.label(RichText::new(truncate(&text, 120)).size(11.5).color(color));
            } else if !note.is_empty() {
                ui.label(RichText::new(truncate(note, 120)).size(11.5).color(colors.muted));
            }
        });
    });
    action
}

fn dot(ui: &mut Ui, colors: &EditorColors) {
    ui.label(RichText::new("·").size(11.5).color(colors.border));
}

pub fn syntax_tree(ui: &mut Ui, language: &str, tree: Option<&SyntaxTree>, colors: &EditorColors) {
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        let note = match tree {
            Some(tree) if tree.has_error => "has errors",
            Some(_) => "tree-sitter",
            None => "no grammar for this file",
        };
        ui.label(
            RichText::new(format!("{language}  ·  {note}"))
                .size(11.5)
                .color(colors.muted),
        );
    });
    ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
        let text = tree.map(|tree| tree.sexp.as_str()).unwrap_or("");
        ui.add(
            egui::Label::new(RichText::new(text).monospace().size(12.0).color(colors.text))
                .selectable(true),
        );
    });
}

pub fn find_bar(ui: &mut Ui, find: &mut FindState, colors: &EditorColors) -> bool {
    if !find.open {
        return false;
    }
    let mut submit = false;
    egui::Area::new(Id::unique("quip-find-panel"))
        .anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 44.0))
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            Frame::NONE
                .fill(colors.editor_bg)
                .stroke(Stroke::new(1.0, colors.border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let response = ui.add(
                            TextEdit::singleline(&mut find.query)
                                .id(Id::unique(FIND_ID))
                                .hint_text("Find")
                                .desired_width(220.0)
                                .font(egui::FontId::monospace(13.0)),
                        );
                        if find.focus {
                            response.request_focus();
                            find.focus = false;
                        }
                        if response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                            submit = true;
                        }
                        let count = if find.query.is_empty() {
                            String::new()
                        } else if find.matches.is_empty() {
                            "0".to_string()
                        } else {
                            format!("{} of {}", find.index + 1, find.matches.len())
                        };
                        if !count.is_empty() {
                            ui.label(RichText::new(count).size(11.5).color(colors.muted));
                        }
                    });
                });
        });
    submit
}

pub fn palette(
    ui: &mut Ui,
    state: &mut Palette,
    commands: &[CommandRow],
    files: &[(String, PathBuf)],
    features: &[FeatureRow],
    interpreters: &[InterpreterRow],
    colors: &EditorColors,
) -> Option<PaletteChoice> {
    if !state.open {
        return None;
    }
    let mut choice = None;
    egui::Area::new(Id::unique("quip-palette-panel"))
        .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 58.0))
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            Frame::NONE
                .fill(colors.editor_bg)
                .stroke(Stroke::new(1.0, colors.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.set_min_width(520.0);
                    let hint = match state.mode {
                        PaletteMode::Commands => "Command",
                        PaletteMode::Files => "Go to file",
                        PaletteMode::Features => "Features",
                        PaletteMode::Interpreters => "Python interpreter",
                    };
                    let previous_query = state.query.clone();
                    let response = ui.add(
                        TextEdit::singleline(&mut state.query)
                            .id(Id::unique(PALETTE_ID))
                            .hint_text(hint)
                            .desired_width(504.0)
                            .font(egui::FontId::proportional(14.0)),
                    );
                    if state.focus {
                        response.request_focus();
                        state.focus = false;
                    }
                    if state.query != previous_query {
                        state.index = 0;
                    }
                    ui.add_space(6.0);
                    let items = filtered(state, commands, files, features, interpreters);
                    if !items.is_empty() && state.index >= items.len() {
                        state.index = items.len() - 1;
                    }
                    if ui.input(|input| input.key_pressed(Key::ArrowDown)) && !items.is_empty() {
                        state.index = (state.index + 1).min(items.len() - 1);
                    }
                    if ui.input(|input| input.key_pressed(Key::ArrowUp)) {
                        state.index = state.index.saturating_sub(1);
                    }
                    let activate = response.lost_focus()
                        && ui.input(|input| input.key_pressed(Key::Enter))
                        || ui.input(|input| input.key_pressed(Key::Enter) && response.has_focus());
                    if items.is_empty() {
                        ui.add_space(8.0);
                        ui.label(RichText::new(empty_palette(state.mode)).size(12.5).color(colors.muted));
                        ui.add_space(8.0);
                    } else {
                        ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                            for (index, item) in items.iter().enumerate() {
                                let selected = index == state.index;
                                let (rect, row) = ui.allocate_exact_size(Vec2::new(504.0, 26.0), Sense::click());
                                if selected || row.hovered() {
                                    ui.painter().rect_filled(
                                        rect,
                                        4.0,
                                        if selected { colors.selection } else { colors.hover },
                                    );
                                    if row.hovered() {
                                        state.index = index;
                                    }
                                }
                                ui.painter().text(
                                    rect.left_center() + Vec2::new(8.0, 0.0),
                                    Align2::LEFT_CENTER,
                                    truncate(&item.title, 64),
                                    egui::FontId::proportional(13.0),
                                    colors.text,
                                );
                                let right = if item.shortcut.is_empty() {
                                    item.detail.clone()
                                } else {
                                    item.shortcut.clone()
                                };
                                if !right.is_empty() {
                                    ui.painter().text(
                                        rect.right_center() + Vec2::new(-8.0, 0.0),
                                        Align2::RIGHT_CENTER,
                                        truncate(&right, 42),
                                        egui::FontId::proportional(11.5),
                                        colors.muted,
                                    );
                                }
                                if row.clicked() || (activate && selected) {
                                    choice = Some(item.choice.clone());
                                }
                                if selected {
                                    ui.scroll_to_rect(rect, None);
                                }
                            }
                        });
                    }
                });
        });
    choice
}

struct Row {
    title: String,
    detail: String,
    shortcut: String,
    choice: PaletteChoice,
}

fn filtered(
    state: &Palette,
    commands: &[CommandRow],
    files: &[(String, PathBuf)],
    features: &[FeatureRow],
    interpreters: &[InterpreterRow],
) -> Vec<Row> {
    let needle = state.query.to_lowercase();
    if state.mode == PaletteMode::Files {
        if needle.is_empty() {
            return files
                .iter()
                .take(80)
                .map(|(label, path)| Row {
                    title: label.clone(),
                    detail: String::new(),
                    shortcut: String::new(),
                    choice: PaletteChoice::Open(path.clone()),
                })
                .collect();
        }
        let mut hits: Vec<(i32, usize, usize)> = Vec::new();
        for (idx, (label, _)) in files.iter().enumerate() {
            if let Some(s) = score_lower(label, &needle) {
                hits.push((s, label.len(), idx));
            }
        }
        hits.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        hits.truncate(80);
        return hits
            .into_iter()
            .map(|(_, _, idx)| {
                let (label, path) = &files[idx];
                Row {
                    title: label.clone(),
                    detail: String::new(),
                    shortcut: String::new(),
                    choice: PaletteChoice::Open(path.clone()),
                }
            })
            .collect();
    }

    let mut rows = Vec::new();
    match state.mode {
        PaletteMode::Commands => {
            for command in commands {
                if let Some(score) = score_lower(command.label, &needle) {
                    rows.push((
                        score,
                        Row {
                            title: command.label.to_string(),
                            detail: String::new(),
                            shortcut: command.shortcut.to_string(),
                            choice: PaletteChoice::Command(command.command.clone()),
                        },
                    ));
                }
            }
        }
        PaletteMode::Files => {}
        PaletteMode::Features => {
            for feature in features {
                if let Some(score) = score_lower(&feature.name, &needle) {
                    rows.push((
                        score,
                        Row {
                            title: feature.name.clone(),
                            detail: feature.detail.clone(),
                            shortcut: String::new(),
                            choice: PaletteChoice::Command(Command::ShowFeatures),
                        },
                    ));
                }
            }
        }
        PaletteMode::Interpreters => {
            for interpreter in interpreters {
                if let Some(score) = score_lower(&interpreter.label, &needle) {
                    rows.push((
                        score,
                        Row {
                            title: interpreter.label.clone(),
                            detail: interpreter.detail.clone(),
                            shortcut: String::new(),
                            choice: interpreter.choice.clone(),
                        },
                    ));
                }
            }
        }
    }
    rows.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.title.len().cmp(&right.1.title.len())));
    rows.truncate(80);
    rows.into_iter().map(|(_, row)| row).collect()
}

fn score_lower(haystack: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(10);
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let hb = haystack.as_bytes();
        let nb = needle.as_bytes();
        if nb.len() > hb.len() || !subsequence_ascii_ci(hb, nb) {
            return None;
        }
        if hb.len() == nb.len() && hb.eq_ignore_ascii_case(nb) {
            return Some(0);
        }
        if hb[..nb.len()].eq_ignore_ascii_case(nb) {
            return Some(1);
        }
        if contains_ascii_ci(hb, nb) {
            return Some(2);
        }
        return Some(3);
    }
    let hay = haystack.to_lowercase();
    if hay == needle {
        Some(0)
    } else if hay.starts_with(needle) {
        Some(1)
    } else if hay.contains(needle) {
        Some(2)
    } else if subsequence(&hay, needle) {
        Some(3)
    } else {
        None
    }
}

fn subsequence_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    let mut h_idx = 0usize;
    for &nb in needle {
        let mut found = false;
        while h_idx < haystack.len() {
            let hb = haystack[h_idx].to_ascii_lowercase();
            h_idx += 1;
            if hb == nb {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    let first = needle[0];
    let end = haystack.len() - needle.len();
    let mut i = 0usize;
    while i <= end {
        if haystack[i].to_ascii_lowercase() == first
            && haystack[i..i + needle.len()].eq_ignore_ascii_case(needle)
        {
            return true;
        }
        i += 1;
    }
    false
}

fn subsequence(haystack: &str, needle: &str) -> bool {
    let mut rest = haystack.chars();
    needle.chars().all(|ch| rest.any(|next| next == ch))
}

fn empty_palette(mode: PaletteMode) -> &'static str {
    match mode {
        PaletteMode::Commands => "No matching commands",
        PaletteMode::Files => "No matching files. Open a folder to search a project.",
        PaletteMode::Features => "No features loaded",
        PaletteMode::Interpreters => "No Python interpreters found",
    }
}

pub enum PromptAction {
    Save,
    Discard,
    Cancel,
}

pub fn unsaved(ui: &mut Ui, filename: &str, colors: &EditorColors) -> Option<PromptAction> {
    let mut action = None;
    egui::Window::new("Unsaved changes")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ui.ctx(), |ui| {
            ui.label(RichText::new(format!("{filename} has unsaved changes.")).color(colors.text));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    action = Some(PromptAction::Save);
                }
                if ui.button("Discard").clicked() {
                    action = Some(PromptAction::Discard);
                }
                if ui.button("Cancel").clicked() {
                    action = Some(PromptAction::Cancel);
                }
            });
        });
    if ui.input(|input| input.key_pressed(Key::Escape)) {
        action = Some(PromptAction::Cancel);
    }
    action
}

pub fn empty_state(ui: &mut Ui, colors: &EditorColors) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.38);
        ui.label(RichText::new("Quip").size(22.0).color(colors.text));
        ui.add_space(6.0);
        ui.label(RichText::new("Open a file, or make a new one.").size(13.0).color(colors.muted));
        ui.add_space(10.0);
        ui.label(RichText::new("⌘O  open    ⌘N  new    ⌘⇧P  commands").size(12.0).color(colors.muted));
    });
}

fn severity_color(severity: Severity, colors: &EditorColors) -> Color32 {
    match severity {
        Severity::Error => colors.error,
        Severity::Warning => colors.warning,
        Severity::Info | Severity::Hint => colors.info,
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
