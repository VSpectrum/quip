//! Caret movement and selection.
//!
//! Each `move_*` method takes `extend`: when `true` the anchor stays put and
//! the selection grows (Shift held); when `false` the selection collapses.

use super::Document;
use crate::columns::TAB_WIDTH;
use crate::words::{next_word_start, previous_word_start, word_range_at};

impl Document {
    /// Left arrow. With a selection and no Shift, collapses to its start.
    pub fn move_left(&mut self, extend: bool) {
        if !extend && self.has_selection() {
            let (start, _) = self.selection_range();
            self.place(start, false);
            return;
        }
        if self.caret > 0 {
            self.place(self.caret - 1, extend);
        } else if !extend {
            self.place(0, false);
        }
    }

    /// Right arrow. With a selection and no Shift, collapses to its end.
    pub fn move_right(&mut self, extend: bool) {
        if !extend && self.has_selection() {
            let (_, end) = self.selection_range();
            self.place(end, false);
            return;
        }
        if self.caret < self.len_chars() {
            self.place(self.caret + 1, extend);
        }
    }

    /// Up arrow, keeping the preferred column. On the first line it goes to
    /// the document start, like macOS text views.
    pub fn move_up(&mut self, extend: bool) {
        let line = self.line_of(self.caret);
        if line == 0 {
            self.place(0, extend);
            return;
        }
        self.place_on_line_at_preferred_column(line - 1, extend);
    }

    /// Down arrow, keeping the preferred column. On the last line it goes to
    /// the document end.
    pub fn move_down(&mut self, extend: bool) {
        let line = self.line_of(self.caret);
        if line + 1 >= self.line_count() {
            self.place(self.len_chars(), extend);
            return;
        }
        self.place_on_line_at_preferred_column(line + 1, extend);
    }

    /// Page Up / Page Down by `lines` lines (the visible line count).
    pub fn move_page(&mut self, lines: usize, down: bool, extend: bool) {
        let line = self.line_of(self.caret);
        let target_line = if down {
            line.saturating_add(lines).min(self.line_count() - 1)
        } else {
            line.saturating_sub(lines)
        };
        self.place_on_line_at_preferred_column(target_line, extend);
    }

    /// Home / Cmd+Left. "Smart home": the first press goes to the first
    /// non-whitespace char, a second press goes to column 0.
    pub fn move_line_start(&mut self, extend: bool) {
        let line = self.line_of(self.caret);
        let line_start = self.line_start(line);
        let indent_len = self
            .line(line)
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .count();
        let at_indent = self.caret == line_start + indent_len;
        let destination = if indent_len > 0 && !at_indent && self.caret != line_start {
            line_start + indent_len
        } else {
            line_start
        };
        self.place(destination, extend);
    }

    /// End / Cmd+Right.
    pub fn move_line_end(&mut self, extend: bool) {
        let line = self.line_of(self.caret);
        let destination = self.line_start(line) + self.line_char_len(line);
        self.place(destination, extend);
    }

    /// Jumps to 1-based `line_one_based` (clamped to `[1, line_count]`) and places the caret at
    /// the end of that line, clearing any selection.
    pub fn goto_line_end(&mut self, line_one_based: usize) {
        let last_line = self.line_count().saturating_sub(1);
        let line = line_one_based.saturating_sub(1).min(last_line);
        let destination = self.line_start(line) + self.line_char_len(line);
        self.place(destination, false);
    }

    /// Cmd+Up.
    pub fn move_doc_start(&mut self, extend: bool) {
        self.place(0, extend);
    }

    /// Cmd+Down.
    pub fn move_doc_end(&mut self, extend: bool) {
        self.place(self.len_chars(), extend);
    }

    /// Option+Left.
    pub fn move_word_left(&mut self, extend: bool) {
        self.place(previous_word_start(&self.rope, self.caret), extend);
    }

    /// Option+Right.
    pub fn move_word_right(&mut self, extend: bool) {
        self.place(next_word_start(&self.rope, self.caret), extend);
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.len_chars();
        self.preferred_column = self.column_of(self.caret);
    }

    /// Double-click: selects the word (or punctuation run) under `offset`.
    pub fn select_word_at(&mut self, offset: usize) {
        let (start, end) = word_range_at(&self.rope, offset.min(self.len_chars()));
        self.anchor = start;
        self.caret = end;
        self.preferred_column = self.column_of(self.caret);
    }

    /// Triple-click: selects the whole line including its line break.
    pub fn select_line_at(&mut self, offset: usize) {
        let line = self.line_of(offset);
        let start = self.line_start(line);
        let end = if line + 1 < self.line_count() {
            self.line_start(line + 1)
        } else {
            self.len_chars()
        };
        self.anchor = start;
        self.caret = end;
        self.preferred_column = self.column_of(self.caret);
    }

    /// Moves the caret to `offset` (clamped). Without `extend` the selection
    /// collapses there. Resets the preferred column for vertical movement.
    pub fn place(&mut self, offset: usize, extend: bool) {
        self.caret = offset.min(self.len_chars());
        if !extend {
            self.anchor = self.caret;
        }
        self.preferred_column = self.column_of(self.caret);
    }

    /// Vertical move that deliberately does *not* reset `preferred_column`, so
    /// passing through a short line and back restores the original column.
    fn place_on_line_at_preferred_column(&mut self, line: usize, extend: bool) {
        self.caret = self.offset_at_display_column(line, self.preferred_column);
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Char offset on `line` closest to (but not past) `target_column`
    /// display columns, expanding tabs to the next tab stop.
    fn offset_at_display_column(&self, line: usize, target_column: usize) -> usize {
        let line_text = self.line(line);
        let mut columns = 0;
        let mut chars_taken = 0;
        for ch in line_text.chars() {
            let width = if ch == '\t' {
                TAB_WIDTH - (columns % TAB_WIDTH)
            } else {
                1
            };
            if columns + width > target_column {
                break;
            }
            columns += width;
            chars_taken += 1;
            if columns == target_column {
                break;
            }
        }
        self.line_start(line) + chars_taken
    }
}
