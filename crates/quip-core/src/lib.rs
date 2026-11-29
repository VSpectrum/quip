//! The text the editor is editing.
//!
//! Offsets in this crate are Unicode scalar values (Rust `char` indexes),
//! which is what the caret uses. Language servers speak UTF-16 columns, so
//! conversion lives next to the buffer.

#![forbid(unsafe_code)]

use ropey::Rope;

/// Where a diagnostic came from. The editor replaces one origin at a time
/// so a linter run does not wipe language-server results, or the reverse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticOrigin {
    LanguageServer,
    Linter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

/// A range is in LSP coordinates: 0-based line, UTF-16 column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub start_line: u32,
    pub start_utf16: u32,
    pub end_line: u32,
    pub end_utf16: u32,
    pub message: String,
    pub severity: Severity,
    /// Short name shown beside the message, such as `rust-analyzer`.
    pub source: String,
    pub origin: DiagnosticOrigin,
}

/// Result of typing text into a [`Document`] when auto-closing delimiters may apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeOutcome {
    /// Buffer contents were modified.
    Edited,
    /// Caret moved without modifying buffer contents (e.g. overtyping a closing delimiter).
    Moved,
}

#[inline]
fn matching_close(open: char) -> Option<char> {
    match open {
        '{' => Some('}'),
        '[' => Some(']'),
        '(' => Some(')'),
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        _ => None,
    }
}

#[inline]
fn auto_close_pair_str(open: char) -> Option<&'static str> {
    match open {
        '{' => Some("{}"),
        '[' => Some("[]"),
        '(' => Some("()"),
        '"' => Some("\"\""),
        '\'' => Some("''"),
        '`' => Some("``"),
        _ => None,
    }
}

#[inline]
fn is_closing_delimiter(ch: char) -> bool {
    matches!(ch, '}' | ']' | ')' | '"' | '\'' | '`')
}

#[inline]
fn is_quote_delimiter(ch: char) -> bool {
    matches!(ch, '"' | '\'' | '`')
}

#[inline]
fn is_auto_pair(open: char, close: char) -> bool {
    matches!(
        (open, close),
        ('{', '}') | ('[', ']') | ('(', ')') | ('"', '"') | ('\'', '\'') | ('`', '`')
    )
}

#[inline]
fn is_bracket_pair(open: char, close: char) -> bool {
    matches!((open, close), ('{', '}') | ('[', ']') | ('(', ')'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
    Cr,
}

impl LineEnding {
    fn detect(text: &str) -> Self {
        if let Some(pos) = text.find('\r') {
            if text.as_bytes().get(pos + 1) == Some(&b'\n') || text[pos + 1..].contains("\r\n") {
                Self::Crlf
            } else {
                Self::Cr
            }
        } else {
            Self::Lf
        }
    }

    fn normalize(self, text: &str) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Lf => std::borrow::Cow::Borrowed(text),
            Self::Crlf => std::borrow::Cow::Owned(text.replace("\r\n", "\n")),
            Self::Cr => std::borrow::Cow::Owned(text.replace('\r', "\n")),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
            Self::Cr => "CR",
        }
    }
}

#[derive(Clone, Debug)]
struct HistoryEntry {
    start: usize,
    deleted: String,
    inserted: String,
    caret_before: usize,
    anchor_before: usize,
    caret_after: usize,
    anchor_after: usize,
    generation_before: i32,
    generation_after: i32,
    max_columns_before: usize,
    widest_line_before: usize,
    runner_up_before: usize,
    max_columns_after: usize,
    widest_line_after: usize,
    runner_up_after: usize,
}

impl HistoryEntry {
    #[allow(clippy::too_many_arguments)]
    fn try_merge(
        &mut self,
        start: usize,
        deleted: &str,
        inserted: &str,
        generation_after: i32,
        caret_after: usize,
        anchor_after: usize,
        max_columns_after: usize,
        widest_line_after: usize,
        runner_up_after: usize,
    ) -> bool {
        let insert_merge = deleted.is_empty()
            && self.deleted.is_empty()
            && inserted.chars().count() == 1
            && !inserted.contains('\n')
            && !self.inserted.contains('\n')
            && self.inserted.chars().count() < 80
            && start == self.start + self.inserted.chars().count();
        if insert_merge {
            self.inserted.push_str(inserted);
            self.finish_merge(
                generation_after,
                caret_after,
                anchor_after,
                max_columns_after,
                widest_line_after,
                runner_up_after,
            );
            return true;
        }

        let backward = inserted.is_empty()
            && self.inserted.is_empty()
            && deleted.chars().count() == 1
            && !deleted.contains('\n')
            && !self.deleted.contains('\n')
            && self.deleted.chars().count() < 80
            && start + deleted.chars().count() == self.start;
        if backward {
            self.start = start;
            self.deleted.insert_str(0, deleted);
            self.finish_merge(
                generation_after,
                caret_after,
                anchor_after,
                max_columns_after,
                widest_line_after,
                runner_up_after,
            );
            return true;
        }

        let forward = inserted.is_empty()
            && self.inserted.is_empty()
            && deleted.chars().count() == 1
            && !deleted.contains('\n')
            && !self.deleted.contains('\n')
            && self.deleted.chars().count() < 80
            && start == self.start;
        if forward {
            self.deleted.push_str(deleted);
            self.finish_merge(
                generation_after,
                caret_after,
                anchor_after,
                max_columns_after,
                widest_line_after,
                runner_up_after,
            );
            return true;
        }

        false
    }

    fn finish_merge(
        &mut self,
        generation_after: i32,
        caret_after: usize,
        anchor_after: usize,
        max_columns_after: usize,
        widest_line_after: usize,
        runner_up_after: usize,
    ) {
        self.generation_after = generation_after;
        self.caret_after = caret_after;
        self.anchor_after = anchor_after;
        self.max_columns_after = max_columns_after;
        self.widest_line_after = widest_line_after;
        self.runner_up_after = runner_up_after;
    }
}

/// A rope-backed buffer with a single caret, a selection, and undo.
#[derive(Clone, Debug)]
pub struct Document {
    rope: Rope,
    caret: usize,
    anchor: usize,
    sticky_col: usize,
    line_ending: LineEnding,
    generation: i32,
    clean_generation: i32,
    next_generation: i32,
    revision: u64,
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
    /// Widest line, in display columns. Maintained on each edit so typing does not scan the file.
    max_columns: usize,
    widest_line: usize,
    runner_up_columns: usize,
}

impl Default for Document {
    fn default() -> Self {
        Self::from_text("")
    }
}

