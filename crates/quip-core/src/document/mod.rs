//! The rope-backed buffer behind each editor tab.
//!
//! A [`Document`] owns the text, one caret with an optional selection, the
//! undo/redo stacks, and a few cached facts (the widest line, a revision
//! counter) that let the GUI avoid rescanning the buffer every frame.
//!
//! The implementation is split by concern:
//!
//! - `editing` — every mutation, including auto-closing delimiters and indent.
//! - `navigation` — caret movement and selection.
//! - `undo` — recording, merging and replaying history.
//! - `widest_line` — O(edited lines) upkeep of the horizontal scroll extent.
//! - `wrapping` — soft-wrap row counts per line and as a prefix table.

mod editing;
mod navigation;
mod undo;
mod widest_line;
mod wrapping;

pub use editing::TypeOutcome;

use ropey::Rope;

use crate::history::{HistoryEntry, WidestLine};
use crate::line_ending::LineEnding;
use crate::loader::load_text;
use crate::utf16::{char_to_utf16, utf16_to_char};

/// A rope-backed buffer with a single caret, a selection, and undo.
///
/// All offsets are char indexes. The selection is the range between
/// `anchor` (where it started) and `caret` (where it ends); they are equal
/// when nothing is selected.
#[derive(Clone, Debug)]
pub struct Document {
    rope: Rope,
    caret: usize,
    anchor: usize,
    /// Display column the caret wants to return to when moving vertically
    /// through shorter lines.
    preferred_column: usize,
    line_ending: LineEnding,
    /// Save-point bookkeeping: the buffer is dirty when `generation` differs
    /// from `clean_generation`. Every new edit takes a fresh value from
    /// `next_generation`, so undoing back to the save point reads as clean.
    generation: i32,
    clean_generation: i32,
    next_generation: i32,
    /// Increments on every content change, including undo and redo. The GUI
    /// keys highlight, wrap and LSP caches on it.
    revision: u64,
    undo_stack: Vec<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
    /// Widest line, in display columns. Maintained on each edit so typing
    /// does not scan the file.
    widest: WidestLine,
}

impl Default for Document {
    fn default() -> Self {
        Self::from_text("")
    }
}

impl Document {
    /// Loads `text` (any line-ending style) into a new buffer with the caret
    /// at the start. The original line ending is kept for saving.
    pub fn from_text(text: &str) -> Self {
        let loaded = load_text(text);
        Self {
            rope: loaded.rope,
            caret: 0,
            anchor: 0,
            preferred_column: 0,
            line_ending: loaded.line_ending,
            generation: 0,
            clean_generation: 0,
            next_generation: 1,
            revision: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            widest: WidestLine {
                columns: loaded.widest_columns,
                line: loaded.widest_line,
                runner_up_columns: 0,
            },
        }
    }

