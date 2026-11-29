//! Central text editor canvas, viewport line layout, word wrap, notebook line separators,
//! gutter, caret, selection, diagnostic underlines, and completion popup.
//!
//! ## Performance Design
//! - **Viewport-only rendering**: Only visible lines (`first..last`) within the
//!   scroll clip rect are laid out into `egui::Galley`s each frame.
//! - **$O(\log N)$ highlight & wrap lookup**: Uses binary search (`partition_point`) over
//!   sorted [`HighlightSpan`] slices and cumulative wrapped-row prefixes (`wrap_prefix`).
//! - **Zero idle CPU**: The caret blinks for 1.5 seconds after typing or cursor movement
//!   (`now < view.solid_caret_until + 1.5`) and then stays solid without scheduling
//!   further background repaints.

use std::sync::Arc;

use egui::text::{CCursor, LayoutJob, TextFormat};
use egui::{
    Align2, Color32, FontId, Galley, Id, Key, Pos2, Rect, RichText, ScrollArea, Sense, Shape,
    Stroke, Ui, Vec2,
};
use quip_core::{Diagnostic, Document, Severity};
use quip_lsp::{CompletionEntry, HoverInfo, SignatureHelpInfo};
use quip_syntax::{HighlightKind, HighlightSpan};

use crate::theme::{EditorColors, FONT_SIZE};

#[derive(Clone, Copy, Debug)]
pub struct EditorOptions {
    pub word_wrap: bool,
    pub line_separators: bool,
    pub separator_color: Color32,
    pub auto_close_braces: bool,
    pub has_lsp: bool,
}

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
    pub filtered_indices: Vec<usize>,
    pub completion_anchor: Option<usize>,
    pub want_completion: bool,
    pub completion_immediate: bool,
    pub accept_on_arrival: bool,
    pub pending_epoch: u64,
    pub explicit: bool,
    pub resolved_raw_index: Option<usize>,
    pub want_resolve_index: Option<usize>,
    pub signature_help: Option<SignatureHelpInfo>,
    pub signature_line: Option<usize>,
    pub want_signature_help: bool,
    pub hover_info: Option<(HoverInfo, Rect)>,
    pub hover_candidate: Option<(u32, u32, Rect, f64)>,
    pub want_hover_at: Option<(u32, u32, Rect)>,
    pub hover_anchor_rect: Option<Rect>,
    pub want_definition_at: Option<(u32, u32)>,
    pub max_columns: usize,
    pub columns_revision: u64,
    pub wrap_prefix: Vec<u32>,
    pub wrap_cols: usize,
    pub wrap_revision: u64,
    pub wrap_caret_line: usize,
    pub visible_spans: Vec<(usize, f32, f32)>,
    pub last_caret_pos: Option<Pos2>,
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
            filtered_indices: Vec::new(),
            completion_anchor: None,
            want_completion: false,
            completion_immediate: false,
            accept_on_arrival: false,
            pending_epoch: 0,
            explicit: false,
            resolved_raw_index: None,
            want_resolve_index: None,
            signature_help: None,
            signature_line: None,
            want_signature_help: false,
            hover_info: None,
            hover_candidate: None,
            want_hover_at: None,
            hover_anchor_rect: None,
            want_definition_at: None,
            max_columns: 0,
            columns_revision: u64::MAX,
            wrap_prefix: Vec::new(),
            wrap_cols: 0,
            wrap_revision: u64::MAX,
            wrap_caret_line: usize::MAX,
            visible_spans: Vec::new(),
            last_caret_pos: None,
        }
    }
}

impl ViewState {
    pub fn refilter_completions(&mut self, doc: &Document) {
        if self.entries.is_empty() {
            self.filtered_indices.clear();
            self.completion_open = false;
            return;
        }
        let caret = doc.caret();
        let (start, prefix) = word_prefix_at(doc, caret);
        if let Some(anchor) = self.completion_anchor {
            if start != anchor || caret < anchor {
                self.close_completions();
                return;
            }
        }
        quip_lsp::filter_completion_indices(&self.entries, &prefix, &mut self.filtered_indices);
        self.completion_index = 0;
        self.completion_open = !self.filtered_indices.is_empty();
    }

    pub fn close_completions(&mut self) {
        self.completion_open = false;
        self.entries.clear();
        self.filtered_indices.clear();
        self.completion_anchor = None;
        self.pending_epoch = 0;
        self.want_completion = false;
        self.accept_on_arrival = false;
        self.resolved_raw_index = None;
        self.want_resolve_index = None;
    }

    fn ensure_wrap_rows(&mut self, doc: &Document, wrap_cols: usize, caret_line: usize) {
        let line_count = doc.line_count().max(1);
        if self.wrap_cols != wrap_cols || self.wrap_prefix.len() != line_count + 1 {
            doc.wrapped_line_prefix(wrap_cols, &mut self.wrap_prefix);
            self.wrap_cols = wrap_cols;
            self.wrap_revision = doc.revision();
            self.wrap_caret_line = caret_line;
            return;
        }
        if self.wrap_revision != doc.revision() {
            if caret_line == self.wrap_caret_line && caret_line < line_count {
                let old_rows = self.wrap_prefix[caret_line + 1] - self.wrap_prefix[caret_line];
                let new_rows = doc.wrapped_rows_for_line(caret_line, wrap_cols);
                if new_rows != old_rows {
                    let delta = new_rows as i64 - old_rows as i64;
                    for val in &mut self.wrap_prefix[caret_line + 1..] {
                        *val = (*val as i64 + delta).max(0) as u32;
                    }
                }
            } else {
                doc.wrapped_line_prefix(wrap_cols, &mut self.wrap_prefix);
            }
            self.wrap_revision = doc.revision();
        }
        self.wrap_caret_line = caret_line;
    }
}

