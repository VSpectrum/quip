//! Window chrome and overlay panels surrounding the central editor canvas:
//! - **Tab bar** ([`tabs`]): Active tab selection, dirty indicators (`●`), close buttons,
//!   and selectable full-path hover popups for file-backed tabs.
//! - **Status bar** ([`status`]): Active language, clickable Python interpreter selector,
//!   LSP connection status, caret `Ln, Col`, line ending (`LF`/`CRLF`/`CR`), and diagnostics.
//! - **Command / File / Feature / Interpreter Palette** ([`palette`]): Fuzzy-filtered
//!   modal overlay (`⌘⇧P`, `⌘P`) backed by [`quip_project::fuzzy`].
//! - **Find bar** ([`find_bar`] & [`FindState`]): Incremental substring search (`⌘F`, `⌘G`, `⌘⇧G`).
//! - **Syntax Tree inspector** ([`syntax_tree`]): Bottom collapsible panel (`⌘⇧A`) showing
//!   the Tree-sitter S-expression AST.
//! - **Unsaved changes dialog** ([`unsaved`]) & **Empty state** ([`empty_state`]).

use std::path::PathBuf;

use quip_core::{Diagnostic, Document, Severity};
use quip_project::fuzzy::score_lower;
use quip_syntax::SyntaxTree;
use egui::{
    Align2, Color32, CornerRadius, Frame, Id, Key, Margin, Rect, RichText, ScrollArea, Sense,
    Stroke, TextEdit, Ui, Vec2,
};

