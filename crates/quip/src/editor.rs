//! Central text editor canvas, viewport line layout, gutter, caret, selection,
//! diagnostic underlines, and completion popup.
//!
//! ## Performance Design
//! - **Viewport-only rendering**: Only visible lines (`first..last`) within the
//!   scroll clip rect are laid out into `egui::Galley`s each frame.
//! - **$O(\log N)$ highlight lookup**: Uses binary search (`partition_point`) over
//!   sorted [`HighlightSpan`] slices to locate spans intersecting each visible line.
//! - **Zero idle CPU**: The caret blinks for 1.5 seconds after typing or cursor movement
//!   (`now < view.solid_caret_until + 1.5`) and then stays solid without scheduling
//!   further background repaints.

use std::sync::Arc;

use quip_core::{Diagnostic, Document, Severity};
use quip_lsp::CompletionEntry;
use quip_syntax::{HighlightKind, HighlightSpan};
use egui::text::{CCursor, LayoutJob, TextFormat};
use egui::{Align2, Color32, FontId, Galley, Id, Key, Pos2, Rect, ScrollArea, Sense, Stroke, Ui, Vec2};

use crate::theme::{EditorColors, FONT_SIZE};

#[derive(Clone, Debug)]
pub struct FindHit {
    pub start: usize,
    pub end: usize,
    pub current: bool,
}

#[derive(Clone, Debug)]
pub struct ViewState {
    pub ensure_caret: bool,
    pub page_lines: usize,
    pub solid_caret_until: f64,
    pub completion_open: bool,
    pub completion_index: usize,
    pub entries: Vec<CompletionEntry>,
    pub want_completion: bool,
    pub completion_immediate: bool,
    pub pending_epoch: u64,
    pub explicit: bool,
    pub max_columns: usize,
    pub columns_revision: u64,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            ensure_caret: false,
            page_lines: 40,
            solid_caret_until: 0.0,
            completion_open: false,
            completion_index: 0,
            entries: Vec::new(),
            want_completion: false,
            completion_immediate: false,
            pending_epoch: 0,
            explicit: false,
            max_columns: 0,
            columns_revision: u64::MAX,
        }
    }
}

pub struct EditorOutput {
    pub clicked: bool,
}

pub fn apply_completion(doc: &mut Document, entry: &CompletionEntry) {
    if let Some(edit) = &entry.edit {
        let start = doc.offset_from_lsp(edit.start_line, edit.start_utf16);
        let end = doc.offset_from_lsp(edit.end_line, edit.end_utf16);
        let (start, end) = if start <= end { (start, end) } else { (end, start) };
        doc.edit(start, end, &edit.new_text);
        return;
    }
    let caret = doc.caret();
    let mut start = caret;
    while start > 0 {
        match doc.char_at(start - 1) {
            Some(ch) if ch.is_alphanumeric() || ch == '_' => start -= 1,
            _ => break,
        }
    }
    doc.edit(start, caret, &entry.insert_text);
}