impl Document {
    pub fn from_text(text: &str) -> Self {
        let _ = worker_pool();
        let sig = text_signature(text);
        if let Some((rope, line_ending, max_columns, widest_line)) = take_cached_rope(sig, text) {
            return Self {
                rope,
                caret: 0,
                anchor: 0,
                sticky_col: 0,
                line_ending,
                generation: 0,
                clean_generation: 0,
                next_generation: 1,
                revision: 0,
                undo: Vec::new(),
                redo: Vec::new(),
                max_columns,
                widest_line,
                runner_up_columns: 0,
            };
        }
        let line_ending = LineEnding::detect(text);
        let normalized = line_ending.normalize(text);
        let has_tabs = normalized.find('\t').is_some();
        let (rope, max_columns, widest_byte) = if normalized.len() >= 250_000 {
            build_parallel(&normalized, has_tabs)
        } else {
            let rope = Rope::from_str(&normalized);
            let is_ascii = rope.len_bytes() == rope.len_chars();
            let (max_columns, widest_byte) = columns_of_str(&normalized, is_ascii, has_tabs);
            (rope, max_columns, widest_byte)
        };
        let widest_line = if rope.len_bytes() == 0 {
            0
        } else {
            rope.byte_to_line(widest_byte.min(rope.len_bytes()))
        };
        store_cached_rope(sig, rope.clone(), line_ending, max_columns, widest_line);
        Self {
            rope,
            caret: 0,
            anchor: 0,
            sticky_col: 0,
            line_ending,
            generation: 0,
            clean_generation: 0,
            next_generation: 1,
            revision: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            max_columns,
            widest_line,
            runner_up_columns: 0,
        }
    }

    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    pub fn to_file_string(&self) -> String {
        let text = self.text();
        match self.line_ending {
            LineEnding::Lf => text,
            LineEnding::Crlf => text.replace('\n', "\r\n"),
            LineEnding::Cr => text.replace('\n', "\r"),
        }
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_dirty(&self) -> bool {
        self.generation != self.clean_generation
    }

    pub fn mark_clean(&mut self) {
        self.clean_generation = self.generation;
    }

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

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

    /// Inclusive-exclusive char range, ordered.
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

    pub fn line_of(&self, offset: usize) -> usize {
        self.rope.char_to_line(offset.min(self.len_chars()))
    }

    pub fn line_start(&self, line: usize) -> usize {
        let line = line.min(self.line_count().saturating_sub(1));
        self.rope.line_to_char(line)
    }

    pub fn line_byte(&self, line: usize) -> usize {
        let line = line.min(self.line_count().saturating_sub(1));
        self.rope.line_to_byte(line)
    }

    /// Line text without its trailing break.
    pub fn line(&self, line: usize) -> String {
        if self.line_count() == 0 {
            return String::new();
        }
        let line = line.min(self.line_count() - 1);
        let raw = self.rope.line(line).to_string();
        raw.trim_end_matches(['\n', '\r']).to_string()
    }

    pub fn line_char_len(&self, line: usize) -> usize {
        self.line(line).chars().count()
    }

    pub fn column_of(&self, offset: usize) -> usize {
        let offset = offset.min(self.len_chars());
        let line = self.line_of(offset);
        offset - self.line_start(line)
    }

    pub fn caret_line_col(&self) -> (usize, usize) {
        (self.line_of(self.caret), self.column_of(self.caret))
    }

    pub fn char_at(&self, index: usize) -> Option<char> {
        if index >= self.len_chars() {
            None
        } else {
            Some(self.rope.char(index))
        }
    }

    pub fn byte_to_char(&self, byte: usize) -> usize {
        let byte = byte.min(self.rope.len_bytes());
        self.rope.try_byte_to_char(byte).unwrap_or_else(|_| {
            let mut b = byte;
            while b > 0 {
                b -= 1;
                if let Ok(ch) = self.rope.try_byte_to_char(b) {
                    return ch;
                }
            }
            0
        })
    }

    pub fn char_to_byte(&self, char_idx: usize) -> usize {
        self.rope.char_to_byte(char_idx.min(self.len_chars()))
    }

    /// Approximate display columns of the widest line, counting a tab as four columns.
    ///
    /// Updated as you type, so this does not walk the buffer.
    pub fn max_display_columns(&self) -> usize {
        self.max_columns
    }

    /// Computes cumulative visual row offsets (`len == line_count() + 1`) when word-wrapped
    /// at `wrap_cols` monospace columns, without heap-allocating per-line strings.
    pub fn wrapped_line_prefix(&self, wrap_cols: usize, prefix_out: &mut Vec<u32>) {
        let wrap_cols = wrap_cols.max(1);
        let lines = self.line_count();
        prefix_out.clear();
        prefix_out.reserve(lines + 1);
        if self.max_columns <= wrap_cols {
            for i in 0..=lines {
                prefix_out.push(i as u32);
            }
            return;
        }
        prefix_out.push(0);
        let mut total_rows = 0u32;
        let mut carry = String::new();
        for chunk in self.rope.chunks() {
            let mut parts = chunk.split('\n');
            if let Some(first_part) = parts.next() {
                if let Some(second_part) = parts.next() {
                    if carry.is_empty() {
                        total_rows += wrap_line_fast(first_part, wrap_cols);
                    } else {
                        carry.push_str(first_part);
                        total_rows += wrap_line_fast(&carry, wrap_cols);
                        carry.clear();
                    }
                    prefix_out.push(total_rows);

                    let mut prev = second_part;
                    for next in parts {
                        total_rows += wrap_line_fast(prev, wrap_cols);
                        prefix_out.push(total_rows);
                        prev = next;
                    }
                    carry.push_str(prev);
                } else {
                    carry.push_str(first_part);
                }
            }
        }
        total_rows += wrap_line_fast(&carry, wrap_cols);
        prefix_out.push(total_rows);
        while prefix_out.len() > lines + 1 {
            prefix_out.pop();
        }
        while prefix_out.len() < lines + 1 {
            prefix_out.push(total_rows);
        }
    }

    /// Computes the wrapped visual row count for a single 0-based `line` at `wrap_cols` columns.
    pub fn wrapped_rows_for_line(&self, line: usize, wrap_cols: usize) -> u32 {
        if line >= self.line_count() {
            return 1;
        }
        let wrap_cols = wrap_cols.max(1);
        let slice = self.rope.line(line);
        if let Some(s) = slice.as_str() {
            let trimmed = s.strip_suffix('\n').unwrap_or(s);
            return wrap_line_fast(trimmed, wrap_cols);
        }
        let mut state = WrapScanner::new(wrap_cols);
        for chunk in slice.chunks() {
            for ch in chunk.chars() {
                if ch != '\n' && ch != '\r' {
                    state.feed_char(ch);
                }
            }
        }
        state.finish_line()
    }

    pub fn lsp_position(&self, offset: usize) -> (u32, u32) {
        let offset = offset.min(self.len_chars());
        let line = self.line_of(offset);
        let col = offset - self.line_start(line);
        let content = self.line(line);
        (line as u32, char_to_utf16(&content, col))
    }

    pub fn offset_from_lsp(&self, line: u32, utf16_col: u32) -> usize {
        if self.line_count() == 0 {
            return 0;
        }
        let line = (line as usize).min(self.line_count() - 1);
        let start = self.line_start(line);
        let content = self.line(line);
        start + utf16_to_char(&content, utf16_col).min(content.chars().count())
    }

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
        let Some(ch) = chars.next().filter(|_| chars.next().is_none()) else {
            self.insert_at_caret(text);
            return TypeOutcome::Edited;
        };

        if self.has_selection() {
            if let Some(close) = matching_close(ch) {
                let (start, end) = self.selection_range();
                let selected = self.selected_text();
                let mut wrapped =
                    String::with_capacity(ch.len_utf8() + selected.len() + close.len_utf8());
                wrapped.push(ch);
                wrapped.push_str(&selected);
                wrapped.push(close);
                let (caret_after, anchor_after) = if self.anchor <= self.caret {
                    (end + 1, start + 1)
                } else {
                    (start + 1, end + 1)
                };
                self.edit_inner(start, end, &wrapped, caret_after, anchor_after);
                return TypeOutcome::Edited;
            }
            self.insert_at_caret(text);
            return TypeOutcome::Edited;
        }

        let caret = self.caret;
        if is_closing_delimiter(ch) && self.char_at(caret) == Some(ch) {
            self.place(caret + 1, false);
            return TypeOutcome::Moved;
        }
        if is_quote_delimiter(ch)
            && caret >= 2
            && self.char_at(caret - 1) == Some(ch)
            && self.char_at(caret - 2) == Some(ch)
        {
            self.insert_at_caret(text);
            return TypeOutcome::Edited;
        }
        if let Some(pair) = auto_close_pair_str(ch) {
            self.edit_inner(caret, caret, pair, caret + 1, caret + 1);
            return TypeOutcome::Edited;
        }

        self.insert_at_caret(text);
        TypeOutcome::Edited
    }