use crate::input::Command;
use crate::keymap::{Keymap, ACTIONS};
use crate::theme::EditorColors;
use crate::{FIND_ID, PALETTE_ID, TAB_PATH_ID};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteMode {
    Commands,
    Files,
    GoToLine,
    ColorProfiles,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteChoice {
    Command(Command),
    Open(PathBuf),
    GoToLine(usize),
    ColorProfile(String),
    Python(PathBuf),
}

/// Parses a `goto <line>` style query into a 1-based line number.
///
/// Accepts `goto 354`, `goto:354`, `goto #354`, `goto line 354`, `go to 354`, `go to line 354`,
/// `line 354`, `ln 354`, and `:354`. When `allow_bare` is `true` (inside `Go to Line` mode),
/// bare integers like `354` are accepted as well.
pub fn parse_goto_line(query: &str, allow_bare: bool) -> Option<usize> {
    let trimmed = query.trim().trim_start_matches('>').trim();
    if trimmed.is_empty() {
        return None;
    }
    if allow_bare {
        let candidate = trimmed.trim_start_matches('#').trim();
        if !candidate.is_empty() && candidate.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(num) = candidate.parse::<usize>() {
                return Some(num.max(1));
            }
        }
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix(':') {
        r
    } else if let Some(r) = lower.strip_prefix("goto") {
        if !r.starts_with([' ', ':', '#']) {
            return None;
        }
        let r = r.trim_start_matches([' ', ':']);
        r.strip_prefix("line").map_or(r, |after| after.trim_start_matches([' ', ':']))
    } else if let Some(r) = lower.strip_prefix("go to") {
        if !r.starts_with([' ', ':', '#']) {
            return None;
        }
        let r = r.trim_start_matches([' ', ':']);
        r.strip_prefix("line").map_or(r, |after| after.trim_start_matches([' ', ':']))
    } else if let Some(r) = lower.strip_prefix("line").or_else(|| lower.strip_prefix("ln")) {
        if !r.starts_with([' ', ':', '#']) {
            return None;
        }
        r.trim_start_matches([' ', ':'])
    } else {
        return None;
    };
    let digits = rest.trim().trim_start_matches('#').trim();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok().map(|n| n.max(1))
}

fn shortcut_summary(keymap: &Keymap, command: Command) -> String {
    let chords = keymap.chords(command);
    match chords.len() {
        0 => String::new(),
        1 => chords[0].label(),
        _ => format!("{}  ·  {}", chords[0].label(), chords[1].label()),
    }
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

const TAB_POPUP_STATE_ID: &str = "quip-tab-path-popup-state";
const TAB_POPUP_AREA_ID: &str = "quip-tab-path-popup";
const TAB_HOVER_DELAY: f64 = 0.25;

#[derive(Clone, Debug, Default, PartialEq)]
struct TabHoverState {
    candidate: Option<(usize, f64)>,
    open_tab: Option<usize>,
    open_path: String,
    popup_rect: Option<Rect>,
    suppress_until_move: bool,
}

fn reset_tab_popup_text_state(ctx: &egui::Context) {
    let text_id = Id::unique(TAB_PATH_ID);
    egui::text_edit::TextEditState::default().store(ctx, text_id);
    ctx.memory_mut(|mem| mem.surrender_focus(text_id));
}

fn clear_open_tab_popup(state: &mut TabHoverState, ctx: &egui::Context, suppress: bool) {
    let was_open = state.open_tab.is_some();
    state.open_tab = None;
    state.open_path.clear();
    state.popup_rect = None;
    state.candidate = None;
    if suppress {
        state.suppress_until_move = true;
    }
    if was_open {
        reset_tab_popup_text_state(ctx);
    }
}

/// Dismisses any open file-path hover popup on the tab bar.
/// Returns `true` if a popup was open and closed.
pub fn dismiss_tab_popup(ctx: &egui::Context) -> bool {
    let state_id = Id::unique(TAB_POPUP_STATE_ID);
    let Some(mut state) = ctx.data(|d| d.get_temp::<TabHoverState>(state_id)) else {
        return false;
    };
    let was_open = state.open_tab.is_some();
    if was_open || state.candidate.is_some() {
        clear_open_tab_popup(&mut state, ctx, was_open);
        ctx.data_mut(|d| d.insert_temp(state_id, state));
    }
    was_open
}

#[cfg(test)]
pub(crate) fn active_tab_popup_path(ctx: &egui::Context) -> Option<String> {
    let state_id = Id::unique(TAB_POPUP_STATE_ID);
    ctx.data(|d| d.get_temp::<TabHoverState>(state_id))
        .and_then(|state| state.open_tab.map(|_| state.open_path))
}

pub struct TabView<'a> {
    pub title: &'a str,
    pub path: Option<&'a str>,
    pub active: bool,
    pub dirty: bool,
}

pub fn tabs(ui: &mut Ui, views: &[TabView<'_>], new_tab_hint: &str, colors: &EditorColors) -> TabAction {
    let mut action = TabAction::None;
    let mut tab_rects = Vec::with_capacity(views.len());
    let mut hovered_tab = None;
    let mut plus_hovered = false;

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
            tab_rects.push(rect);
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
            if response.hovered() && !close_response.hovered() {
                hovered_tab = Some(index);
            }
            if close_response.clicked() {
                action = TabAction::Close(index);
            } else if response.clicked() {
                action = TabAction::Select(index);
            }
        }
        let (plus_rect, plus_resp) = ui.allocate_exact_size(Vec2::new(28.0, 30.0), Sense::click());
        plus_hovered = plus_resp.hovered();
        if plus_hovered {
            ui.painter().rect_filled(plus_rect, 0.0, colors.hover);
        }
        ui.painter().text(
            plus_rect.center(),
            Align2::CENTER_CENTER,
            "+",
            egui::FontId::proportional(15.0),
            colors.muted,
        );
        let clicked = if plus_hovered {
            let tip = if new_tab_hint.is_empty() {
                "New Tab".to_string()
            } else {
                format!("New Tab ({new_tab_hint})")
            };
            plus_resp.on_hover_text(tip).clicked()
        } else {
            plus_resp.clicked()
        };
        if clicked {
            action = TabAction::New;
        }
    });

    update_and_show_tab_popup(ui, views, &tab_rects, hovered_tab, plus_hovered, !matches!(action, TabAction::None), colors);

    action
}

