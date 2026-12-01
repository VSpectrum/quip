//! Every mutation of a [`Document`]: plain edits, interactive typing with
//! auto-closing delimiters, deletion, newlines with indentation, and indent.
//!
//! All paths funnel into [`Document::replace_range`], which updates the rope,
//! the widest-line cache, the caret, history and the revision together.

use super::Document;
use crate::delimiters::{
    auto_closed_pair, closing_partner, is_closing_delimiter, is_empty_auto_pair,
    is_empty_bracket_pair, is_quote,
};
use crate::history::HistoryEntry;

/// Soft-tab inserted by Tab and used as one level of block indentation.
const INDENT_UNIT: &str = "    ";
const INDENT_UNIT_COLUMNS: usize = INDENT_UNIT.len();

/// Result of typing text into a [`Document`] when auto-closing delimiters may apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeOutcome {
    /// Buffer contents were modified.
    Edited,
    /// Caret moved without modifying buffer contents (e.g. overtyping a closing delimiter).
    Moved,
}

/// Whitespace at the start of `line_text`, but only up to `column`, so
/// pressing Enter in the middle of an indent does not duplicate the rest of it.
fn leading_indent_before(line_text: &str, column: usize) -> String {
    line_text
        .chars()
        .take(column)
        .take_while(|ch| ch.is_whitespace())
        .collect()
}

impl Document {
    /// Replaces the selection (or inserts at the caret) with `text`.
    pub fn insert_at_caret(&mut self, text: &str) {
        let (start, end) = self.selection_range();
        self.edit(start, end, text);
    }

    /// Handles interactive typing of `text`. When `auto_close` is `true`, single-character
    /// delimiter input wraps active selections, overtypes matching closing delimiters right
    /// after the caret, and auto-inserts matching closing delimiters (`{}`, `[]`, `()`, `""`,
    /// `''`, `` `` ``).
    pub fn type_text(&mut self, text: &str, auto_close: bool) -> TypeOutcome {
        if !auto_close {
            self.insert_at_caret(text);
            return TypeOutcome::Edited;
        }
        let mut chars = text.chars();
        let Some(typed) = chars.next().filter(|_| chars.next().is_none()) else {
            self.insert_at_caret(text);
            return TypeOutcome::Edited;
        };

        if self.has_selection() {
            if let Some(close) = closing_partner(typed) {
                self.wrap_selection(typed, close);
            } else {
                self.insert_at_caret(text);
            }
            return TypeOutcome::Edited;
        }

        let caret = self.caret;
        if is_closing_delimiter(typed) && self.char_at(caret) == Some(typed) {
            self.place(caret + 1, false);
            return TypeOutcome::Moved;
        }
        let completes_triple_quote = is_quote(typed)
            && caret >= 2
            && self.char_at(caret - 1) == Some(typed)
            && self.char_at(caret - 2) == Some(typed);
        if completes_triple_quote {
            self.insert_at_caret(text);
            return TypeOutcome::Edited;
        }
        if let Some(pair) = auto_closed_pair(typed) {
            self.replace_range(caret, caret, pair, caret + 1, caret + 1);
            return TypeOutcome::Edited;
        }

        self.insert_at_caret(text);
        TypeOutcome::Edited
    }

    /// Surrounds the selection with `open`/`close` and keeps the same text
    /// selected (in the same direction) inside the new delimiters, so typing
    /// `(` then `"` nests cleanly.
    fn wrap_selection(&mut self, open: char, close: char) {
        let (start, end) = self.selection_range();
        let selected = self.selected_text();
        let mut wrapped = String::with_capacity(open.len_utf8() + selected.len() + close.len_utf8());
        wrapped.push(open);
        wrapped.push_str(&selected);
        wrapped.push(close);
        let (caret_after, anchor_after) = if self.anchor <= self.caret {
            (end + 1, start + 1)
        } else {
            (start + 1, end + 1)
        };
        self.replace_range(start, end, &wrapped, caret_after, anchor_after);
    }

    /// Replaces chars `[start, end)` with `insert` and leaves the caret after
    /// the insertion. Out-of-range or reversed bounds are clamped and ordered.
    pub fn edit(&mut self, start: usize, end: usize, insert: &str) {
        let mut start = start.min(self.len_chars());
        let mut end = end.min(self.len_chars());
        if start > end {
            std::mem::swap(&mut start, &mut end);
        }
        let caret_after = start + insert.chars().count();
        self.replace_range(start, end, insert, caret_after, caret_after);
    }

    /// The single mutation primitive. `start..end` must already be valid and
    /// ordered; the caret and anchor are set explicitly so callers like
    /// selection wrapping can keep a selection alive across the edit.
    fn replace_range(
        &mut self,
        start: usize,
        end: usize,
        insert: &str,
        caret_after: usize,
        anchor_after: usize,
    ) {
        let caret_before = self.caret;
        let anchor_before = self.anchor;
        let widest_before = self.widest;
        let first_line = self.rope.char_to_line(start);
        let old_last_line = self.rope.char_to_line(end);
        let deleted = self.rope.slice(start..end).to_string();
        if start != end {
            self.rope.remove(start..end);
        }
        if !insert.is_empty() {
            self.rope.insert(start, insert);
        }
        let insert_end = (start + insert.chars().count()).min(self.rope.len_chars());
        let new_last_line = self.rope.char_to_line(insert_end);
        self.update_widest_line_after_edit(first_line, old_last_line, new_last_line);
        self.caret = caret_after.min(self.len_chars());
        self.anchor = anchor_after.min(self.len_chars());
        self.preferred_column = self.column_of(self.caret);
        self.record_history(HistoryEntry {
            start,
            deleted,
            inserted: insert.to_string(),
            caret_before,
            anchor_before,
            caret_after: self.caret,
            anchor_after: self.anchor,
            generation_before: self.generation,
            generation_after: 0,
            widest_before,
            widest_after: self.widest,
        });
        self.revision += 1;
    }