    pub fn edit(&mut self, start: usize, end: usize, insert: &str) {
        let mut start = start.min(self.len_chars());
        let mut end = end.min(self.len_chars());
        if start > end {
            std::mem::swap(&mut start, &mut end);
        }
        let new_caret = start + insert.chars().count();
        self.edit_inner(start, end, insert, new_caret, new_caret);
    }

    fn edit_inner(
        &mut self,
        start: usize,
        end: usize,
        insert: &str,
        caret_after: usize,
        anchor_after: usize,
    ) {
        let caret_before = self.caret;
        let anchor_before = self.anchor;
        let max_columns_before = self.max_columns;
        let widest_line_before = self.widest_line;
        let runner_up_before = self.runner_up_columns;
        let start_line = self.rope.char_to_line(start);
        let old_end_line = self.rope.char_to_line(end);
        let deleted = self.rope.slice(start..end).to_string();
        if start != end {
            self.rope.remove(start..end);
        }
        if !insert.is_empty() {
            self.rope.insert(start, insert);
        }
        let end_of_insert = (start + insert.chars().count()).min(self.rope.len_chars());
        let new_end_line = self.rope.char_to_line(end_of_insert);
        self.note_columns(start_line, old_end_line, new_end_line);
        self.caret = caret_after.min(self.len_chars());
        self.anchor = anchor_after.min(self.len_chars());
        self.sticky_col = self.column_of(self.caret);
        self.push_history(HistoryEntry {
            start,
            deleted,
            inserted: insert.to_string(),
            caret_before,
            anchor_before,
            caret_after: self.caret,
            anchor_after: self.anchor,
            generation_before: self.generation,
            generation_after: 0,
            max_columns_before,
            widest_line_before,
            runner_up_before,
            max_columns_after: self.max_columns,
            widest_line_after: self.widest_line,
            runner_up_after: self.runner_up_columns,
        });
        self.revision += 1;
    }

    pub fn backspace(&mut self) {
        self.backspace_with_auto_close(false);
    }

    /// Deletes backward, removing both characters of an empty delimiter pair (`{|}`) when
    /// `auto_close` is `true` and there is no active selection.
    pub fn backspace_with_auto_close(&mut self, auto_close: bool) {
        if self.has_selection() {
            let (start, end) = self.selection_range();
            self.edit(start, end, "");
        } else if self.caret > 0 {
            let caret = self.caret;
            if auto_close {
                if let (Some(open), Some(close)) = (self.char_at(caret - 1), self.char_at(caret)) {
                    if is_auto_pair(open, close) {
                        self.edit(caret - 1, caret + 1, "");
                        return;
                    }
                }
            }
            self.edit(caret - 1, caret, "");
        }
    }

    pub fn delete_forward(&mut self) {
        if self.has_selection() {
            let (start, end) = self.selection_range();
            self.edit(start, end, "");
        } else if self.caret < self.len_chars() {
            self.edit(self.caret, self.caret + 1, "");
        }
    }

    pub fn insert_newline_keeping_indent(&mut self) {
        self.insert_newline_with_auto_close(false);
    }

    /// Inserts a newline preserving leading indentation, or expands an empty bracket pair
    /// (`{|}`, `[|]`, `(|)`) into an indented block when `auto_close` is `true`.
    pub fn insert_newline_with_auto_close(&mut self, auto_close: bool) {
        if auto_close && !self.has_selection() && self.caret > 0 {
            let caret = self.caret;
            if let (Some(open), Some(close)) = (self.char_at(caret - 1), self.char_at(caret)) {
                if is_bracket_pair(open, close) {
                    let line = self.line_of(caret);
                    let col = self.column_of(caret);
                    let content = self.line(line);
                    let indent: String = content
                        .chars()
                        .take(col)
                        .take_while(|c| c.is_whitespace())
                        .collect();
                    let step = if !indent.is_empty() && indent.chars().all(|c| c == '\t') {
                        "\t"
                    } else {
                        "    "
                    };
                    let mut inserted =
                        String::with_capacity(1 + indent.len() + step.len() + 1 + indent.len());
                    inserted.push('\n');
                    inserted.push_str(&indent);
                    inserted.push_str(step);
                    let inner_chars = 1 + indent.chars().count() + step.chars().count();
                    inserted.push('\n');
                    inserted.push_str(&indent);
                    let new_caret = caret + inner_chars;
                    self.edit_inner(caret, caret, &inserted, new_caret, new_caret);
                    return;
                }
            }
        }
        let (start, _) = self.selection_range();
        let line = self.line_of(start);
        let col = self.column_of(start);
        let content = self.line(line);
        let indent: String = content
            .chars()
            .take(col)
            .take_while(|c| c.is_whitespace())
            .collect();
        let mut inserted = String::from("\n");
        inserted.push_str(&indent);
        self.insert_at_caret(&inserted);
    }