fn update_and_show_tab_popup(
    ui: &Ui,
    views: &[TabView<'_>],
    tab_rects: &[Rect],
    hovered_tab: Option<usize>,
    plus_hovered: bool,
    tab_bar_clicked: bool,
    colors: &EditorColors,
) {
    let ctx = ui.ctx();
    let state_id = Id::unique(TAB_POPUP_STATE_ID);
    let prev_state = ctx.data(|d| d.get_temp::<TabHoverState>(state_id)).unwrap_or_default();
    if prev_state == TabHoverState::default()
        && hovered_tab.and_then(|idx| views.get(idx)).and_then(|v| v.path).is_none()
    {
        return;
    }

    let mut state = prev_state.clone();
    let (now, pointer_pos, pointer_moved, any_pressed) = ctx.input(|i| {
        let pos = i.pointer.hover_pos().or_else(|| i.pointer.interact_pos());
        let moved = i
            .events
            .iter()
            .any(|e| matches!(e, egui::Event::PointerMoved(_)));
        (i.time, pos, moved, i.pointer.any_pressed())
    });

    let text_id = Id::unique(TAB_PATH_ID);
    let popup_focused = ctx.memory(|m| m.has_focus(text_id));
    let popup_dragging = ui.is_being_dragged(text_id);

    if let Some(open_idx) = state.open_tab {
        match views.get(open_idx).and_then(|v| v.path) {
            Some(cur_path) if cur_path == state.open_path => {}
            Some(new_path) => {
                reset_tab_popup_text_state(ctx);
                state.open_path = new_path.to_string();
                state.popup_rect = None;
            }
            None => {
                clear_open_tab_popup(&mut state, ctx, false);
            }
        }
    }

    if state.suppress_until_move && pointer_moved {
        state.suppress_until_move = false;
    }

    if tab_bar_clicked {
        clear_open_tab_popup(&mut state, ctx, true);
    } else if state.open_tab.is_some() && any_pressed {
        let pressed_inside_popup = state
            .popup_rect
            .zip(pointer_pos)
            .is_some_and(|(rect, pos)| rect.expand(2.0).contains(pos));
        if !pressed_inside_popup {
            clear_open_tab_popup(&mut state, ctx, true);
        }
    }

    if !popup_dragging && !tab_bar_clicked {
        if plus_hovered {
            clear_open_tab_popup(&mut state, ctx, false);
        } else if let Some(h_idx) = hovered_tab {
            if let Some(path) = views.get(h_idx).and_then(|v| v.path) {
                if state.open_tab == Some(h_idx) {
                    state.candidate = None;
                } else if state.open_tab.is_some() {
                    reset_tab_popup_text_state(ctx);
                    state.open_tab = Some(h_idx);
                    state.open_path = path.to_string();
                    state.popup_rect = None;
                    state.candidate = None;
                } else if !state.suppress_until_move {
                    match state.candidate {
                        Some((c_idx, started)) if c_idx == h_idx => {
                            let elapsed = now - started;
                            if elapsed >= TAB_HOVER_DELAY {
                                reset_tab_popup_text_state(ctx);
                                state.open_tab = Some(h_idx);
                                state.open_path = path.to_string();
                                state.popup_rect = None;
                                state.candidate = None;
                            } else {
                                ctx.request_repaint_after_secs((TAB_HOVER_DELAY - elapsed) as f32);
                            }
                        }
                        _ => {
                            state.candidate = Some((h_idx, now));
                            ctx.request_repaint_after_secs(TAB_HOVER_DELAY as f32);
                        }
                    }
                }
            } else {
                clear_open_tab_popup(&mut state, ctx, false);
            }
        } else {
            state.candidate = None;
            if let Some(open_idx) = state.open_tab {
                let keep_open = popup_focused
                    || pointer_pos.is_some_and(|pos| {
                        let Some(&tab_rect) = tab_rects.get(open_idx) else {
                            return false;
                        };
                        if tab_rect.expand(2.0).contains(pos) {
                            return true;
                        }
                        match state.popup_rect {
                            None => false,
                            Some(p_rect) => {
                                if p_rect.expand(6.0).contains(pos) {
                                    return true;
                                }
                                let bridge = Rect::from_min_max(
                                    egui::pos2(
                                        tab_rect.left().min(p_rect.left()) - 2.0,
                                        tab_rect.bottom() - 2.0,
                                    ),
                                    egui::pos2(
                                        tab_rect.right().max(p_rect.right()) + 2.0,
                                        p_rect.top() + 2.0,
                                    ),
                                );
                                bridge.contains(pos)
                            }
                        }
                    });
                if !keep_open {
                    clear_open_tab_popup(&mut state, ctx, false);
                }
            }
        }
    }

    if let Some(open_idx) = state.open_tab {
        if let (Some(&tab_rect), Some(path)) = (
            tab_rects.get(open_idx),
            views.get(open_idx).and_then(|v| v.path),
        ) {
            let popup_rect = show_tab_path_popup(ui, tab_rect, path, colors);
            state.popup_rect = Some(popup_rect);
        }
    }

    if state != prev_state {
        ctx.data_mut(|d| d.insert_temp(state_id, state));
    }
}

fn show_tab_path_popup(ui: &Ui, tab_rect: Rect, path: &str, colors: &EditorColors) -> Rect {
    let ctx = ui.ctx();
    let screen = ctx.content_rect();
    let font = egui::FontId::monospace(11.5);
    let natural_w = ctx.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(path.to_string(), font.clone(), colors.text)
            .size()
            .x
    });
    let frame = Frame::NONE
        .fill(colors.editor_bg)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 6));
    let chrome_w = frame.total_margin().sum().x;
    let max_popup_w = (screen.width() - 16.0).max(120.0);
    let max_text_w = (max_popup_w - chrome_w).max(80.0);
    let padded_text_w = natural_w.ceil() + 2.0;
    let (desired_text_w, clip_text) = if padded_text_w > max_text_w {
        (max_text_w, true)
    } else {
        (padded_text_w, false)
    };
    let expected_popup_w = desired_text_w + chrome_w;
    let min_x = screen.left() + 8.0;
    let max_x = (screen.right() - expected_popup_w - 8.0).max(min_x);
    let x = tab_rect.left().clamp(min_x, max_x);
    let y = tab_rect.bottom() + 4.0;

    let text_id = Id::unique(TAB_PATH_ID);
    let area = egui::Area::new(Id::unique(TAB_POPUP_AREA_ID))
        .fixed_pos(egui::pos2(x, y))
        .order(egui::Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            ui.visuals_mut().selection.bg_fill = colors.selection;
            ui.visuals_mut().selection.stroke = Stroke::new(0.0, colors.text);
            let mut slice: &str = path;
            TextEdit::singleline(&mut slice)
                .id(text_id)
                .font(font)
                .text_color(colors.text)
                .frame(frame)
                .min_size(Vec2::ZERO)
                .desired_width(expected_popup_w)
                .clip_text(clip_text)
                .show(ui);
        });
    area.response.rect
}