    /// Deletes the selection, or the char before the caret.
    pub fn backspace(&mut self) {
        self.backspace_with_auto_close(false);
    }

    /// Deletes backward, removing both characters of an empty delimiter pair (`{|}`) when
    /// `auto_close` is `true` and there is no active selection.
    pub fn backspace_with_auto_close(&mut self, auto_close: bool) {
        if self.has_selection() {
            let (start, end) = self.selection_range();
            self.edit(start, end, "");
            return;
        }
        let caret = self.caret;
        if caret == 0 {
            return;
        }
        if auto_close {
            if let (Some(open), Some(close)) = (self.char_at(caret - 1), self.char_at(caret)) {
                if is_empty_auto_pair(open, close) {
                    self.edit(caret - 1, caret + 1, "");
                    return;
                }
            }
        }
        self.edit(caret - 1, caret, "");
    }

    /// Deletes the selection, or the char after the caret (Fn+Delete).
    pub fn delete_forward(&mut self) {
        if self.has_selection() {
            let (start, end) = self.selection_range();
            self.edit(start, end, "");
        } else if self.caret < self.len_chars() {
            self.edit(self.caret, self.caret + 1, "");
        }
    }

    /// Enter without auto-close: newline plus the current line's indentation.
    pub fn insert_newline_keeping_indent(&mut self) {
        self.insert_newline_with_auto_close(false);
    }

    /// Inserts a newline preserving leading indentation, or expands an empty bracket pair
    /// (`{|}`, `[|]`, `(|)`) into an indented block when `auto_close` is `true`.
    pub fn insert_newline_with_auto_close(&mut self, auto_close: bool) {
        if auto_close && !self.has_selection() && self.caret > 0 {
            let caret = self.caret;
            if let (Some(open), Some(close)) = (self.char_at(caret - 1), self.char_at(caret)) {
                if is_empty_bracket_pair(open, close) {
                    self.expand_bracket_pair_into_block(caret);
                    return;
                }
            }
        }
        let (start, _) = self.selection_range();
        let line_text = self.line(self.line_of(start));
        let indent = leading_indent_before(&line_text, self.column_of(start));
        let mut inserted = String::from("\n");
        inserted.push_str(&indent);
        self.insert_at_caret(&inserted);
    }

    /// Turns `{|}` into
    ///
    /// ```text
    /// {
    ///     |
    /// }
    /// ```
    ///
    /// The inner line gets one extra indent level. That level is a tab if the
    /// existing indentation is all tabs, otherwise four spaces.
    fn expand_bracket_pair_into_block(&mut self, caret: usize) {
        let line_text = self.line(self.line_of(caret));
        let indent = leading_indent_before(&line_text, self.column_of(caret));
        let indent_step = if !indent.is_empty() && indent.chars().all(|ch| ch == '\t') {
            "\t"
        } else {
            INDENT_UNIT
        };
        let mut inserted = String::with_capacity(2 + 2 * indent.len() + indent_step.len());
        inserted.push('\n');
        inserted.push_str(&indent);
        inserted.push_str(indent_step);
        let caret_after = caret + inserted.chars().count();
        inserted.push('\n');
        inserted.push_str(&indent);
        self.replace_range(caret, caret, &inserted, caret_after, caret_after);
    }

    /// Indent selected lines, or insert soft tabs at the caret.
    ///
    /// With `outdent`, removes up to four leading spaces (or one leading tab)
    /// from each selected line. A selection ending at column 0 of a line does
    /// not include that line, matching how line selections look on screen.
    pub fn indent(&mut self, outdent: bool) {
        if !self.has_selection() && !outdent {
            self.insert_at_caret(INDENT_UNIT);
            return;
        }
        let (start, end) = self.selection_range();
        let first_line = self.line_of(start);
        let mut last_line = self.line_of(end);
        if end > start && self.column_of(end) == 0 && last_line > first_line {
            last_line -= 1;
        }
        // Bottom-up so earlier line starts stay valid while editing.
        for line in (first_line..=last_line).rev() {
            let line_start = self.line_start(line);
            if !outdent {
                self.edit(line_start, line_start, INDENT_UNIT);
                continue;
            }
            let line_text = self.line(line);
            let leading_spaces = line_text
                .chars()
                .take_while(|ch| *ch == ' ')
                .take(INDENT_UNIT_COLUMNS)
                .count();
            if leading_spaces > 0 {
                self.edit(line_start, line_start + leading_spaces, "");
            } else if line_text.starts_with('\t') {
                self.edit(line_start, line_start + 1, "");
            }
        }
    }
}