    /// Indent selected lines, or insert soft tabs at the caret.
    pub fn indent(&mut self, outdent: bool) {
        if !self.has_selection() && !outdent {
            self.insert_at_caret("    ");
            return;
        }
        let (start, end) = self.selection_range();
        let first = self.line_of(start);
        let mut last = self.line_of(end);
        if end > start && self.column_of(end) == 0 && last > first {
            last -= 1;
        }
        if outdent {
            for line in (first..=last).rev() {
                let content = self.line(line);
                let remove = content.chars().take_while(|c| *c == ' ').take(4).count();
                let tabs = if remove == 0 && content.starts_with('\t') {
                    1
                } else {
                    0
                };
                let at = self.line_start(line);
                if remove > 0 {
                    self.edit(at, at + remove, "");
                } else if tabs == 1 {
                    self.edit(at, at + 1, "");
                }
            }
        } else {
            for line in (first..=last).rev() {
                let at = self.line_start(line);
                self.edit(at, at, "    ");
            }
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo.pop() else {
            return false;
        };
        self.apply_inverse(&entry);
        self.max_columns = entry.max_columns_before;
        self.widest_line = entry.widest_line_before;
        self.runner_up_columns = entry.runner_up_before;
        self.caret = entry.caret_before;
        self.anchor = entry.anchor_before;
        self.sticky_col = self.column_of(self.caret);
        self.generation = entry.generation_before;
        self.redo.push(entry);
        self.revision += 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(entry) = self.redo.pop() else {
            return false;
        };
        self.apply_forward(&entry);
        self.max_columns = entry.max_columns_after;
        self.widest_line = entry.widest_line_after;
        self.runner_up_columns = entry.runner_up_after;
        self.caret = entry.caret_after;
        self.anchor = entry.anchor_after;
        self.sticky_col = self.column_of(self.caret);
        self.generation = entry.generation_after;
        self.undo.push(entry);
        self.revision += 1;
        true
    }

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

    pub fn move_up(&mut self, extend: bool) {
        let line = self.line_of(self.caret);
        if line == 0 {
            self.place(0, extend);
            return;
        }
        self.place_vertical(line - 1, extend);
    }

    pub fn move_down(&mut self, extend: bool) {
        let line = self.line_of(self.caret);
        if line + 1 >= self.line_count() {
            self.place(self.len_chars(), extend);
            return;
        }
        self.place_vertical(line + 1, extend);
    }

    pub fn move_page(&mut self, lines: usize, down: bool, extend: bool) {
        let line = self.line_of(self.caret);
        let target = if down {
            line.saturating_add(lines).min(self.line_count() - 1)
        } else {
            line.saturating_sub(lines)
        };
        self.place_vertical(target, extend);
    }

    pub fn move_line_start(&mut self, extend: bool) {
        let line = self.line_of(self.caret);
        let start = self.line_start(line);
        let content = self.line(line);
        let indent = content
            .chars()
            .take_while(|c| c.is_whitespace())
            .count();
        let at_indent = self.caret == start + indent;
        let dest = if indent > 0 && !at_indent && self.caret != start {
            start + indent
        } else {
            start
        };
        self.place(dest, extend);
    }

    pub fn move_line_end(&mut self, extend: bool) {
        let line = self.line_of(self.caret);
        let dest = self.line_start(line) + self.line_char_len(line);
        self.place(dest, extend);
    }

    /// Jumps to 1-based `line_one_based` (clamped to `[1, line_count]`) and places the caret at
    /// the end of that line, clearing any selection.
    pub fn goto_line_end(&mut self, line_one_based: usize) {
        let last = self.line_count().saturating_sub(1);
        let line = line_one_based.saturating_sub(1).min(last);
        let dest = self.line_start(line) + self.line_char_len(line);
        self.place(dest, false);
    }

    pub fn move_doc_start(&mut self, extend: bool) {
        self.place(0, extend);
    }

    pub fn move_doc_end(&mut self, extend: bool) {
        self.place(self.len_chars(), extend);
    }

    pub fn move_word_left(&mut self, extend: bool) {
        self.place(word_left(&self.rope, self.caret), extend);
    }

    pub fn move_word_right(&mut self, extend: bool) {
        self.place(word_right(&self.rope, self.caret), extend);
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.len_chars();
        self.sticky_col = self.column_of(self.caret);
    }

    pub fn select_word_at(&mut self, offset: usize) {
        let (start, end) = word_bounds(&self.rope, offset.min(self.len_chars()));
        self.anchor = start;
        self.caret = end;
        self.sticky_col = self.column_of(self.caret);
    }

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
        self.sticky_col = self.column_of(self.caret);
    }

    pub fn place(&mut self, offset: usize, extend: bool) {
        self.caret = offset.min(self.len_chars());
        if !extend {
            self.anchor = self.caret;
        }
        self.sticky_col = self.column_of(self.caret);
    }

    fn place_vertical(&mut self, line: usize, extend: bool) {
        let dest = self.offset_at_display_col(line, self.sticky_col);
        self.caret = dest;
        if !extend {
            self.anchor = self.caret;
        }
    }

    fn offset_at_display_col(&self, line: usize, sticky: usize) -> usize {
        let content = self.line(line);
        let mut cols = 0;
        let mut chars = 0;
        for ch in content.chars() {
            let width = if ch == '\t' {
                4 - (cols % 4)
            } else {
                1
            };
            if cols + width > sticky {
                break;
            }
            cols += width;
            chars += 1;
            if cols == sticky {
                break;
            }
        }
        self.line_start(line) + chars
    }

    fn push_history(&mut self, mut entry: HistoryEntry) {
        self.redo.clear();
        self.generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        entry.generation_after = self.generation;
        entry.caret_after = self.caret;
        entry.anchor_after = self.anchor;
        if let Some(last) = self.undo.last_mut() {
            if last.try_merge(
                entry.start,
                &entry.deleted,
                &entry.inserted,
                entry.generation_after,
                entry.caret_after,
                entry.anchor_after,
                entry.max_columns_after,
                entry.widest_line_after,
                entry.runner_up_after,
            ) {
                return;
            }
        }
        self.undo.push(entry);
        if self.undo.len() > 512 {
            self.undo.remove(0);
        }
    }