pub fn show(
    ui: &mut Ui,
    tab_id: u64,
    doc: &mut Document,
    view: &mut ViewState,
    highlights: &[HighlightSpan],
    diagnostics: &[Diagnostic],
    find_hits: &[FindHit],
    colors: &EditorColors,
) -> EditorOutput {
    if view.columns_revision != doc.revision() {
        view.max_columns = doc.max_display_columns().max(1);
        view.columns_revision = doc.revision();
    }

    let font = FontId::monospace(FONT_SIZE);
    let line_h = FONT_SIZE * 1.55;
    let char_w = measure_char(ui, &font, colors.text).max(7.0);
    let line_count = doc.line_count().max(1);
    let digits = line_count.to_string().len().max(2);
    let gutter = 16.0 + digits as f32 * char_w;
    let pad = 12.0;
    let content_h = line_count as f32 * line_h + line_h;
    let content_w = (gutter + pad + view.max_columns as f32 * char_w + 48.0).max(ui.available_width());

    let mut clicked = false;
    let mut caret_screen = Pos2::ZERO;
    let scroll = ScrollArea::both()
        .id_salt(("quip-editor-scroll", tab_id))
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
        .show(ui, |ui| {
            let (_, rect) = ui.allocate_space(Vec2::new(content_w, content_h));
            let response = ui.interact(rect, Id::unique(crate::EDITOR_ID), Sense::click_and_drag());
            let viewport = ui.clip_rect();
            let text_origin_x = rect.left() + gutter + pad;
            if response.clicked() || response.dragged() || response.double_clicked() || response.triple_clicked() {
                response.request_focus();
                clicked = true;
            }

            let pointer = response.interact_pointer_pos().or_else(|| ui.input(|i| i.pointer.interact_pos()));
            let multi = response.double_clicked() || response.triple_clicked();
            if let Some(pointer) = pointer {
                if response.triple_clicked() {
                    let line = line_at(pointer.y, rect.top(), line_h, line_count);
                    doc.select_line_at(doc.line_start(line));
                    view.completion_open = false;
                } else if response.double_clicked() {
                    let offset = offset_at(ui, doc, highlights, pointer, rect.top(), text_origin_x, gutter, viewport.left(), line_h, &font, colors);
                    doc.select_word_at(offset);
                    view.completion_open = false;
                } else if (response.clicked() || response.drag_started()) && pointer.x < viewport.left() + gutter {
                    let line = line_at(pointer.y, rect.top(), line_h, line_count);
                    doc.select_line_at(doc.line_start(line));
                    view.completion_open = false;
                } else if response.clicked() || response.drag_started() {
                    let shift = ui.input(|i| i.modifiers.shift);
                    let offset = offset_at(ui, doc, highlights, pointer, rect.top(), text_origin_x, gutter, viewport.left(), line_h, &font, colors);
                    doc.place(offset, shift);
                    if !shift {
                        view.completion_open = false;
                    }
                } else if response.dragged() && !multi {
                    let offset = offset_at(ui, doc, highlights, pointer, rect.top(), text_origin_x, gutter, viewport.left(), line_h, &font, colors);
                    doc.place(offset, true);
                }
            }

            let first = ((viewport.top() - rect.top()) / line_h).floor().max(0.0) as usize;
            let last = (((viewport.bottom() - rect.top()) / line_h).ceil() as usize + 1).min(line_count);
            let (caret_line, caret_col) = doc.caret_line_col();
            view.page_lines = ((viewport.height() / line_h).floor() as usize).max(1);
            let now = ui.input(|input| input.time);
            let animating = now < view.solid_caret_until + 1.5;

            let gutter_rect = Rect::from_min_max(
                Pos2::new(viewport.left(), viewport.top()),
                Pos2::new(viewport.left() + gutter, viewport.bottom()),
            );
            ui.painter().rect_filled(gutter_rect, 0.0, colors.editor_bg);

            if caret_line < line_count {
                let y = rect.top() + caret_line as f32 * line_h;
                let highlight = Rect::from_min_max(
                    Pos2::new(viewport.left() + gutter, y),
                    Pos2::new(viewport.right(), y + line_h),
                );
                ui.painter().rect_filled(highlight, 0.0, colors.line_highlight);
            }

            let text_clip = {
                let mut clip = viewport;
                clip.min.x = viewport.left() + gutter;
                clip
            };
            let text_painter = ui.painter().with_clip_rect(text_clip);
            let (sel_start, sel_end) = doc.selection_range();

            for line in first..last {
                let y = rect.top() + line as f32 * line_h;
                let content = doc.line(line);
                let (display, map) = display_map(&content);
                let line_len = if content.is_ascii() {
                    content.len()
                } else {
                    content.chars().count()
                };
                let galley = layout_line(ui, &content, &display, &map, line_len, doc, line, highlights, &font, colors);
                let line_start = doc.line_start(line);

                if !find_hits.is_empty() {
                    paint_ranges(
                        &text_painter,
                        &galley,
                        &map,
                        y,
                        line_h,
                        text_origin_x,
                        find_hits.iter().filter_map(|hit| {
                            overlap(line_start, line_len, hit.start, hit.end).map(|(start, end)| RangeMark {
                                start,
                                end,
                                color: if hit.current { colors.find_current } else { colors.find_match },
                            })
                        }),
                    );
                }
                if doc.has_selection() {
                    if let Some((start, end)) = overlap(line_start, line_len, sel_start, sel_end) {
                        paint_range(&text_painter, &galley, &map, y, line_h, text_origin_x, start, end, colors.selection, true, sel_end > line_start + line_len);
                    }
                }

                text_painter.galley(Pos2::new(text_origin_x, y + (line_h - galley.size().y) * 0.5), galley.clone(), colors.text);

                if !diagnostics.is_empty() {
                    for mark in diagnostic_marks(&content, line_len, line, diagnostics) {
                        let x0 = x_of(&galley, source_to_display(&map, mark.start));
                        let x1 = x_of(&galley, source_to_display(&map, mark.end)).max(x0 + 4.0);
                        let color = match mark.severity {
                            Severity::Error => colors.error,
                            Severity::Warning => colors.warning,
                            Severity::Info | Severity::Hint => colors.info,
                        };
                        text_painter.hline(
                            (text_origin_x + x0)..=(text_origin_x + x1),
                            y + line_h - 3.0,
                            Stroke::new(1.0, color),
                        );
                    }
                }

                let number_color = if diagnostics.iter().any(|diag| {
                    diag.severity == Severity::Error && diag.start_line <= line as u32 && diag.end_line >= line as u32
                }) {
                    colors.error
                } else if line == caret_line {
                    colors.gutter_active
                } else {
                    colors.gutter
                };
                ui.painter().text(
                    Pos2::new(viewport.left() + gutter - 10.0, y + line_h * 0.5),
                    Align2::RIGHT_CENTER,
                    format!("{}", line + 1),
                    FontId::monospace(12.0),
                    number_color,
                );

                if line == caret_line {
                    let display_col = source_to_display(&map, caret_col.min(line_len));
                    let x = text_origin_x + x_of(&galley, display_col);
                    caret_screen = Pos2::new(x, y);
                    let focused = ui.memory(|memory| memory.has_focus(Id::unique(crate::EDITOR_ID)));
                    // Blink only for a moment after typing. Then the caret stays
                    // visible and the window stops scheduling frames.
                    let solid = now < view.solid_caret_until;
                    let blink = (now * 1.6).fract() < 0.55;
                    let visible = if animating { solid || blink } else { true };
                    if focused && visible {
                        let caret_rect = Rect::from_min_size(
                            Pos2::new(x, y + 3.0),
                            Vec2::new(1.6, line_h - 6.0),
                        );
                        text_painter.rect_filled(caret_rect, 0.0, colors.caret);
                    }
                    if view.ensure_caret {
                        ui.scroll_to_rect(
                            Rect::from_min_size(Pos2::new(x, y), Vec2::new(24.0, line_h)),
                            None,
                        );
                    }
                }
            }
            view.ensure_caret = false;

            if !response.has_focus() && ui.memory(|memory| memory.focused().is_none()) {
                response.request_focus();
            }
            if response.has_focus() && animating {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(400));
            }
        });
    let _ = scroll;

    if view.completion_open && !view.entries.is_empty() {
        show_completions(ui, doc, view, caret_screen, line_h, colors);
    }

    EditorOutput { clicked }
}

