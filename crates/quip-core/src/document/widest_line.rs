//! Incremental upkeep of the widest-line width, which sizes the editor's
//! horizontal scroll area.
//!
//! An edit only re-measures the lines it touched. A full rescan happens only
//! when the widest line itself shrank below the remembered runner-up, which
//! is rare while typing.

use super::Document;
use crate::columns::{display_columns, rope_line_display_width, TAB_WIDTH};

impl Document {
    /// Updates `self.widest` after lines `first_line..=old_last_line` were
    /// replaced by `first_line..=new_last_line`.
    pub(super) fn update_widest_line_after_edit(
        &mut self,
        first_line: usize,
        old_last_line: usize,
        new_last_line: usize,
    ) {
        let removed_lines = old_last_line.saturating_sub(first_line);
        let added_lines = new_last_line.saturating_sub(first_line);
        let line_delta = added_lines as isize - removed_lines as isize;
        let widest_was_edited = self.widest.line >= first_line && self.widest.line <= old_last_line;
        if !widest_was_edited && self.widest.line > old_last_line {
            self.widest.line = self.widest.line.saturating_add_signed(line_delta);
        }

        let last_edited = new_last_line.min(self.line_count().saturating_sub(1));
        let first_edited = first_line.min(last_edited);
        let mut widest_edited_columns = 0usize;
        let mut widest_edited_line = first_edited;
        for line in first_edited..=last_edited {
            let width = rope_line_display_width(self.rope.line(line));
            if width >= widest_edited_columns {
                widest_edited_columns = width;
                widest_edited_line = line;
            }
        }

        if self.widest.line >= self.line_count() {
            self.rescan_widest_line();
            return;
        }
        if widest_edited_columns >= self.widest.columns {
            if !widest_was_edited {
                self.widest.runner_up_columns = self.widest.columns;
            }
            self.widest.columns = widest_edited_columns;
            self.widest.line = widest_edited_line;
            return;
        }
        if widest_was_edited {
            let still_beats_runner_up = self.widest.runner_up_columns > 0
                && widest_edited_columns >= self.widest.runner_up_columns;
            if still_beats_runner_up {
                self.widest.columns = widest_edited_columns;
                self.widest.line = widest_edited_line;
                return;
            }
            self.rescan_widest_line();
        }
    }

    /// Full O(file) measurement of the widest and second-widest lines.
    fn rescan_widest_line(&mut self) {
        let mut widest_columns = 0usize;
        let mut runner_up_columns = 0usize;
        let mut widest_line = 0usize;
        for (line_index, line) in self.rope.lines().enumerate() {
            let width = if let Some(contiguous) = line.as_str() {
                let text = contiguous.trim_end_matches(['\n', '\r']);
                let bytes = text.as_bytes();
                let cannot_beat_runner_up = bytes.len() <= runner_up_columns
                    && (bytes.len() * TAB_WIDTH <= runner_up_columns || !bytes.contains(&b'\t'));
                if cannot_beat_runner_up {
                    continue;
                }
                display_columns(text, TAB_WIDTH)
            } else {
                rope_line_display_width(line)
            };
            if width > widest_columns {
                runner_up_columns = widest_columns;
                widest_columns = width;
                widest_line = line_index;
            } else if width > runner_up_columns {
                runner_up_columns = width;
            }
        }
        self.widest.columns = widest_columns;
        self.widest.line = widest_line;
        self.widest.runner_up_columns = runner_up_columns;
    }
}