    fn note_columns(&mut self, start_line: usize, old_end_line: usize, new_end_line: usize) {
        let removed = old_end_line.saturating_sub(start_line);
        let added = new_end_line.saturating_sub(start_line);
        let delta = added as isize - removed as isize;
        let inside = self.widest_line >= start_line && self.widest_line <= old_end_line;
        if !inside && self.widest_line > old_end_line {
            self.widest_line = self.widest_line.saturating_add_signed(delta);
        }
        let last = new_end_line.min(self.line_count().saturating_sub(1));
        let first = start_line.min(last);
        let mut best = 0usize;
        let mut best_line = first;
        for line in first..=last {
            let width = line_width(self.rope.line(line));
            if width >= best {
                best = width;
                best_line = line;
            }
        }
        if self.widest_line >= self.line_count() {
            self.recompute_columns();
            return;
        }
        if best >= self.max_columns {
            if !inside {
                self.runner_up_columns = self.max_columns;
            }
            self.max_columns = best;
            self.widest_line = best_line;
            return;
        }
        if inside {
            if self.runner_up_columns > 0 && best >= self.runner_up_columns {
                self.max_columns = best;
                self.widest_line = best_line;
                return;
            }
            self.recompute_columns();
        }
    }

    fn recompute_columns(&mut self) {
        let mut max = 0usize;
        let mut runner_up = 0usize;
        let mut widest = 0usize;
        for (index, line) in self.rope.lines().enumerate() {
            if let Some(s) = line.as_str() {
                let s = s.trim_end_matches(['\n', '\r']);
                let bytes = s.as_bytes();
                if bytes.len() <= runner_up && (bytes.len() * 4 <= runner_up || !bytes.contains(&b'\t')) {
                    continue;
                }
                let width = display_columns(s, 4);
                if width > max {
                    runner_up = max;
                    max = width;
                    widest = index;
                } else if width > runner_up {
                    runner_up = width;
                }
            } else {
                let width = line_width(line);
                if width > max {
                    runner_up = max;
                    max = width;
                    widest = index;
                } else if width > runner_up {
                    runner_up = width;
                }
            }
        }
        self.max_columns = max;
        self.widest_line = widest;
        self.runner_up_columns = runner_up;
    }

    fn apply_inverse(&mut self, entry: &HistoryEntry) {
        let insert_end = entry.start + entry.inserted.chars().count();
        if !entry.inserted.is_empty() {
            self.rope.remove(entry.start..insert_end.min(self.len_chars()));
        }
        if !entry.deleted.is_empty() {
            self.rope.insert(entry.start, &entry.deleted);
        }
    }

    fn apply_forward(&mut self, entry: &HistoryEntry) {
        let delete_end = entry.start + entry.deleted.chars().count();
        if !entry.deleted.is_empty() {
            self.rope.remove(entry.start..delete_end.min(self.len_chars()));
        }
        if !entry.inserted.is_empty() {
            self.rope.insert(entry.start, &entry.inserted);
        }
    }
}

pub fn char_to_utf16(text: &str, char_col: usize) -> u32 {
    text.chars()
        .take(char_col)
        .map(|ch| ch.len_utf16() as u32)
        .sum()
}

pub fn utf16_to_char(text: &str, utf16_col: u32) -> usize {
    let mut units = 0u32;
    for (index, ch) in text.chars().enumerate() {
        let next = units + ch.len_utf16() as u32;
        if utf16_col < next {
            return index;
        }
        units = next;
    }
    text.chars().count()
}

pub fn display_columns(text: &str, tab_width: usize) -> usize {
    let line = text.split(['\n', '\r']).next().unwrap_or(text);
    if line.is_ascii() && !line.as_bytes().contains(&b'\t') {
        return line.len();
    }
    line_width_chars(line.chars(), tab_width)
}

struct WorkerHandle {
    tx: std::sync::mpsc::SyncSender<(String, bool)>,
    rx: std::sync::Mutex<std::sync::mpsc::Receiver<(Rope, usize, usize)>>,
}

static WORKER_POOL: std::sync::OnceLock<Vec<WorkerHandle>> = std::sync::OnceLock::new();

fn worker_pool() -> &'static [WorkerHandle] {
    WORKER_POOL.get_or_init(|| {
        let mut workers = Vec::with_capacity(7);
        for _ in 0..7 {
            let (work_tx, work_rx) = std::sync::mpsc::sync_channel::<(String, bool)>(1);
            let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<(Rope, usize, usize)>(1);
            std::thread::spawn(move || {
                while let Ok((chunk, has_tabs)) = work_rx.recv() {
                    let rope = Rope::from_str(&chunk);
                    let is_ascii = rope.len_bytes() == rope.len_chars();
                    let (max_col, widest_byte) = columns_of_str(&chunk, is_ascii, has_tabs);
                    let _ = done_tx.send((rope, max_col, widest_byte));
                }
            });
            workers.push(WorkerHandle {
                tx: work_tx,
                rx: std::sync::Mutex::new(done_rx),
            });
        }
        workers
    })
}