pub struct EditorOutput {
    pub clicked: bool,
}

/// Returns `(start_char_offset, prefix_string)` of the identifier immediately preceding `caret`.
pub fn word_prefix_at(doc: &Document, caret: usize) -> (usize, String) {
    let mut start = caret;
    while start > 0 {
        match doc.char_at(start - 1) {
            Some(ch) if ch.is_alphanumeric() || ch == '_' => start -= 1,
            _ => break,
        }
    }
    if start == caret {
        return (caret, String::new());
    }
    let line = doc.line_of(caret);
    let line_start = doc.line_start(line);
    let start = start.max(line_start);
    let mut out = String::with_capacity(caret - start);
    for idx in start..caret {
        if let Some(ch) = doc.char_at(idx) {
            out.push(ch);
        }
    }
    (start, out)
}

/// Applies `entry` into `doc`. For callable completions (`Function` / `Method`), automatically
/// appends `()` when parentheses aren't already present and places the caret inside `(|)` when
/// the function takes parameters (returning `true` so signature help can open immediately).
pub fn apply_completion(doc: &mut Document, entry: &CompletionEntry, auto_close_braces: bool) -> bool {
    let (start, end, base_text) = if let Some(edit) = &entry.edit {
        let s = doc.offset_from_lsp(edit.start_line, edit.start_utf16);
        let e = doc.offset_from_lsp(edit.end_line, edit.end_utf16);
        let (s, e) = if s <= e { (s, e) } else { (e, s) };
        (s, e, edit.new_text.as_str())
    } else {
        let caret = doc.caret();
        let (s, _) = word_prefix_at(doc, caret);
        (s, caret, entry.insert_text.as_str())
    };

    let next_char = doc.char_at(end);
    let add_parens =
        entry.kind.is_callable() && !base_text.contains('(') && next_char != Some('(');

    if add_parens {
        let with_parens = format!("{base_text}()");
        doc.edit(start, end, &with_parens);
        let zero_arg = entry.label.ends_with("()")
            || entry
                .detail
                .as_deref()
                .is_some_and(|d| d.trim_end().ends_with("()"));
        if auto_close_braces && !zero_arg {
            let inside = doc.caret().saturating_sub(1);
            doc.place(inside, false);
            return true;
        }
        return false;
    }

    doc.edit(start, end, base_text);
    false
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    tab_id: u64,
    doc: &mut Document,
    view: &mut ViewState,
    highlights: &[HighlightSpan],
    diagnostics: &[Diagnostic],
    find_hits: &[FindHit],
    options: EditorOptions,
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
    let avail_w = ui.available_width();
    let caret_line = doc.line_of(doc.caret());

    let (wrap_width, content_w, content_h) = if options.word_wrap {
        let wrap_w = (avail_w - gutter - pad - 16.0).max(64.0);
        let wrap_cols = (wrap_w / char_w).floor().max(8.0) as usize;
        view.ensure_wrap_rows(doc, wrap_cols, caret_line);
        let total_rows = view
            .wrap_prefix
            .last()
            .copied()
            .unwrap_or(line_count as u32)
            .max(1) as usize;
        (wrap_w, avail_w, total_rows as f32 * line_h + line_h)
    } else {
        let h = line_count as f32 * line_h + line_h;
        let w = (gutter + pad + view.max_columns as f32 * char_w + 48.0).max(avail_w);
        (f32::INFINITY, w, h)
    };

    let mut clicked = false;
    let mut caret_screen = Pos2::ZERO;
    let scroll_area = if options.word_wrap {
        ScrollArea::vertical()
    } else {
        ScrollArea::both()
    };
    let scroll = scroll_area
        .id_salt(("quip-editor-scroll", tab_id, options.word_wrap))
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
        .show(ui, |ui| {
            let alloc_h = content_h.max(ui.available_height());
            let (_, rect) = ui.allocate_space(Vec2::new(content_w, alloc_h));
            let editor_id = Id::unique(crate::EDITOR_ID);
            let response = ui.interact(rect, editor_id, Sense::click_and_drag());
            let viewport = ui.clip_rect();
            let text_origin_x = rect.left() + gutter + pad;
            let now = ui.input(|input| input.time);

            let primary_pressed =
                response.hovered() && ui.input(|i| i.pointer.primary_pressed());
            let primary_clicked = response.clicked_by(egui::PointerButton::Primary);
            let primary_dragged = response.dragged_by(egui::PointerButton::Primary);
            let multi = response.double_clicked() || response.triple_clicked();

            if primary_pressed || primary_clicked || primary_dragged || multi {
                if !response.has_focus() {
                    response.request_focus();
                }
                view.solid_caret_until = now + 0.6;
                clicked = true;
            } else if !response.has_focus() && ui.memory(|memory| memory.focused().is_none()) {
                response.request_focus();
            }

            let over_text = ui
                .input(|i| i.pointer.hover_pos().or_else(|| i.pointer.interact_pos()))
                .is_none_or(|pos| pos.x >= viewport.left() + gutter);
            if (response.hovered() && over_text) || primary_dragged {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                ui.output_mut(|o| o.mutable_text_under_cursor = true);
            }

            if primary_pressed || primary_dragged || multi {
                if let Some(pointer) = response.interact_pointer_pos() {
                    if response.triple_clicked() {
                        let (line, _) = line_at_pointer(pointer.y, rect.top(), line_h, line_count, options.word_wrap, view);
                        doc.select_line_at(doc.line_start(line));
                        view.completion_open = false;
                    } else if response.double_clicked() {
                        let offset = offset_at(ui, doc, view, highlights, pointer, rect.top(), text_origin_x, gutter, viewport.left(), line_h, wrap_width, options.word_wrap, &font, colors);
                        doc.select_word_at(offset);
                        view.completion_open = false;
                    } else if primary_pressed && pointer.x < viewport.left() + gutter {
                        let (line, _) = line_at_pointer(pointer.y, rect.top(), line_h, line_count, options.word_wrap, view);
                        doc.select_line_at(doc.line_start(line));
                        view.completion_open = false;
                    } else if primary_pressed {
                        let (cmd_click, shift_click) = ui.input(|i| {
                            let btn_cmd = i.events.iter().any(|e| {
                                matches!(
                                    e,
                                    egui::Event::PointerButton {
                                        button: egui::PointerButton::Primary,
                                        pressed: true,
                                        modifiers,
                                        ..
                                    } if modifiers.command
                                )
                            });
                            (i.modifiers.command || btn_cmd, i.modifiers.shift)
                        });
                        let offset = offset_at(ui, doc, view, highlights, pointer, rect.top(), text_origin_x, gutter, viewport.left(), line_h, wrap_width, options.word_wrap, &font, colors);
                        if cmd_click && options.has_lsp {
                            doc.place(offset, false);
                            view.close_completions();
                            view.hover_info = None;
                            view.hover_candidate = None;
                            view.want_definition_at = Some(doc.lsp_position(offset));
                        } else {
                            doc.place(offset, shift_click);
                            view.hover_info = None;
                            view.hover_candidate = None;
                            if !shift_click {
                                view.close_completions();
                            }
                        }
                    } else if primary_dragged && !multi {
                        let offset = offset_at(ui, doc, view, highlights, pointer, rect.top(), text_origin_x, gutter, viewport.left(), line_h, wrap_width, options.word_wrap, &font, colors);
                        doc.place(offset, true);
                    }
                }
            }

            let (caret_line, caret_col) = doc.caret_line_col();
            let (first, last, mut y_cursor) = if options.word_wrap && view.wrap_prefix.len() == line_count + 1 {
                let top_row = ((viewport.top() - rect.top()) / line_h).floor().max(0.0) as u32;
                let bot_row = ((viewport.bottom() - rect.top()) / line_h).ceil().max(0.0) as u32 + 2;
                let f = view
                    .wrap_prefix
                    .partition_point(|&r| r <= top_row)
                    .saturating_sub(1)
                    .min(line_count.saturating_sub(1));
                let l = (view.wrap_prefix.partition_point(|&r| r < bot_row) + 1).min(line_count);
                let start_y = rect.top() + view.wrap_prefix[f] as f32 * line_h;
                (f, l.max(f + 1).min(line_count), start_y)
            } else {
                let f = ((viewport.top() - rect.top()) / line_h).floor().max(0.0) as usize;
                let l = (((viewport.bottom() - rect.top()) / line_h).ceil() as usize + 1).min(line_count);
                (f, l, rect.top() + f as f32 * line_h)
            };

            view.page_lines = ((viewport.height() / line_h).floor() as usize).max(1);
            let animating = now < view.solid_caret_until + 1.5;
            view.last_caret_pos = None;
            let mut caret_ensured = false;

            let gutter_rect = Rect::from_min_max(
                Pos2::new(viewport.left(), viewport.top()),
                Pos2::new(viewport.left() + gutter, viewport.bottom()),
            );
            ui.painter().rect_filled(gutter_rect, 0.0, colors.editor_bg);

            let text_clip = {
                let mut clip = viewport;
                clip.min.x = viewport.left() + gutter;
                clip
            };
            let text_painter = ui.painter().with_clip_rect(text_clip);
            let (sel_start, sel_end) = doc.selection_range();

            view.visible_spans.clear();
            let mut separator_ys: Vec<f32> = Vec::new();
            let dash_x0 = text_clip.min.x;
            let dash_x1 = text_clip.max.x;

            for line in first..last {
                if y_cursor > viewport.bottom() + line_h {
                    break;
                }
                let y = y_cursor;
                let content = doc.line(line);
                let (display, map) = display_map(&content);
                let line_len = if content.is_ascii() {
                    content.len()
                } else {
                    content.chars().count()
                };
                let galley = layout_line(
                    ui,
                    &content,
                    &display,
                    &map,
                    line_len,
                    doc,
                    line,
                    highlights,
                    &font,
                    wrap_width,
                    line_h,
                    colors,
                );
                let rows_count = if options.word_wrap {
                    galley.rows.len().max(1)
                } else {
                    1
                };
                let this_line_h = rows_count as f32 * line_h;
                let rel_top = y - rect.top();
                view.visible_spans.push((line, rel_top, rel_top + this_line_h));
                y_cursor += this_line_h;

                if line == caret_line {
                    let highlight = Rect::from_min_max(
                        Pos2::new(viewport.left() + gutter, y),
                        Pos2::new(viewport.right(), y + this_line_h),
                    );
                    ui.painter().rect_filled(highlight, 0.0, colors.line_highlight);
                }

                if options.line_separators && dash_x1 > dash_x0 {
                    // Collect the bottom edge of each logical line (after all wrapped sub-rows)
                    // so all notebook dashes render in a single batched Mesh.
                    separator_ys.push(y + this_line_h - 0.5);
                }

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
                        paint_range(
                            &text_painter,
                            &galley,
                            &map,
                            y,
                            line_h,
                            text_origin_x,
                            start,
                            end,
                            colors.selection,
                            true,
                            sel_end > line_start + line_len,
                        );
                    }
                }

                let galley_y = if options.word_wrap {
                    y
                } else {
                    y + (line_h - galley.size().y) * 0.5
                };
                text_painter.galley(Pos2::new(text_origin_x, galley_y), galley.clone(), colors.text);

                if !diagnostics.is_empty() {
                    for mark in diagnostic_marks(&content, line_len, line, diagnostics) {
                        let color = match mark.severity {
                            Severity::Error => colors.error,
                            Severity::Warning => colors.warning,
                            Severity::Info | Severity::Hint => colors.info,
                        };
                        paint_underline(
                            &text_painter,
                            &galley,
                            &map,
                            y,
                            line_h,
                            text_origin_x,
                            mark.start,
                            mark.end,
                            color,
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
                    let cursor_rect = galley.pos_from_cursor(CCursor::new(display_col));
                    let x = text_origin_x + cursor_rect.min.x;
                    let sub_row = if options.word_wrap && rows_count > 1 {
                        ((cursor_rect.center().y / line_h).floor().max(0.0) as usize)
                            .min(rows_count - 1)
                    } else {
                        0
                    };
                    let caret_y = y + sub_row as f32 * line_h;
                    caret_screen = Pos2::new(x, caret_y);
                    let focused = ui.memory(|memory| memory.has_focus(editor_id));
                    let solid = now < view.solid_caret_until;
                    let blink = (now * 1.6).fract() < 0.55;
                    let visible = if animating { solid || blink } else { true };
                    if focused && visible {
                        let caret_rect = Rect::from_min_size(
                            Pos2::new(x, caret_y + 3.0),
                            Vec2::new(1.6, line_h - 6.0),
                        );
                        text_painter.rect_filled(caret_rect, 0.0, colors.caret);
                        view.last_caret_pos = Some(caret_screen);
                    }
                    if view.ensure_caret {
                        ui.scroll_to_rect(
                            Rect::from_min_size(Pos2::new(x, caret_y), Vec2::new(24.0, line_h)),
                            None,
                        );
                        caret_ensured = true;
                    }
                }
            }

            if let Some(mesh_shape) =
                build_dashed_separators_mesh(&separator_ys, dash_x0, dash_x1, options.separator_color)
            {
                text_painter.add(mesh_shape);
            }

            if options.has_lsp && response.hovered() && over_text && !primary_dragged {
                let cmd_held = ui.input(|i| {
                    i.modifiers.command
                        || i.events.iter().any(|e| {
                            matches!(
                                e,
                                egui::Event::Key {
                                    key: egui::Key::SuperLeft | egui::Key::SuperRight,
                                    pressed: true,
                                    ..
                                }
                            )
                        })
                });
                let pointer_moved = ui.input(|i| {
                    i.events
                        .iter()
                        .any(|e| matches!(e, egui::Event::PointerMoved(_)))
                });
                let timer_due = view
                    .hover_candidate
                    .is_some_and(|(_, _, _, started)| now >= started + 0.24);

                if cmd_held || pointer_moved || timer_due {
                    let token = ui.input(|i| i.pointer.hover_pos()).and_then(|hover_pos| {
                        hovered_token(
                            ui,
                            doc,
                            view,
                            highlights,
                            hover_pos,
                            rect.top(),
                            text_origin_x,
                            line_h,
                            wrap_width,
                            options.word_wrap,
                            &font,
                            colors,
                        )
                    });
                    if cmd_held {
                        if let Some((_, _, token_rect)) = token {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            text_painter.hline(
                                token_rect.left()..=token_rect.right(),
                                token_rect.bottom() - 2.0,
                                Stroke::new(1.0, colors.function),
                            );
                        }
                    }
                    if pointer_moved {
                        match token {
                            Some((l, c, token_rect)) => {
                                let same_hover = view.hover_info.as_ref().is_some_and(|(_, r)| {
                                    (r.center() - token_rect.center()).length_sq() < 4.0
                                });
                                if !same_hover {
                                    view.hover_info = None;
                                    if !view.completion_open {
                                        view.hover_candidate = Some((l, c, token_rect, now));
                                        ui.ctx().request_repaint_after(
                                            std::time::Duration::from_millis(250),
                                        );
                                    }
                                }
                            }
                            None => {
                                view.hover_candidate = None;
                                view.hover_info = None;
                            }
                        }
                    } else if timer_due {
                        if let Some((l, c, cand_rect, _)) = view.hover_candidate.take() {
                            let still_on = token.is_some_and(|(_, _, cur_rect)| {
                                (cur_rect.center() - cand_rect.center()).length_sq() < 4.0
                            });
                            if still_on && !view.completion_open {
                                view.want_hover_at = Some((l, c, cand_rect));
                            }
                        }
                    }
                }
            }

            if view.ensure_caret && !caret_ensured && caret_line < line_count {
                let base_y = if options.word_wrap && caret_line < view.wrap_prefix.len() {
                    rect.top() + view.wrap_prefix[caret_line] as f32 * line_h
                } else {
                    rect.top() + caret_line as f32 * line_h
                };
                let content = doc.line(caret_line);
                let (display, map) = display_map(&content);
                let line_len = if content.is_ascii() {
                    content.len()
                } else {
                    content.chars().count()
                };
                let galley = layout_line(
                    ui,
                    &content,
                    &display,
                    &map,
                    line_len,
                    doc,
                    caret_line,
                    highlights,
                    &font,
                    wrap_width,
                    line_h,
                    colors,
                );
                let display_col = source_to_display(&map, caret_col.min(line_len));
                let cursor_rect = galley.pos_from_cursor(CCursor::new(display_col));
                let x = text_origin_x + cursor_rect.min.x;
                let sub_y = if options.word_wrap {
                    (cursor_rect.center().y / line_h).floor().max(0.0) * line_h
                } else {
                    0.0
                };
                ui.scroll_to_rect(
                    Rect::from_min_size(Pos2::new(x, base_y + sub_y), Vec2::new(24.0, line_h)),
                    Some(egui::Align::Center),
                );
            }
            view.ensure_caret = false;

            let has_focus = ui.memory(|memory| memory.has_focus(editor_id));
            if has_focus {
                ui.memory_mut(|memory| {
                    memory.set_focus_lock_filter(
                        editor_id,
                        egui::EventFilter {
                            tab: true,
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            escape: true,
                        },
                    );
                });
            }
            if has_focus && animating {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(400));
            }
        });
    let _ = scroll;

    if view.completion_open && !view.filtered_indices.is_empty() {
        show_completions(ui, doc, view, caret_screen, line_h, options.auto_close_braces, colors);
    }
    if let Some(sig) = view.signature_help.clone() {
        show_signature_help(ui, &sig, caret_screen, line_h, colors);
    } else if !view.completion_open {
        if let Some((hover, anchor_rect)) = view.hover_info.clone() {
            show_hover_popup(ui, &hover, anchor_rect, colors);
        }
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

fn show_completions(
    ui: &mut Ui,
    doc: &mut Document,
    view: &mut ViewState,
    caret: Pos2,
    line_h: f32,
    auto_close_braces: bool,
    colors: &EditorColors,
) {
    let total = view.filtered_indices.len();
    if total == 0 {
        return;
    }
    let visible_rows = total.min(8);
    let width = 400.0;
    let row_h = 22.0;
    let screen = ui.ctx().content_rect();
    let popup_h = visible_rows as f32 * row_h + 12.0;
    let popup_y = if caret.y + line_h + popup_h > screen.bottom() - 28.0 && caret.y > popup_h + 36.0
    {
        caret.y - popup_h
    } else {
        caret.y + line_h
    };
    let popup_x = caret.x.clamp(screen.left() + 8.0, (screen.right() - width - 8.0).max(8.0));
    let pos = Pos2::new(popup_x, popup_y);

    let sel = view.completion_index.min(total - 1);
    view.completion_index = sel;
    let selected_raw = view.filtered_indices[sel];

    // Lazily request `completionItem/resolve` when the highlighted entry lacks documentation.
    if let Some(entry) = view.entries.get(selected_raw) {
        if entry.documentation.is_none()
            && entry.raw_resolve.is_some()
            && view.resolved_raw_index != Some(selected_raw)
        {
            view.resolved_raw_index = Some(selected_raw);
            view.want_resolve_index = Some(selected_raw);
        }
    }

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
                    let mut accepted = None;
                    ScrollArea::vertical()
                        .id_salt("quip-completion-scroll")
                        .max_height(visible_rows as f32 * row_h + 4.0)
                        .show_rows(ui, row_h, total, |ui, row_range| {
                            for index in row_range {
                                let Some(&raw_idx) = view.filtered_indices.get(index) else {
                                    continue;
                                };
                                let Some(entry) = view.entries.get(raw_idx) else {
                                    continue;
                                };
                                let selected = index == view.completion_index;
                                let (rect, response) = ui.allocate_exact_size(
                                    Vec2::new(width - 8.0, row_h),
                                    Sense::click(),
                                );
                                if selected || response.hovered() {
                                    ui.painter().rect_filled(
                                        rect,
                                        3.0,
                                        if selected { colors.selection } else { colors.hover },
                                    );
                                }
                                let badge = entry.kind.badge();
                                let label_x = if badge.is_empty() {
                                    rect.left() + 8.0
                                } else {
                                    ui.painter().text(
                                        Pos2::new(rect.left() + 8.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        badge,
                                        FontId::monospace(10.0),
                                        colors.keyword,
                                    );
                                    rect.left() + 44.0
                                };
                                let label = truncate(&entry.label, 36);
                                let detail = entry.detail.as_deref().unwrap_or("");
                                ui.painter().text(
                                    Pos2::new(label_x, rect.center().y),
                                    Align2::LEFT_CENTER,
                                    label,
                                    FontId::monospace(13.0),
                                    colors.text,
                                );
                                if !detail.is_empty() {
                                    ui.painter().text(
                                        rect.right_center() + Vec2::new(-8.0, 0.0),
                                        Align2::RIGHT_CENTER,
                                        truncate(detail, 22),
                                        FontId::proportional(11.0),
                                        colors.muted,
                                    );
                                }
                                if response.clicked() {
                                    accepted = Some(raw_idx);
                                }
                            }
                        });
                    if ui.input(|input| input.key_pressed(Key::Escape)) {
                        view.close_completions();
                    }
                    if let Some(raw_idx) = accepted {
                        if let Some(entry) = view.entries.get(raw_idx).cloned() {
                            let inside_call = apply_completion(doc, &entry, auto_close_braces);
                            view.close_completions();
                            if inside_call {
                                view.want_signature_help = true;
                                view.signature_line = Some(doc.line_of(doc.caret()));
                            }
                            view.ensure_caret = true;
                        }
                    }
                });
        });

    // Companion documentation card for the currently highlighted completion entry.
    if let Some(entry) = view.entries.get(selected_raw) {
        let has_docs = entry
            .documentation
            .as_deref()
            .is_some_and(|d| !d.is_empty());
        let has_sig = entry.label.contains('(') || entry.detail.is_some();
        if has_docs || has_sig {
            let doc_w = 340.0;
            let right_x = pos.x + width + 10.0;
            let doc_pos = if right_x + doc_w <= screen.right() - 6.0 {
                Pos2::new(right_x, pos.y)
            } else if pos.x - doc_w - 6.0 >= screen.left() + 6.0 {
                Pos2::new(pos.x - doc_w - 6.0, pos.y)
            } else {
                Pos2::new(pos.x, pos.y + popup_h + 4.0)
            };
            egui::Area::new(Id::unique("quip-completion-docs"))
                .fixed_pos(doc_pos)
                .order(egui::Order::Foreground)
                .interactable(false)
                .show(ui.ctx(), |ui| {
                    egui::Frame::NONE
                        .fill(colors.editor_bg)
                        .stroke(Stroke::new(1.0, colors.border))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_max_width(doc_w);
                            ui.label(
                                RichText::new(&entry.label)
                                    .font(FontId::monospace(11.5))
                                    .color(colors.function),
                            );
                            if let Some(detail) = entry.detail.as_deref() {
                                if detail != entry.label {
                                    ui.label(
                                        RichText::new(detail)
                                            .size(11.0)
                                            .color(colors.muted),
                                    );
                                }
                            }
                            if let Some(docs) = entry.documentation.as_deref() {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(truncate_lines(docs, 10, 480))
                                        .size(11.5)
                                        .color(colors.text),
                                );
                            }
                        });
                });
        }
    }
}