pub enum TabAction {
    None,
    Select(usize),
    Close(usize),
    New,
}

pub enum StatusAction {
    None,
    SelectInterpreter,
    OpenLanguageServers,
    GoToLine,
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
        if !server.is_empty() && server != "plain text" {
            let srv_resp = ui.add(
                egui::Label::new(RichText::new(server).size(11.5).color(colors.muted))
                    .sense(Sense::click()),
            );
            if srv_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if srv_resp.clicked() {
                action = StatusAction::OpenLanguageServers;
            }
        } else {
            ui.label(RichText::new(server).size(11.5).color(colors.muted));
        }
        if !position.is_empty() {
            dot(ui, colors);
            let pos_resp = ui.add(
                egui::Label::new(RichText::new(position).size(11.5).color(colors.muted))
                    .sense(Sense::click()),
            );
            if pos_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if pos_resp.clicked() {
                action = StatusAction::GoToLine;
            }
        }
        if !ending.is_empty() {
            dot(ui, colors);
            ui.label(RichText::new(ending).size(11.5).color(colors.muted));
        }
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
    keymap: &Keymap,
    files: &[(String, PathBuf)],
    features: &[FeatureRow],
    interpreters: &[InterpreterRow],
    color_profiles: &[InterpreterRow],
    doc_lines: Option<(usize, usize)>,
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
                        PaletteMode::Commands if !files.is_empty() => {
                            "Command, file, or goto <line>".to_string()
                        }
                        PaletteMode::Commands => "Command or goto <line>".to_string(),
                        PaletteMode::Files => "Go to file".to_string(),
                        PaletteMode::GoToLine => match doc_lines {
                            Some((cur, total)) => {
                                format!("Go to line (1–{total}, currently Ln {cur})")
                            }
                            None => "Go to line".to_string(),
                        },
                        PaletteMode::ColorProfiles => "Select color profile".to_string(),
                        PaletteMode::Features => "Features".to_string(),
                        PaletteMode::Interpreters => "Python interpreter".to_string(),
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
                    let items = filtered(
                        state,
                        keymap,
                        files,
                        features,
                        interpreters,
                        color_profiles,
                        doc_lines,
                    );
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

fn goto_detail(line: usize, doc_lines: Option<(usize, usize)>) -> String {
    match doc_lines {
        Some((_, total)) if line > total => format!("end of line {total} (last line)"),
        Some((_, total)) => format!("end of line  ·  1–{total}"),
        None => "end of line".to_string(),
    }
}

fn filtered(
    state: &Palette,
    keymap: &Keymap,
    files: &[(String, PathBuf)],
    features: &[FeatureRow],
    interpreters: &[InterpreterRow],
    color_profiles: &[InterpreterRow],
    doc_lines: Option<(usize, usize)>,
) -> Vec<Row> {
    if state.mode == PaletteMode::GoToLine {
        if let Some(line) = parse_goto_line(&state.query, true) {
            return vec![Row {
                title: format!("Go to Line {line}"),
                detail: goto_detail(line, doc_lines),
                shortcut: String::new(),
                choice: PaletteChoice::GoToLine(line),
            }];
        }
        return Vec::new();
    }

    if state.mode == PaletteMode::Files {
        let needle = state.query.trim().to_lowercase();
        if let Some(line) = parse_goto_line(&needle, false) {
            return vec![Row {
                title: format!("Go to Line {line}"),
                detail: goto_detail(line, doc_lines),
                shortcut: String::new(),
                choice: PaletteChoice::GoToLine(line),
            }];
        }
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

    if state.mode == PaletteMode::Commands {
        let commands_only = state.query.trim_start().starts_with('>');
        let raw = if commands_only {
            state.query.trim_start().trim_start_matches('>').trim()
        } else {
            state.query.trim()
        };
        let needle = raw.to_lowercase();

        if needle.is_empty() {
            return ACTIONS
                .iter()
                .filter(|action| action.listed)
                .map(|action| Row {
                    title: action.label.to_string(),
                    detail: String::new(),
                    shortcut: shortcut_summary(keymap, action.command),
                    choice: PaletteChoice::Command(action.command),
                })
                .collect();
        }

        let mut out = Vec::new();
        if let Some(line) = parse_goto_line(raw, false) {
            out.push(Row {
                title: format!("Go to Line {line}"),
                detail: goto_detail(line, doc_lines),
                shortcut: String::new(),
                choice: PaletteChoice::GoToLine(line),
            });
        }

        let goto_prefix = matches!(needle.as_str(), "goto" | "go to" | "goto line" | "go to line" | ":");
        let mut cmd_rows = Vec::new();
        for action in ACTIONS.iter().filter(|action| action.listed) {
            let boosted = if goto_prefix && action.command == Command::GoToLine {
                Some(-1)
            } else {
                score_lower(action.label, &needle)
            };
            if let Some(score) = boosted {
                let detail = if goto_prefix && action.command == Command::GoToLine {
                    "Type goto <line>, e.g. goto 354".to_string()
                } else {
                    String::new()
                };
                let shortcut = if detail.is_empty() {
                    shortcut_summary(keymap, action.command)
                } else {
                    String::new()
                };
                cmd_rows.push((
                    score,
                    Row {
                        title: action.label.to_string(),
                        detail,
                        shortcut,
                        choice: PaletteChoice::Command(action.command),
                    },
                ));
            }
        }
        cmd_rows.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.title.len().cmp(&right.1.title.len())));
        out.extend(cmd_rows.into_iter().map(|(_, row)| row));

        if !commands_only && !files.is_empty() && out.len() < 80 {
            let remaining = 80 - out.len();
            let mut hits: Vec<(i32, usize, usize)> = Vec::new();
            for (idx, (label, _)) in files.iter().enumerate() {
                if let Some(s) = score_lower(label, &needle) {
                    hits.push((s, label.len(), idx));
                }
            }
            hits.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
            hits.truncate(remaining);
            for (_, _, idx) in hits {
                let (label, path) = &files[idx];
                out.push(Row {
                    title: label.clone(),
                    detail: "File".to_string(),
                    shortcut: String::new(),
                    choice: PaletteChoice::Open(path.clone()),
                });
            }
        }
        out.truncate(80);
        return out;
    }