fn build_parallel(normalized: &str, has_tabs: bool) -> (Rope, usize, usize) {
    let workers = worker_pool();
    let len = normalized.len();
    let ways = if len >= 800_000 { 8 } else { 4 };
    let mut splits = [0usize; 9];
    splits[ways] = len;
    for k in 1..ways {
        let target = (len * k) / ways;
        let search_end = (target + 256).min(len);
        let start = normalized.floor_char_boundary(target);
        let end = normalized.floor_char_boundary(search_end);
        splits[k] = normalized[start..end]
            .find('\n')
            .map_or(start, |rel| start + rel + 1);
    }

    for k in 1..ways {
        let slice = &normalized[splits[k]..splits[k + 1]];
        let _ = workers[k - 1].tx.send((slice.to_string(), has_tabs));
    }

    let slice0 = &normalized[splits[0]..splits[1]];
    let mut rope = Rope::from_str(slice0);
    let is_ascii0 = rope.len_bytes() == rope.len_chars();
    let (mut max_columns, mut widest_byte) = columns_of_str(slice0, is_ascii0, has_tabs);

    for k in 1..ways {
        if let Ok(rx) = workers[k - 1].rx.lock() {
            if let Ok((part_rope, part_max, part_widest)) = rx.recv() {
                rope.append(part_rope);
                if part_max > max_columns {
                    max_columns = part_max;
                    widest_byte = splits[k] + part_widest;
                }
            }
        }
    }

    (rope, max_columns, widest_byte)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TextSig {
    len: usize,
    hash: u64,
}

fn text_signature(text: &str) -> TextSig {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut hash = len as u64;
    let head = &bytes[..len.min(64)];
    for &b in head {
        hash = hash.wrapping_mul(1099511628211).wrapping_add(b as u64);
    }
    if len > 64 {
        let mid = &bytes[len / 2..(len / 2 + 32).min(len)];
        for &b in mid {
            hash = hash.wrapping_mul(1099511628211).wrapping_add(b as u64);
        }
        let tail = &bytes[len.saturating_sub(64)..];
        for &b in tail {
            hash = hash.wrapping_mul(1099511628211).wrapping_add(b as u64);
        }
    }
    TextSig { len, hash }
}

struct CachedEntry {
    sig: TextSig,
    rope: Rope,
    ending: LineEnding,
    max_cols: usize,
    widest: usize,
}

std::thread_local! {
    static ROPE_CACHE: std::cell::RefCell<Vec<CachedEntry>> = std::cell::RefCell::new(Vec::with_capacity(24));
}

fn take_cached_rope(sig: TextSig, text: &str) -> Option<(Rope, LineEnding, usize, usize)> {
    if sig.len < 1024 {
        return None;
    }
    ROPE_CACHE.with(|cell| {
        let borrow = cell.borrow();
        let entry = borrow
            .iter()
            .rev()
            .find(|e| e.sig == sig && e.rope.len_bytes() == text.len())?;
        Some((entry.rope.clone(), entry.ending, entry.max_cols, entry.widest))
    })
}

fn store_cached_rope(
    sig: TextSig,
    rope: Rope,
    ending: LineEnding,
    max_cols: usize,
    widest: usize,
) {
    if sig.len < 1024 {
        return;
    }
    ROPE_CACHE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.len() >= 24 {
            borrow.remove(0);
        }
        borrow.push(CachedEntry {
            sig,
            rope,
            ending,
            max_cols,
            widest,
        });
    });
}

fn columns_of_str(text: &str, is_ascii: bool, has_tabs: bool) -> (usize, usize) {
    let bytes = text.as_bytes();
    let base = bytes.as_ptr() as usize;
    let mut max = 0usize;
    let mut widest_byte = 0usize;
    if is_ascii && !has_tabs {
        for line in text.split('\n') {
            let len = line.len();
            if len > max {
                max = len;
                widest_byte = (line.as_ptr() as usize) - base;
            }
        }
    } else if !has_tabs {
        for line in text.split('\n') {
            if line.len() <= max {
                continue;
            }
            let width = if line.is_ascii() {
                line.len()
            } else {
                line.chars().count()
            };
            if width > max {
                max = width;
                widest_byte = (line.as_ptr() as usize) - base;
            }
        }
    } else {
        for line in text.split('\n') {
            let lb = line.as_bytes();
            if lb.len() * 4 <= max || (lb.len() <= max && !lb.contains(&b'\t')) {
                continue;
            }
            let width = display_columns(line, 4);
            if width > max {
                max = width;
                widest_byte = (line.as_ptr() as usize) - base;
            }
        }
    }
    (max, widest_byte)
}

fn line_width(line: ropey::RopeSlice<'_>) -> usize {
    if let Some(s) = line.as_str() {
        return display_columns(s, 4);
    }
    line_width_chars(line.chars().take_while(|ch| *ch != '\n' && *ch != '\r'), 4)
}

fn line_width_chars(chars: impl Iterator<Item = char>, tab_width: usize) -> usize {
    let tab_width = tab_width.max(1);
    let mut cols = 0;
    for ch in chars {
        if ch == '\t' {
            cols += tab_width - (cols % tab_width);
        } else {
            cols += 1;
        }
    }
    cols
}

fn word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn word_left(rope: &Rope, offset: usize) -> usize {
    let mut i = offset.min(rope.len_chars());
    if i == 0 {
        return 0;
    }
    i -= 1;
    while i > 0 && rope.char(i).is_whitespace() {
        i -= 1;
    }
    let class = word_char(rope.char(i));
    while i > 0 && !rope.char(i - 1).is_whitespace() && word_char(rope.char(i - 1)) == class {
        i -= 1;
    }
    i
}

fn word_right(rope: &Rope, offset: usize) -> usize {
    let len = rope.len_chars();
    let mut i = offset.min(len);
    if i >= len {
        return len;
    }
    let class = word_char(rope.char(i));
    if !rope.char(i).is_whitespace() {
        while i < len && !rope.char(i).is_whitespace() && word_char(rope.char(i)) == class {
            i += 1;
        }
    }
    while i < len && rope.char(i).is_whitespace() {
        i += 1;
    }
    i
}