struct RangeMark {
    start: usize,
    end: usize,
    color: Color32,
}

struct DiagMark {
    start: usize,
    end: usize,
    severity: Severity,
}

fn show_completions(ui: &mut Ui, doc: &mut Document, view: &mut ViewState, caret: Pos2, line_h: f32, colors: &EditorColors) {
    let count = view.entries.len().min(8);
    let width = 420.0;
    let row_h = 22.0;
    let pos = Pos2::new(caret.x, caret.y + line_h);
    egui::Area::new(Id::unique("quip-completion"))
        .fixed_pos(pos)
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(colors.editor_bg)
                .stroke(Stroke::new(1.0, colors.border))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(4))
                .show(ui, |ui| {
                    ui.set_width(width);
                    let visible = view.entries.iter().take(40).cloned().collect::<Vec<_>>();
                    let mut accepted = None;
                    ScrollArea::vertical()
                        .max_height(count as f32 * row_h + 4.0)
                        .show(ui, |ui| {
                            for (index, entry) in visible.iter().enumerate() {
                                let selected = index == view.completion_index;
                                let (rect, response) = ui.allocate_exact_size(Vec2::new(width - 8.0, row_h), Sense::click());
                                if selected || response.hovered() {
                                    ui.painter().rect_filled(
                                        rect,
                                        3.0,
                                        if selected { colors.selection } else { colors.hover },
                                    );
                                    if response.hovered() {
                                        view.completion_index = index;
                                    }
                                }
                                let label = truncate(&entry.label, 42);
                                let detail = entry.detail.as_deref().unwrap_or("");
                                ui.painter().text(
                                    rect.left_center() + Vec2::new(8.0, 0.0),
                                    Align2::LEFT_CENTER,
                                    label,
                                    FontId::monospace(13.0),
                                    colors.text,
                                );
                                if !detail.is_empty() {
                                    ui.painter().text(
                                        rect.right_center() + Vec2::new(-8.0, 0.0),
                                        Align2::RIGHT_CENTER,
                                        truncate(detail, 28),
                                        FontId::proportional(11.0),
                                        colors.muted,
                                    );
                                }
                                if response.clicked() {
                                    accepted = Some(index);
                                }
                                if selected {
                                    ui.scroll_to_rect(rect, None);
                                }
                            }
                        });
                    if ui.input(|input| input.key_pressed(Key::Escape)) {
                        view.completion_open = false;
                        view.pending_epoch = 0;
                    }
                    if let Some(index) = accepted {
                        if let Some(entry) = view.entries.get(index).cloned() {
                            apply_completion(doc, &entry);
                            view.completion_open = false;
                            view.entries.clear();
                            view.pending_epoch = 0;
                            view.ensure_caret = true;
                        }
                    }
                });
        });
}