    let needle = state.query.trim().to_lowercase();
    let mut rows = Vec::new();
    match state.mode {
        PaletteMode::Commands | PaletteMode::Files | PaletteMode::GoToLine => {}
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
        PaletteMode::ColorProfiles => {
            for profile in color_profiles {
                if let Some(score) = score_lower(&profile.label, &needle) {
                    rows.push((
                        score,
                        Row {
                            title: profile.label.clone(),
                            detail: profile.detail.clone(),
                            shortcut: String::new(),
                            choice: profile.choice.clone(),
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

fn empty_palette(mode: PaletteMode) -> &'static str {
    match mode {
        PaletteMode::Commands => "No matching commands or files",
        PaletteMode::Files => "No matching files. Open a folder to search a project.",
        PaletteMode::GoToLine => "Type a line number (e.g. 354 or goto 354) and press Enter",
        PaletteMode::ColorProfiles => "No matching color profiles",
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewWindowChoice {
    SameWorkspace,
    BlankWorkspace,
    Cancel,
}

/// Modal asking whether a new window should reuse the current workspace or start blank.
pub fn new_window(ui: &mut Ui, colors: &EditorColors) -> Option<NewWindowChoice> {
    let mut action = None;
    egui::Window::new("New Window")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ui.ctx(), |ui| {
            ui.label(
                RichText::new("Open a new window with the same workspace, or start blank.")
                    .color(colors.text),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Same Workspace").clicked() {
                    action = Some(NewWindowChoice::SameWorkspace);
                }
                if ui.button("Blank Workspace").clicked() {
                    action = Some(NewWindowChoice::BlankWorkspace);
                }
                if ui.button("Cancel").clicked() {
                    action = Some(NewWindowChoice::Cancel);
                }
            });
        });
    if ui.input(|input| input.key_pressed(Key::Escape)) {
        action = Some(NewWindowChoice::Cancel);
    }
    action
}

pub fn empty_state(ui: &mut Ui, keymap: &Keymap, colors: &EditorColors) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.38);
        ui.label(RichText::new("Quip").size(22.0).color(colors.text));
        ui.add_space(6.0);
        ui.label(RichText::new("Open a file or folder, or make a new tab.").size(13.0).color(colors.muted));
        ui.add_space(10.0);
        let mut hints = Vec::new();
        for (cmd, name) in [
            (Command::OpenFile, "open"),
            (Command::OpenFolder, "folder"),
            (Command::NewTab, "new tab"),
            (Command::NewWindow, "new window"),
            (Command::CommandPalette, "commands"),
            (Command::OpenSettings, "settings"),
        ] {
            let key = keymap.label(cmd);
            if !key.is_empty() {
                hints.push(format!("{key}  {name}"));
            }
        }
        if !hints.is_empty() {
            ui.label(RichText::new(hints.join("    ")).size(12.0).color(colors.muted));
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Chord;

    #[test]
    fn command_palette_matches_workspace_files_and_reflects_remapped_keys() {
        let mut keymap = Keymap::default();
        let files = vec![
            ("src/main.rs".to_string(), PathBuf::from("/proj/src/main.rs")),
            ("crates/lib.rs".to_string(), PathBuf::from("/proj/crates/lib.rs")),
        ];
        let mut state = Palette {
            open: true,
            query: "main.rs".to_string(),
            mode: PaletteMode::Commands,
            index: 0,
            focus: false,
        };
        let items = filtered(&state, &keymap, &files, &[], &[], &[], Some((1, 500)));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].choice, PaletteChoice::Open(PathBuf::from("/proj/src/main.rs")));
        assert_eq!(items[0].detail, "File");

        // Leading '>' restricts Command Palette strictly to commands.
        state.query = ">main.rs".to_string();
        assert!(filtered(&state, &keymap, &files, &[], &[], &[], Some((1, 500))).is_empty());

        // Remapping a shortcut updates the Command Palette display immediately.
        keymap.assign(Command::OpenSettings, Some(0), Chord::parse("cmd+shift+K").unwrap());
        state.query = "settings".to_string();
        let settings_rows = filtered(&state, &keymap, &files, &[], &[], &[], Some((1, 500)));
        assert_eq!(settings_rows[0].choice, PaletteChoice::Command(Command::OpenSettings));
        assert_eq!(settings_rows[0].shortcut, "⇧⌘K");
    }

    #[test]
    fn goto_line_parses_in_command_palette_and_goto_mode() {
        assert_eq!(parse_goto_line("goto 354", false), Some(354));
        assert_eq!(parse_goto_line("GOTO 354", false), Some(354));
        assert_eq!(parse_goto_line("goto:354", false), Some(354));
        assert_eq!(parse_goto_line("goto line 354", false), Some(354));
        assert_eq!(parse_goto_line("go to 354", false), Some(354));
        assert_eq!(parse_goto_line(":354", false), Some(354));
        assert_eq!(parse_goto_line("line 354", false), Some(354));
        assert_eq!(parse_goto_line("354", false), None);
        assert_eq!(parse_goto_line("354", true), Some(354));
        assert_eq!(parse_goto_line("goto_helper.rs", false), None);

        let keymap = Keymap::default();
        let state = Palette {
            open: true,
            query: "goto 354".to_string(),
            mode: PaletteMode::Commands,
            index: 0,
            focus: false,
        };
        let items = filtered(&state, &keymap, &[], &[], &[], &[], Some((12, 600)));
        assert_eq!(items[0].choice, PaletteChoice::GoToLine(354));
        assert_eq!(items[0].title, "Go to Line 354");
    }
}