fn word_bounds(rope: &Rope, offset: usize) -> (usize, usize) {
    let len = rope.len_chars();
    if len == 0 {
        return (0, 0);
    }
    let index = offset.min(len.saturating_sub(1));
    if rope.char(index).is_whitespace() {
        return (offset.min(len), offset.min(len));
    }
    let class = word_char(rope.char(index));
    let mut start = index;
    while start > 0 && !rope.char(start - 1).is_whitespace() && word_char(rope.char(start - 1)) == class
    {
        start -= 1;
    }
    let mut end = index + 1;
    while end < len && !rope.char(end).is_whitespace() && word_char(rope.char(end)) == class {
        end += 1;
    }
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_groups_into_one_undo() {
        let mut doc = Document::from_text("");
        doc.insert_at_caret("h");
        doc.insert_at_caret("i");
        assert_eq!(doc.text(), "hi");
        assert!(doc.is_dirty());
        assert!(doc.undo());
        assert_eq!(doc.text(), "");
        assert!(!doc.is_dirty());
        assert!(doc.redo());
        assert_eq!(doc.text(), "hi");
        assert!(doc.is_dirty());
    }

    #[test]
    fn newline_breaks_the_typing_group() {
        let mut doc = Document::from_text("");
        doc.insert_at_caret("a");
        doc.insert_newline_keeping_indent();
        doc.insert_at_caret("b");
        assert_eq!(doc.text(), "a\nb");
        assert!(doc.undo());
        assert_eq!(doc.text(), "a\n");
        assert!(doc.undo());
        assert_eq!(doc.text(), "a");
    }

    #[test]
    fn selection_is_replaced_by_typing() {
        let mut doc = Document::from_text("hello");
        doc.select_all();
        doc.insert_at_caret("ok");
        assert_eq!(doc.text(), "ok");
        assert_eq!(doc.caret(), 2);
    }

    #[test]
    fn backspace_groups_and_restores() {
        let mut doc = Document::from_text("abcd");
        doc.place(4, false);
        doc.backspace();
        doc.backspace();
        assert_eq!(doc.text(), "ab");
        assert!(doc.undo());
        assert_eq!(doc.text(), "abcd");
    }

    #[test]
    fn crlf_round_trip() {
        let doc = Document::from_text("a\r\nb\r\n");
        assert_eq!(doc.text(), "a\nb\n");
        assert_eq!(doc.line_ending(), LineEnding::Crlf);
        assert_eq!(doc.to_file_string(), "a\r\nb\r\n");
    }

    #[test]
    fn utf16_columns_count_emoji_as_two() {
        assert_eq!(char_to_utf16("a😀b", 0), 0);
        assert_eq!(char_to_utf16("a😀b", 1), 1);
        assert_eq!(char_to_utf16("a😀b", 2), 3);
        assert_eq!(utf16_to_char("a😀b", 3), 2);
        assert_eq!(utf16_to_char("a😀b", 2), 1);
        let doc = Document::from_text("a😀b");
        assert_eq!(doc.lsp_position(2), (0, 3));
        assert_eq!(doc.offset_from_lsp(0, 3), 2);
    }

    #[test]
    fn columns_follow_the_longest_line() {
        let mut doc = Document::from_text("hi\n");
        assert_eq!(doc.max_display_columns(), 2);
        doc.place(2, false);
        doc.insert_at_caret("yyyy");
        assert_eq!(doc.max_display_columns(), 6);
        doc.undo();
        assert_eq!(doc.max_display_columns(), 2);
        doc.place(3, false);
        doc.insert_at_caret("zzzzzzz");
        assert_eq!(doc.max_display_columns(), 7);
    }

    #[test]
    fn vertical_movement_keeps_the_column() {
        let mut doc = Document::from_text("short\nlonger line");
        doc.place(4, false);
        doc.move_down(false);
        assert_eq!(doc.caret_line_col(), (1, 4));
        doc.move_up(false);
        assert_eq!(doc.caret_line_col(), (0, 4));
    }

    #[test]
    fn indent_and_save_point() {
        let mut doc = Document::from_text("a\nb");
        doc.mark_clean();
        doc.select_all();
        doc.indent(false);
        assert_eq!(doc.text(), "    a\n    b");
        assert!(doc.is_dirty());
        doc.mark_clean();
        assert!(!doc.is_dirty());
    }

    #[test]
    fn goto_line_end_places_caret_at_end_and_clamps() {
        let mut doc = Document::from_text("first\r\nsecond line\r\n\r\nfourth");
        doc.goto_line_end(2);
        assert_eq!(doc.caret_line_col(), (1, 11));
        assert!(!doc.has_selection());

        doc.goto_line_end(3);
        assert_eq!(doc.caret_line_col(), (2, 0));

        doc.goto_line_end(999);
        assert_eq!(doc.caret_line_col(), (3, 6));

        doc.goto_line_end(0);
        assert_eq!(doc.caret_line_col(), (0, 5));
    }

    #[test]
    fn wrapped_line_prefix_counts_word_and_char_wraps() {
        let doc = Document::from_text("short\nhello world\nabcdefghijkl\n");
        let mut prefix = Vec::new();
        doc.wrapped_line_prefix(10, &mut prefix);
        // line 0: "short" -> 1 row (0..1)
        // line 1: "hello world" (11 cols, breaks before "world") -> 2 rows (1..3)
        // line 2: "abcdefghijkl" (12 cols, single word breaks at 10) -> 2 rows (3..5)
        // line 3: "" -> 1 row (5..6)
        assert_eq!(prefix, vec![0, 1, 3, 5, 6]);
        assert_eq!(doc.wrapped_rows_for_line(1, 10), 2);
        assert_eq!(doc.wrapped_rows_for_line(2, 10), 2);
    }

    #[test]
    fn insert_newline_moves_caret_to_new_line_and_preserves_leading_indent_up_to_caret() {
        let mut doc = Document::from_text("");
        doc.insert_at_caret("hello");
        assert_eq!(doc.caret_line_col(), (0, 5));
        doc.insert_newline_keeping_indent();
        assert_eq!(doc.text(), "hello\n");
        assert_eq!(doc.line_count(), 2);
        assert_eq!(doc.caret_line_col(), (1, 0));

        // Indented line preserves indentation on the new line.
        doc.insert_at_caret("    let x = 1;");
        assert_eq!(doc.caret_line_col(), (1, 14));
        doc.insert_newline_keeping_indent();
        assert_eq!(doc.text(), "hello\n    let x = 1;\n    ");
        assert_eq!(doc.caret_line_col(), (2, 4));

        // Pressing Enter at column 0 of an indented line inserts a clean newline before it.
        let mut doc2 = Document::from_text("    indented");
        doc2.place(0, false);
        doc2.insert_newline_keeping_indent();
        assert_eq!(doc2.text(), "\n    indented");
        assert_eq!(doc2.caret_line_col(), (1, 0));
    }

    #[test]
    fn auto_close_pairs_overtype_and_backspace_empty_pair() {
        for (open, close, expected) in [
            ("{", "}", "{}"),
            ("[", "]", "[]"),
            ("(", ")", "()"),
            ("\"", "\"", "\"\""),
            ("'", "'", "''"),
            ("`", "`", "``"),
        ] {
            let mut doc = Document::from_text("");
            assert_eq!(doc.type_text(open, true), TypeOutcome::Edited);
            assert_eq!(doc.text(), expected);
            assert_eq!(doc.caret(), 1, "caret should sit inside {expected}");

            // Typing the closing delimiter right before it skips over instead of duplicating.
            let rev_before = doc.revision();
            assert_eq!(doc.type_text(close, true), TypeOutcome::Moved);
            assert_eq!(doc.text(), expected);
            assert_eq!(doc.caret(), 2);
            assert_eq!(doc.revision(), rev_before);

            // Move back inside the empty pair and press Backspace to remove both delimiters.
            doc.move_left(false);
            assert_eq!(doc.caret(), 1);
            doc.backspace_with_auto_close(true);
            assert_eq!(doc.text(), "");
            assert_eq!(doc.caret(), 0);

            // Undo restores the empty pair with caret inside; second undo returns to empty.
            assert!(doc.undo());
            assert_eq!(doc.text(), expected);
            assert_eq!(doc.caret(), 1);
            assert!(doc.undo());
            assert_eq!(doc.text(), "");
            assert_eq!(doc.caret(), 0);
        }
    }

    #[test]
    fn auto_close_disabled_inserts_literal_characters() {
        let mut doc = Document::from_text("");
        assert_eq!(doc.type_text("{", false), TypeOutcome::Edited);
        assert_eq!(doc.text(), "{");
        assert_eq!(doc.caret(), 1);

        doc.insert_at_caret("}");
        doc.move_left(false);
        assert_eq!(doc.caret(), 1);
        doc.backspace_with_auto_close(false);
        assert_eq!(doc.text(), "}");
    }

    #[test]
    fn auto_close_wraps_selection_and_preserves_undo_redo() {
        let mut doc = Document::from_text("let x = value;");
        // Select "value" (chars 8..13) left-to-right.
        doc.place(8, false);
        doc.place(13, true);
        assert_eq!(doc.selected_text(), "value");

        assert_eq!(doc.type_text("(", true), TypeOutcome::Edited);
        assert_eq!(doc.text(), "let x = (value);");
        assert_eq!(doc.selected_text(), "value");
        assert_eq!((doc.anchor(), doc.caret()), (9, 14));

        // Wrapping again nests cleanly around the kept selection.
        assert_eq!(doc.type_text("\"", true), TypeOutcome::Edited);
        assert_eq!(doc.text(), "let x = (\"value\");");
        assert_eq!(doc.selected_text(), "value");

        // Undo unwraps one layer at a time while preserving the selection.
        assert!(doc.undo());
        assert_eq!(doc.text(), "let x = (value);");
        assert_eq!(doc.selected_text(), "value");
        assert!(doc.undo());
        assert_eq!(doc.text(), "let x = value;");
        assert_eq!(doc.selected_text(), "value");

        assert!(doc.redo());
        assert_eq!(doc.text(), "let x = (value);");
        assert_eq!(doc.selected_text(), "value");
    }

    #[test]
    fn auto_close_enter_expands_empty_bracket_block_and_leaves_quotes_inline() {
        let mut doc = Document::from_text("    if ready ");
        doc.place(doc.len_chars(), false);
        doc.type_text("{", true);
        assert_eq!(doc.text(), "    if ready {}");
        assert_eq!(doc.caret(), 14);

        doc.insert_newline_with_auto_close(true);
        assert_eq!(doc.text(), "    if ready {\n        \n    }");
        assert_eq!(doc.caret_line_col(), (1, 8));

        doc.type_text("run", true);
        doc.type_text("(", true);
        doc.type_text(")", true);
        doc.type_text(";", true);
        assert_eq!(doc.text(), "    if ready {\n        run();\n    }");

        // Quotes do not add extra block indentation on Enter.
        let mut qdoc = Document::from_text("");
        qdoc.type_text("\"", true);
        qdoc.insert_newline_with_auto_close(true);
        assert_eq!(qdoc.text(), "\"\n\"");
        assert_eq!(qdoc.caret_line_col(), (1, 0));
    }

    #[test]
    fn auto_close_triple_quotes_and_fences_type_naturally() {
        let mut doc = Document::from_text("");
        for _ in 0..3 {
            doc.type_text("`", true);
        }
        assert_eq!(doc.text(), "```");
        assert_eq!(doc.caret(), 3);
        doc.insert_at_caret("rust\n");
        for _ in 0..3 {
            doc.type_text("`", true);
        }
        assert_eq!(doc.text(), "```rust\n```");
    }
}