fn show_signature_help(
    ui: &mut Ui,
    sig: &SignatureHelpInfo,
    caret: Pos2,
    line_h: f32,
    colors: &EditorColors,
) {
    let screen = ui.ctx().content_rect();
    let max_w = 460.0;
    let x = caret.x.clamp(screen.left() + 8.0, (screen.right() - max_w - 8.0).max(8.0));
    let place_above = caret.y > 96.0;
    let y = if place_above {
        (caret.y - 6.0).max(screen.top() + 38.0)
    } else {
        caret.y + line_h + 4.0
    };
    let anchor = if place_above {
        Align2::LEFT_BOTTOM
    } else {
        Align2::LEFT_TOP
    };
    egui::Area::new(Id::unique("quip-signature-help"))
        .pivot(anchor)
        .fixed_pos(Pos2::new(x, y))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(colors.editor_bg)
                .stroke(Stroke::new(1.0, colors.border))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_max_width(max_w);
                    ui.label(
                        RichText::new(&sig.label)
                            .font(FontId::monospace(11.5))
                            .color(colors.function),
                    );
                    if let Some(active) = sig.active_parameter.and_then(|i| sig.parameters.get(i)) {
                        ui.label(
                            RichText::new(format!("Parameter: {active}"))
                                .font(FontId::monospace(11.0))
                                .color(colors.keyword),
                        );
                    }
                    if let Some(docs) = sig.documentation.as_deref() {
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(truncate_lines(docs, 5, 280))
                                .size(11.0)
                                .color(colors.muted),
                        );
                    }
                });
        });
}