    /// The buffer contents with `\n` line breaks.
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// The buffer contents converted back to the file's original line ending,
    /// ready to write to disk.
    pub fn to_file_string(&self) -> String {
        self.line_ending.denormalize(self.text())
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    /// Monotonic content version. Changes whenever the text changes (edit,
    /// undo or redo) and never otherwise, so it is safe to use as a cache key.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// True when the contents differ from the last [`Self::mark_clean`] point.
    pub fn is_dirty(&self) -> bool {
        self.generation != self.clean_generation
    }

    /// Records the current state as saved.
    pub fn mark_clean(&mut self) {
        self.clean_generation = self.generation;
    }

    /// Marks the buffer dirty without changing text or revision (e.g. restored untitled backups).
    pub fn mark_dirty(&mut self) {
        if self.is_dirty() {
            return;
        }
        self.generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
    }

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    /// Number of lines, counting the empty line after a trailing newline.
    /// Never zero, so an empty buffer still has one line to place the caret on.
    pub fn line_count(&self) -> usize {
        self.rope.len_lines().max(1)
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn anchor(&self) -> usize {
        self.anchor
    }

    pub fn has_selection(&self) -> bool {
        self.anchor != self.caret
    }

    /// The selection as an ordered `[start, end)` char range, regardless of
    /// which direction it was made in.
    pub fn selection_range(&self) -> (usize, usize) {
        if self.anchor <= self.caret {
            (self.anchor, self.caret)
        } else {
            (self.caret, self.anchor)
        }
    }

    pub fn selected_text(&self) -> String {
        let (start, end) = self.selection_range();
        self.rope.slice(start..end).to_string()
    }

    /// 0-based line containing `offset` (clamped to the buffer).
    pub fn line_of(&self, offset: usize) -> usize {
        self.rope.char_to_line(offset.min(self.len_chars()))
    }

    /// Char offset of the first char of `line` (clamped to the last line).
    pub fn line_start(&self, line: usize) -> usize {
        let line = line.min(self.line_count().saturating_sub(1));
        self.rope.line_to_char(line)
    }

    /// Byte offset of the first byte of `line`. Tree-sitter works in bytes.
    pub fn line_byte(&self, line: usize) -> usize {
        let line = line.min(self.line_count().saturating_sub(1));
        self.rope.line_to_byte(line)
    }

    /// Line text without its trailing break.
    pub fn line(&self, line: usize) -> String {
        let line = line.min(self.line_count() - 1);
        let raw = self.rope.line(line).to_string();
        raw.trim_end_matches(['\n', '\r']).to_string()
    }

    /// Length of `line` in chars, excluding the line break.
    pub fn line_char_len(&self, line: usize) -> usize {
        self.line(line).chars().count()
    }

    /// Char column of `offset` within its line.
    pub fn column_of(&self, offset: usize) -> usize {
        let offset = offset.min(self.len_chars());
        let line = self.line_of(offset);
        offset - self.line_start(line)
    }

    /// The caret as 0-based `(line, char column)`, as shown in the status bar
    /// after adding one to each.
    pub fn caret_line_col(&self) -> (usize, usize) {
        (self.line_of(self.caret), self.column_of(self.caret))
    }

    pub fn char_at(&self, index: usize) -> Option<char> {
        (index < self.len_chars()).then(|| self.rope.char(index))
    }

    /// Char index for a byte offset. A byte inside a multi-byte char maps to
    /// the char that contains it, so tree-sitter ranges never panic here.
    pub fn byte_to_char(&self, byte: usize) -> usize {
        let byte = byte.min(self.rope.len_bytes());
        self.rope.try_byte_to_char(byte).unwrap_or_else(|_| {
            (0..byte)
                .rev()
                .find_map(|earlier| self.rope.try_byte_to_char(earlier).ok())
                .unwrap_or(0)
        })
    }

    pub fn char_to_byte(&self, char_idx: usize) -> usize {
        self.rope.char_to_byte(char_idx.min(self.len_chars()))
    }

    /// Approximate display columns of the widest line, counting a tab as four columns.
    ///
    /// Updated as you type, so this does not walk the buffer.
    pub fn max_display_columns(&self) -> usize {
        self.widest.columns
    }

    /// LSP position (0-based line, UTF-16 column) of a char offset.
    pub fn lsp_position(&self, offset: usize) -> (u32, u32) {
        let offset = offset.min(self.len_chars());
        let line = self.line_of(offset);
        let char_column = offset - self.line_start(line);
        let content = self.line(line);
        (line as u32, char_to_utf16(&content, char_column))
    }

    /// Char offset for an LSP position, clamping out-of-range lines and
    /// columns. Servers may report positions for text that has since changed.
    pub fn offset_from_lsp(&self, line: u32, utf16_col: u32) -> usize {
        let line = (line as usize).min(self.line_count() - 1);
        let start = self.line_start(line);
        let content = self.line(line);
        start + utf16_to_char(&content, utf16_col).min(content.chars().count())
    }
}