fn line_at(y: f32, top: f32, line_h: f32, line_count: usize) -> usize {
    let line = ((y - top) / line_h).floor().max(0.0) as usize;
    line.min(line_count.saturating_sub(1))
}

fn offset_at(
    ui: &Ui,
    doc: &Document,
    highlights: &[HighlightSpan],
    pointer: Pos2,
    content_top: f32,
    text_origin_x: f32,
    gutter: f32,
    viewport_left: f32,
    line_h: f32,
    font: &FontId,
    colors: &EditorColors,
) -> usize {
    let line_count = doc.line_count().max(1);
    let line = line_at(pointer.y, content_top, line_h, line_count);
    if pointer.x < viewport_left + gutter {
        return doc.line_start(line);
    }
    let content = doc.line(line);
    let (display, map) = display_map(&content);
    let line_len = if content.is_ascii() {
        content.len()
    } else {
        content.chars().count()
    };
    let galley = layout_line(ui, &content, &display, &map, line_len, doc, line, highlights, font, colors);
    let local_x = (pointer.x - text_origin_x).max(0.0);
    let cursor = galley.cursor_from_pos(Vec2::new(local_x, galley.size().y * 0.5));
    let source = display_to_source(&map, cursor.index.0, line_len);
    doc.line_start(line) + source
}

#[allow(clippy::too_many_arguments)]
fn layout_line(
    ui: &Ui,
    content: &str,
    display: &str,
    map: &[usize],
    line_len: usize,
    doc: &Document,
    line: usize,
    highlights: &[HighlightSpan],
    font: &FontId,
    colors: &EditorColors,
) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    job.wrap = egui::text::TextWrapping {
        max_width: f32::INFINITY,
        max_rows: 1,
        break_anywhere: false,
        overflow_character: None,
    };
    let mut sections: Vec<(usize, usize, HighlightKind)> = Vec::new();
    let line_byte = doc.line_byte(line);
    let line_byte_end = line_byte + content.len();
    let is_ascii_identity = content.is_ascii() && display.len() == content.len();
    let line_char = if is_ascii_identity { 0 } else { doc.line_start(line) };
    let first_span = highlights.partition_point(|span| span.end_byte <= line_byte);
    for span in &highlights[first_span..] {
        if span.start_byte >= line_byte_end {
            break;
        }
        let start_byte = span.start_byte.max(line_byte);
        let end_byte = span.end_byte.min(line_byte_end);
        let (start, end) = if is_ascii_identity {
            (start_byte - line_byte, end_byte - line_byte)
        } else {
            let start_char = doc.byte_to_char(start_byte).saturating_sub(line_char);
            let end_char = doc.byte_to_char(end_byte).saturating_sub(line_char);
            (
                source_to_display(map, start_char.min(line_len)),
                source_to_display(map, end_char.min(line_len)),
            )
        };
        if start < end {
            sections.push((start, end, span.kind));
        }
    }

    if display.is_empty() {
        job.append(
            " ",
            0.0,
            plain_format(font, colors.editor_bg),
        );
    } else if display.is_ascii() {
        let mut cursor = 0usize;
        for (start, end, kind) in sections {
            let start = start.max(cursor).min(display.len());
            let end = end.max(start).min(display.len());
            if start > cursor {
                job.append(&display[cursor..start], 0.0, plain_format(font, colors.text));
            }
            if end > start {
                let mut format = plain_format(font, colors.kind_color(kind));
                format.italics = kind == HighlightKind::Comment;
                job.append(&display[start..end], 0.0, format);
            }
            cursor = end;
        }
        if cursor < display.len() {
            job.append(&display[cursor..], 0.0, plain_format(font, colors.text));
        }
    } else {
        let chars: Vec<char> = display.chars().collect();
        let mut cursor = 0usize;
        for (start, end, kind) in sections {
            let start = start.max(cursor).min(chars.len());
            let end = end.max(start).min(chars.len());
            if start > cursor {
                let text: String = chars[cursor..start].iter().collect();
                job.append(&text, 0.0, plain_format(font, colors.text));
            }
            if end > start {
                let text: String = chars[start..end].iter().collect();
                let mut format = plain_format(font, colors.kind_color(kind));
                format.italics = kind == HighlightKind::Comment;
                job.append(&text, 0.0, format);
            }
            cursor = end;
        }
        if cursor < chars.len() {
            let text: String = chars[cursor..].iter().collect();
            job.append(&text, 0.0, plain_format(font, colors.text));
        }
    }
    ui.painter().layout_job(job)
}