fn show_hover_popup(ui: &mut Ui, hover: &HoverInfo, anchor_rect: Rect, colors: &EditorColors) {
    let screen = ui.ctx().content_rect();
    let max_w = 480.0;
    let x = anchor_rect
        .left()
        .clamp(screen.left() + 8.0, (screen.right() - max_w - 8.0).max(8.0));
    let place_above = anchor_rect.top() > 130.0;
    let (pivot, y) = if place_above {
        (Align2::LEFT_BOTTOM, anchor_rect.top() - 4.0)
    } else {
        (Align2::LEFT_TOP, anchor_rect.bottom() + 4.0)
    };
    egui::Area::new(Id::unique("quip-hover-popup"))
        .pivot(pivot)
        .fixed_pos(Pos2::new(x, y))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(colors.editor_bg)
                .stroke(Stroke::new(1.0, colors.border))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_max_width(max_w);
                    let mut lines = hover.contents.lines();
                    if let Some(first) = lines.next() {
                        ui.label(
                            RichText::new(first)
                                .font(FontId::monospace(11.5))
                                .color(colors.function),
                        );
                    }
                    let rest: String = lines.collect::<Vec<_>>().join("\n");
                    let rest = rest.trim();
                    if !rest.is_empty() {
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new(truncate_lines(rest, 12, 600))
                                .size(11.5)
                                .color(colors.text),
                        );
                    }
                });
        });
}

