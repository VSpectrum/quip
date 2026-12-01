//! Soft-wrap row counts over the whole buffer and for single lines.

use super::Document;
use crate::wrap::{count_wrapped_rows, WrapScanner};

impl Document {
    /// Computes cumulative visual row offsets (`len == line_count() + 1`) when word-wrapped
    /// at `wrap_cols` monospace columns, without heap-allocating per-line strings.
    ///
    /// `prefix_out[line]` is the first visual row of `line`; the last element
    /// is the total row count. The vector is reused across calls so steady
    /// frames do not allocate.
    ///
    /// When no line is wider than `wrap_cols` every line is one row and the
    /// buffer is not scanned at all.
    pub fn wrapped_line_prefix(&self, wrap_cols: usize, prefix_out: &mut Vec<u32>) {
        let wrap_cols = wrap_cols.max(1);
        let line_count = self.line_count();
        prefix_out.clear();
        prefix_out.reserve(line_count + 1);
        if self.widest.columns <= wrap_cols {
            prefix_out.extend((0..=line_count).map(|line| line as u32));
            return;
        }

        prefix_out.push(0);
        let mut total_rows = 0u32;
        // Holds the start of a line whose text spans a rope chunk boundary.
        let mut partial_line = String::new();
        for chunk in self.rope.chunks() {
            let mut pieces = chunk.split('\n');
            let Some(first_piece) = pieces.next() else {
                continue;
            };
            let Some(second_piece) = pieces.next() else {
                partial_line.push_str(first_piece);
                continue;
            };
            if partial_line.is_empty() {
                total_rows += count_wrapped_rows(first_piece, wrap_cols);
            } else {
                partial_line.push_str(first_piece);
                total_rows += count_wrapped_rows(&partial_line, wrap_cols);
                partial_line.clear();
            }
            prefix_out.push(total_rows);

            let mut complete_line = second_piece;
            for next_piece in pieces {
                total_rows += count_wrapped_rows(complete_line, wrap_cols);
                prefix_out.push(total_rows);
                complete_line = next_piece;
            }
            partial_line.push_str(complete_line);
        }
        total_rows += count_wrapped_rows(&partial_line, wrap_cols);
        prefix_out.push(total_rows);
        prefix_out.resize(line_count + 1, total_rows);
    }

    /// Computes the wrapped visual row count for a single 0-based `line` at `wrap_cols` columns.
    pub fn wrapped_rows_for_line(&self, line: usize, wrap_cols: usize) -> u32 {
        if line >= self.line_count() {
            return 1;
        }
        let wrap_cols = wrap_cols.max(1);
        let line_slice = self.rope.line(line);
        if let Some(contiguous) = line_slice.as_str() {
            let without_break = contiguous.strip_suffix('\n').unwrap_or(contiguous);
            return count_wrapped_rows(without_break, wrap_cols);
        }
        let mut scanner = WrapScanner::new(wrap_cols);
        for ch in line_slice.chars().filter(|ch| *ch != '\n' && *ch != '\r') {
            scanner.feed_char(ch);
        }
        scanner.finish_line()
    }
}