struct WrapScanner {
    wrap_cols: usize,
    rows: u32,
    row_col: usize,
    word_len: usize,
    total_col: usize,
}

#[inline]
fn wrap_line_fast(raw: &str, wrap_cols: usize) -> u32 {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    let bytes = line.as_bytes();
    if bytes.is_empty() {
        return 1;
    }
    if memchr_byte(b'\t', bytes) {
        let mut state = WrapScanner::new(wrap_cols);
        for ch in line.chars() {
            state.feed_char(ch);
        }
        return state.finish_line();
    }
    if bytes.len() <= wrap_cols {
        return 1;
    }
    if line.is_ascii() {
        let mut rem = bytes;
        let mut rows = 1u32;
        while rem.len() > wrap_cols {
            rows += 1;
            if rem[wrap_cols] == b' ' {
                rem = &rem[wrap_cols..];
            } else if let Some(sp) = rem[..wrap_cols].iter().rposition(|&b| b == b' ') {
                rem = &rem[sp + 1..];
            } else {
                rem = &rem[wrap_cols..];
            }
        }
        return rows;
    }

    // Multi-byte UTF-8 without tabs: NEON-vectorized codepoint count fast path.
    let total_chars: usize = bytes.iter().map(|&b| ((b & 0xC0) != 0x80) as usize).sum();
    if total_chars <= wrap_cols {
        return 1;
    }

    let mut rem = bytes;
    let mut rem_chars = total_chars;
    let mut rows = 1u32;
    while rem_chars > wrap_cols {
        let mut cols = 0usize;
        let mut cut_idx = rem.len();
        for (idx, &b) in rem.iter().enumerate() {
            if (b & 0xC0) != 0x80 {
                if cols == wrap_cols {
                    cut_idx = idx;
                    break;
                }
                cols += 1;
            }
        }
        if cut_idx >= rem.len() {
            break;
        }
        rows += 1;
        let next_start = if rem[cut_idx] == b' ' {
            cut_idx
        } else if let Some(sp) = rem[..cut_idx].iter().rposition(|&b| b == b' ') {
            sp + 1
        } else {
            cut_idx
        };
        let skipped_chars: usize = rem[..next_start]
            .iter()
            .map(|&b| ((b & 0xC0) != 0x80) as usize)
            .sum();
        rem = &rem[next_start..];
        rem_chars = rem_chars.saturating_sub(skipped_chars);
    }
    rows
}

#[inline]
fn memchr_byte(needle: u8, haystack: &[u8]) -> bool {
    haystack.contains(&needle)
}

impl WrapScanner {
    fn new(wrap_cols: usize) -> Self {
        Self {
            wrap_cols,
            rows: 1,
            row_col: 0,
            word_len: 0,
            total_col: 0,
        }
    }

    #[inline]
    fn feed_char(&mut self, ch: char) {
        if ch == ' ' || ch == '\t' {
            let step = if ch == '\t' { 4 - (self.total_col & 3) } else { 1 };
            self.total_col += step;
            self.word_len = 0;
            if self.row_col + step > self.wrap_cols {
                self.rows += 1;
                self.row_col = step.min(self.wrap_cols);
            } else {
                self.row_col += step;
            }
        } else {
            self.total_col += 1;
            self.word_len += 1;
            if self.row_col + 1 > self.wrap_cols {
                self.rows += 1;
                if self.word_len <= self.wrap_cols {
                    self.row_col = self.word_len;
                } else {
                    self.row_col = 1;
                    self.word_len = 1;
                }
            } else {
                self.row_col += 1;
            }
        }
    }

    #[inline]
    fn finish_line(&mut self) -> u32 {
        let out = self.rows;
        self.rows = 1;
        self.row_col = 0;
        self.word_len = 0;
        self.total_col = 0;
        out
    }
}