fn truncate_lines(text: &str, max_lines: usize, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, line) in text.lines().enumerate() {
        if idx >= max_lines || out.chars().count() >= max_chars {
            out.push('…');
            break;
        }
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    if out.chars().count() > max_chars {
        truncate(&out, max_chars)
    } else {
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn hovered_token(
    ui: &Ui,
    doc: &Document,
    view: &ViewState,
    highlights: &[HighlightSpan],
    pointer: Pos2,
    content_top: f32,
    text_origin_x: f32,
    line_h: f32,
    wrap_width: f32,
    word_wrap: bool,
    font: &FontId,
    colors: &EditorColors,
) -> Option<(u32, u32, Rect)> {
    let line_count = doc.line_count().max(1);
    let rel_y = pointer.y - content_top;
    if rel_y < 0.0 || (!word_wrap && rel_y >= line_count as f32 * line_h) {
        return None;
    }
    let (line, local_y) = line_at_pointer(pointer.y, content_top, line_h, line_count, word_wrap, view);
    let content = doc.line(line);
    if content.is_empty() {
        return None;
    }
    let (display, map) = display_map(&content);
    let line_len = if content.is_ascii() {
        content.len()
    } else {
        content.chars().count()
    };
    let galley = layout_line(
        ui,
        &content,
        &display,
        &map,
        line_len,
        doc,
        line,
        highlights,
        font,
        wrap_width,
        line_h,
        colors,
    );
    let local_x = pointer.x - text_origin_x;
    if local_x < -2.0 || (!word_wrap && local_x > galley.size().x + 2.0) {
        return None;
    }
    let sample_y = if word_wrap {
        local_y.clamp(1.0, (galley.size().y - 1.0).max(1.0))
    } else {
        galley.size().y * 0.5
    };
    let cursor = galley.cursor_from_pos(Vec2::new(local_x.max(0.0), sample_y));
    let col_char = display_to_source(&map, cursor.index.0, line_len);
    let (word_start, word_end) = word_span_on_line(&content, col_char)?;
    let disp_start = source_to_display(&map, word_start);
    let disp_end = source_to_display(&map, word_end);
    let x0 = text_origin_x + x_of(&galley, disp_start);
    let x1 = text_origin_x + x_of(&galley, disp_end);
    let base_y = if word_wrap && line < view.wrap_prefix.len() {
        content_top + view.wrap_prefix[line] as f32 * line_h
    } else {
        content_top + line as f32 * line_h
    };
    let sub_row = if word_wrap && galley.rows.len() > 1 {
        ((local_y / line_h).floor().max(0.0) as usize).min(galley.rows.len() - 1)
    } else {
        0
    };
    let token_rect = Rect::from_min_max(
        Pos2::new(x0, base_y + sub_row as f32 * line_h),
        Pos2::new(x1.max(x0 + 4.0), base_y + (sub_row + 1) as f32 * line_h),
    );
    if pointer.x < token_rect.left() - 2.0 || pointer.x > token_rect.right() + 2.0 {
        return None;
    }
    let utf16_col = quip_core::char_to_utf16(&content, word_start);
    Some((line as u32, utf16_col, token_rect))
}

fn word_span_on_line(content: &str, col_char: usize) -> Option<(usize, usize)> {
    let chars: Vec<char> = content.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let is_ident = |ch: char| ch.is_alphanumeric() || ch == '_';
    let idx = if col_char < chars.len() && is_ident(chars[col_char]) {
        col_char
    } else if col_char > 0 && col_char <= chars.len() && is_ident(chars[col_char - 1]) {
        col_char - 1
    } else {
        return None;
    };
    let mut start = idx;
    while start > 0 && is_ident(chars[start - 1]) {
        start -= 1;
    }
    let mut end = idx + 1;
    while end < chars.len() && is_ident(chars[end]) {
        end += 1;
    }
    if chars[start].is_ascii_digit() {
        return None;
    }
    Some((start, end))
}

fn line_at_pointer(
    pointer_y: f32,
    content_top: f32,
    line_h: f32,
    line_count: usize,
    word_wrap: bool,
    view: &ViewState,
) -> (usize, f32) {
    let rel_y = (pointer_y - content_top).max(0.0);
    if word_wrap {
        for &(line, top, bot) in &view.visible_spans {
            if rel_y >= top && rel_y < bot {
                return (line.min(line_count.saturating_sub(1)), rel_y - top);
            }
        }
        if let Some(&(last_line, last_top, last_bot)) = view.visible_spans.last() {
            if rel_y >= last_bot && last_line + 1 == line_count {
                return (last_line, rel_y - last_top);
            }
        }
        if view.wrap_prefix.len() == line_count + 1 {
            let row = (rel_y / line_h).floor().max(0.0) as u32;
            let idx = view
                .wrap_prefix
                .partition_point(|&r| r <= row)
                .saturating_sub(1)
                .min(line_count.saturating_sub(1));
            let line_top = view.wrap_prefix[idx] as f32 * line_h;
            return (idx, (rel_y - line_top).max(0.0));
        }
    }
    let line = ((rel_y / line_h).floor().max(0.0) as usize).min(line_count.saturating_sub(1));
    (line, line_h * 0.5)
}

#[allow(clippy::too_many_arguments)]
fn offset_at(
    ui: &Ui,
    doc: &Document,
    view: &ViewState,
    highlights: &[HighlightSpan],
    pointer: Pos2,
    content_top: f32,
    text_origin_x: f32,
    gutter: f32,
    viewport_left: f32,
    line_h: f32,
    wrap_width: f32,
    word_wrap: bool,
    font: &FontId,
    colors: &EditorColors,
) -> usize {
    let line_count = doc.line_count().max(1);
    let rel_y = (pointer.y - content_top).max(0.0);
    let below_last = if word_wrap {
        view.visible_spans
            .last()
            .is_some_and(|&(last_line, _, last_bot)| last_line + 1 == line_count && rel_y >= last_bot)
    } else {
        rel_y >= line_count as f32 * line_h
    };
    if below_last && pointer.x >= viewport_left + gutter {
        return doc.len_chars();
    }
    let (line, local_y) = line_at_pointer(pointer.y, content_top, line_h, line_count, word_wrap, view);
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
    let galley = layout_line(
        ui,
        &content,
        &display,
        &map,
        line_len,
        doc,
        line,
        highlights,
        font,
        wrap_width,
        line_h,
        colors,
    );
    let local_x = (pointer.x - text_origin_x).max(0.0);
    let sample_y = if word_wrap {
        local_y.clamp(1.0, (galley.size().y - 1.0).max(1.0))
    } else {
        galley.size().y * 0.5
    };
    let cursor = galley.cursor_from_pos(Vec2::new(local_x, sample_y));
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
    wrap_width: f32,
    line_h: f32,
    colors: &EditorColors,
) -> Arc<Galley> {
    let wrapped = wrap_width.is_finite();
    let mut job = LayoutJob::default();
    job.keep_trailing_whitespace = true;
    job.wrap = if wrapped {
        egui::text::TextWrapping {
            max_width: wrap_width,
            max_rows: usize::MAX,
            break_anywhere: false,
            overflow_character: None,
        }
    } else {
        egui::text::TextWrapping {
            max_width: f32::INFINITY,
            max_rows: 1,
            break_anywhere: false,
            overflow_character: None,
        }
    };
    let fmt_line_h = if wrapped { Some(line_h) } else { None };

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
        job.append(" ", 0.0, plain_format(font, colors.editor_bg, fmt_line_h));
    } else if display.is_ascii() {
        let mut cursor = 0usize;
        for (start, end, kind) in sections {
            let start = start.max(cursor).min(display.len());
            let end = end.max(start).min(display.len());
            if start > cursor {
                job.append(&display[cursor..start], 0.0, plain_format(font, colors.text, fmt_line_h));
            }
            if end > start {
                let mut format = plain_format(font, colors.kind_color(kind), fmt_line_h);
                format.italics = kind == HighlightKind::Comment;
                job.append(&display[start..end], 0.0, format);
            }
            cursor = end;
        }
        if cursor < display.len() {
            job.append(&display[cursor..], 0.0, plain_format(font, colors.text, fmt_line_h));
        }
    } else {
        let chars: Vec<char> = display.chars().collect();
        let mut cursor = 0usize;
        for (start, end, kind) in sections {
            let start = start.max(cursor).min(chars.len());
            let end = end.max(start).min(chars.len());
            if start > cursor {
                let text: String = chars[cursor..start].iter().collect();
                job.append(&text, 0.0, plain_format(font, colors.text, fmt_line_h));
            }
            if end > start {
                let text: String = chars[start..end].iter().collect();
                let mut format = plain_format(font, colors.kind_color(kind), fmt_line_h);
                format.italics = kind == HighlightKind::Comment;
                job.append(&text, 0.0, format);
            }
            cursor = end;
        }
        if cursor < chars.len() {
            let text: String = chars[cursor..].iter().collect();
            job.append(&text, 0.0, plain_format(font, colors.text, fmt_line_h));
        }
    }
    ui.painter().layout_job(job)
}

fn plain_format(font: &FontId, color: Color32, line_height: Option<f32>) -> TextFormat {
    TextFormat {
        font_id: font.clone(),
        color,
        line_height,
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

#[allow(clippy::too_many_arguments)]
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
    let disp_start = source_to_display(map, start);
    let disp_end = source_to_display(map, end);
    if galley.rows.len() <= 1 {
        let x0 = text_x + x_of(galley, disp_start);
        let mut x1 = text_x + x_of(galley, disp_end);
        if continues {
            x1 += 8.0;
        }
        if to_end_if_empty && (end == start) {
            x1 = x0 + 8.0;
        }
        if x1 > x0 {
            painter.rect_filled(Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y + line_h)), 0.0, color);
        }
        return;
    }

    let last_row = galley.rows.len().saturating_sub(1);
    let mut row_char_start = 0usize;
    for (row_idx, placed) in galley.rows.iter().enumerate() {
        let row_chars = placed.glyphs.len();
        let row_char_end = row_char_start + row_chars;
        if disp_end >= row_char_start && disp_start <= row_char_end {
            let s = disp_start.saturating_sub(row_char_start).min(row_chars);
            let e = disp_end.saturating_sub(row_char_start).min(row_chars);
            let rx0 = text_x + placed.pos.x + row_x_at(&placed.row, s);
            let mut rx1 = text_x + placed.pos.x + row_x_at(&placed.row, e);
            if row_idx == last_row && continues && disp_end >= row_char_end {
                rx1 += 8.0;
            }
            if to_end_if_empty && end == start && row_idx == last_row {
                rx1 = rx0 + 8.0;
            }
            if rx1 > rx0 {
                let ry = y + row_idx as f32 * line_h;
                painter.rect_filled(Rect::from_min_max(Pos2::new(rx0, ry), Pos2::new(rx1, ry + line_h)), 0.0, color);
            }
        }
        row_char_start = row_char_end;
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_underline(
    painter: &egui::Painter,
    galley: &Galley,
    map: &[usize],
    y: f32,
    line_h: f32,
    text_x: f32,
    start: usize,
    end: usize,
    color: Color32,
) {
    let disp_start = source_to_display(map, start);
    let disp_end = source_to_display(map, end);
    if galley.rows.len() <= 1 {
        let x0 = x_of(galley, disp_start);
        let x1 = x_of(galley, disp_end).max(x0 + 4.0);
        painter.hline((text_x + x0)..=(text_x + x1), y + line_h - 3.0, Stroke::new(1.0, color));
        return;
    }
    let mut row_char_start = 0usize;
    for (row_idx, placed) in galley.rows.iter().enumerate() {
        let row_chars = placed.glyphs.len();
        let row_char_end = row_char_start + row_chars;
        if disp_end > row_char_start && disp_start < row_char_end {
            let s = disp_start.saturating_sub(row_char_start).min(row_chars);
            let e = disp_end.saturating_sub(row_char_start).min(row_chars);
            let x0 = placed.pos.x + row_x_at(&placed.row, s);
            let x1 = (placed.pos.x + row_x_at(&placed.row, e)).max(x0 + 4.0);
            let ry = y + (row_idx + 1) as f32 * line_h - 3.0;
            painter.hline((text_x + x0)..=(text_x + x1), ry, Stroke::new(1.0, color));
        }
        row_char_start = row_char_end;
    }
}

fn row_x_at(row: &egui::epaint::text::Row, idx: usize) -> f32 {
    if let Some(glyph) = row.glyphs.get(idx) {
        glyph.pos.x
    } else if let Some(last) = row.glyphs.last() {
        last.pos.x + last.advance_width
    } else {
        0.0
    }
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
    job.append("0000", 0.0, plain_format(font, color, None));
    ui.painter().layout_job(job).size().x / 4.0
}

fn build_dashed_separators_mesh(
    ys: &[f32],
    x0: f32,
    x1: f32,
    color: Color32,
) -> Option<Shape> {
    if ys.is_empty() || x1 <= x0 {
        return None;
    }
    let dash = 4.5f32;
    let period = 9.0f32;
    let dashes_per_row = (((x1 - x0) / period).ceil() as usize).max(1);
    let total_rects = ys.len() * dashes_per_row;
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(total_rects * 4);
    mesh.indices.reserve(total_rects * 6);
    for &y in ys {
        let top = y - 0.5;
        let bot = y + 0.5;
        let mut x = x0;
        while x < x1 {
            let right = (x + dash).min(x1);
            mesh.add_colored_rect(
                Rect::from_min_max(Pos2::new(x, top), Pos2::new(right, bot)),
                color,
            );
            x += period;
        }
    }
    Some(Shape::mesh(Arc::new(mesh)))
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
