//! Display-width measurement.
//!
//! The editor is monospace and treats every char as one column except tab,
//! which advances to the next multiple of [`TAB_WIDTH`]. East Asian wide
//! characters are deliberately not special-cased; the width is only used for
//! horizontal scroll extent and soft-wrap, where "approximately right" is fine.

use ropey::RopeSlice;

/// Columns per tab stop. Shared with caret placement and soft wrap so all
/// three agree on where a tab ends.
pub(crate) const TAB_WIDTH: usize = 4;

/// Display columns of the first line of `text` with tab stops every
/// `tab_width` columns.
///
/// Pure ASCII without tabs is the common case and returns the byte length
/// without decoding.
pub fn display_columns(text: &str, tab_width: usize) -> usize {
    let first_line = text.split(['\n', '\r']).next().unwrap_or(text);
    if first_line.is_ascii() && !first_line.as_bytes().contains(&b'\t') {
        return first_line.len();
    }
    display_width_of_chars(first_line.chars(), tab_width)
}

/// Display columns of a rope line, ignoring its trailing line break.
///
/// Uses the contiguous `&str` fast path when the line sits in one rope chunk.
pub(crate) fn rope_line_display_width(line: RopeSlice<'_>) -> usize {
    if let Some(contiguous) = line.as_str() {
        return display_columns(contiguous, TAB_WIDTH);
    }
    display_width_of_chars(
        line.chars().take_while(|ch| *ch != '\n' && *ch != '\r'),
        TAB_WIDTH,
    )
}

/// Display columns of a char sequence that contains no line breaks.
pub(crate) fn display_width_of_chars(chars: impl Iterator<Item = char>, tab_width: usize) -> usize {
    let tab_width = tab_width.max(1);
    let mut columns = 0;
    for ch in chars {
        if ch == '\t' {
            columns += tab_width - (columns % tab_width);
        } else {
            columns += 1;
        }
    }
    columns
}

/// Finds the widest line in `\n`-separated `text`.
///
/// Returns `(widest_columns, byte_offset_of_that_line)`. The caller passes
/// what it already knows about the text (`is_ascii`, `has_tabs`) so the scan
/// can pick the cheapest strategy:
///
/// - ASCII without tabs: line byte length is the width.
/// - Non-ASCII without tabs: count chars, but skip lines whose byte length
///   cannot beat the current maximum (chars ≤ bytes).
/// - With tabs: full measurement, skipping lines that cannot win even if
///   every byte were a tab.
///
/// Loading runs this over every byte of the file, so it is kept branch-light.
pub(crate) fn widest_line_in_str(text: &str, is_ascii: bool, has_tabs: bool) -> (usize, usize) {
    let text_start = text.as_ptr() as usize;
    let byte_offset_of = |line: &str| (line.as_ptr() as usize) - text_start;
    let mut widest_columns = 0usize;
    let mut widest_byte = 0usize;

    if is_ascii && !has_tabs {
        for line in text.split('\n') {
            if line.len() > widest_columns {
                widest_columns = line.len();
                widest_byte = byte_offset_of(line);
            }
        }
    } else if !has_tabs {
        for line in text.split('\n') {
            if line.len() <= widest_columns {
                continue;
            }
            let width = if line.is_ascii() {
                line.len()
            } else {
                line.chars().count()
            };
            if width > widest_columns {
                widest_columns = width;
                widest_byte = byte_offset_of(line);
            }
        }
    } else {
        for line in text.split('\n') {
            let line_bytes = line.as_bytes();
            let cannot_win_even_if_all_tabs = line_bytes.len() * TAB_WIDTH <= widest_columns;
            let cannot_win_without_tabs =
                line_bytes.len() <= widest_columns && !line_bytes.contains(&b'\t');
            if cannot_win_even_if_all_tabs || cannot_win_without_tabs {
                continue;
            }
            let width = display_columns(line, TAB_WIDTH);
            if width > widest_columns {
                widest_columns = width;
                widest_byte = byte_offset_of(line);
            }
        }
    }
    (widest_columns, widest_byte)
}