fn plain_format(font: &FontId, color: Color32) -> TextFormat {
    TextFormat {
        font_id: font.clone(),
        color,
        ..Default::default()
    }
}

fn paint_ranges(
    painter: &egui::Painter,
    galley: &Galley,
    map: &[usize],
    y: f32,
    line_h: f32,
    text_x: f32,
    ranges: impl Iterator<Item = RangeMark>,
) {
    for range in ranges {
        paint_range(painter, galley, map, y, line_h, text_x, range.start, range.end, range.color, false, false);
    }
}

fn paint_range(
    painter: &egui::Painter,
    galley: &Galley,
    map: &[usize],
    y: f32,
    line_h: f32,
    text_x: f32,
    start: usize,
    end: usize,
    color: Color32,
    to_end_if_empty: bool,
    continues: bool,
) {
    let x0 = text_x + x_of(galley, source_to_display(map, start));
    let mut x1 = text_x + x_of(galley, source_to_display(map, end));
    if continues {
        x1 += 8.0;
    }
    if to_end_if_empty && (end == start) {
        x1 = x0 + 8.0;
    }
    if x1 <= x0 {
        return;
    }
    painter.rect_filled(Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y + line_h)), 0.0, color);
}

fn diagnostic_marks(content: &str, len: usize, line: usize, diagnostics: &[Diagnostic]) -> Vec<DiagMark> {
    let mut marks = Vec::new();
    for diag in diagnostics {
        if (diag.end_line as usize) < line || (diag.start_line as usize) > line {
            continue;
        }
        let start = if (diag.start_line as usize) < line {
            0
        } else {
            quip_core::utf16_to_char(content, diag.start_utf16).min(len)
        };
        let end = if (diag.end_line as usize) > line {
            len
        } else {
            quip_core::utf16_to_char(content, diag.end_utf16).min(len)
        };
        if end > start {
            marks.push(DiagMark {
                start,
                end,
                severity: diag.severity,
            });
        }
    }
    marks
}

fn overlap(line_start: usize, line_len: usize, start: usize, end: usize) -> Option<(usize, usize)> {
    let line_end = line_start + line_len;
    if end <= line_start || start >= line_end {
        return None;
    }
    Some((start.max(line_start) - line_start, end.min(line_end) - line_start))
}

fn display_map(line: &str) -> (String, Vec<usize>) {
    let mut display = String::with_capacity(line.len());
    let mut map = Vec::with_capacity(line.len());
    let mut source = 0usize;
    let mut column = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            let width = 4 - (column % 4);
            for _ in 0..width {
                display.push(' ');
                map.push(source);
                column += 1;
            }
        } else {
            display.push(ch);
            map.push(source);
            column += 1;
        }
        source += 1;
    }
    (display, map)
}

fn source_to_display(map: &[usize], source: usize) -> usize {
    map.partition_point(|value| *value < source)
}

fn display_to_source(map: &[usize], display: usize, source_len: usize) -> usize {
    if display >= map.len() {
        source_len
    } else {
        map[display]
    }
}

fn x_of(galley: &Galley, display_col: usize) -> f32 {
    galley.pos_from_cursor(CCursor::new(display_col)).min.x
}

fn measure_char(ui: &Ui, font: &FontId, color: Color32) -> f32 {
    let mut job = LayoutJob::default();
    job.append("0000", 0.0, plain_format(font, color));
    ui.painter().layout_job(job).size().x / 4.0
}

fn truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
