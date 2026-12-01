//! Soft-wrap row counting.
//!
//! Wrapping breaks after the last space that fits in `wrap_columns`; a word
//! longer than the row is split mid-word. Only row *counts* are computed here
//! — the editor uses them to build a line → visual-row prefix table without
//! allocating per-line strings. Row geometry for painting is done by the GUI.

use crate::columns::TAB_WIDTH;

/// Number of visual rows `raw` (one line, optionally ending in `\r`) occupies
/// when wrapped at `wrap_columns`.
///
/// Three fast paths, chosen per line:
///
/// - Lines with tabs go through the general [`WrapScanner`].
/// - ASCII lines scan bytes for the break space.
/// - Other UTF-8 counts code points by skipping continuation bytes
///   (`0b10xx_xxxx`), which the compiler vectorizes.
#[inline]
pub(crate) fn count_wrapped_rows(raw: &str, wrap_columns: usize) -> u32 {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    let bytes = line.as_bytes();
    if bytes.is_empty() {
        return 1;
    }
    if bytes.contains(&b'\t') {
        let mut scanner = WrapScanner::new(wrap_columns);
        for ch in line.chars() {
            scanner.feed_char(ch);
        }
        return scanner.finish_line();
    }
    if bytes.len() <= wrap_columns {
        return 1;
    }
    if line.is_ascii() {
        return count_ascii_rows(bytes, wrap_columns);
    }
    count_utf8_rows(bytes, wrap_columns)
}

/// Row count for a tab-free ASCII line where one byte is one column.
fn count_ascii_rows(bytes: &[u8], wrap_columns: usize) -> u32 {
    let mut remaining = bytes;
    let mut rows = 1u32;
    while remaining.len() > wrap_columns {
        rows += 1;
        remaining = if remaining[wrap_columns] == b' ' {
            &remaining[wrap_columns..]
        } else if let Some(space) = remaining[..wrap_columns].iter().rposition(|&b| b == b' ') {
            &remaining[space + 1..]
        } else {
            &remaining[wrap_columns..]
        };
    }
    rows
}

#[inline]
fn is_char_start(byte: u8) -> bool {
    (byte & 0xC0) != 0x80
}

fn count_char_starts(bytes: &[u8]) -> usize {
    bytes.iter().map(|&b| is_char_start(b) as usize).sum()
}

/// Row count for a tab-free multi-byte UTF-8 line where one char is one column.
fn count_utf8_rows(bytes: &[u8], wrap_columns: usize) -> u32 {
    let total_chars = count_char_starts(bytes);
    if total_chars <= wrap_columns {
        return 1;
    }

    let mut remaining = bytes;
    let mut remaining_chars = total_chars;
    let mut rows = 1u32;
    while remaining_chars > wrap_columns {
        let mut columns = 0usize;
        let mut cut_byte = remaining.len();
        for (byte_index, &byte) in remaining.iter().enumerate() {
            if is_char_start(byte) {
                if columns == wrap_columns {
                    cut_byte = byte_index;
                    break;
                }
                columns += 1;
            }
        }
        if cut_byte >= remaining.len() {
            break;
        }
        rows += 1;
        let next_row_start = if remaining[cut_byte] == b' ' {
            cut_byte
        } else if let Some(space) = remaining[..cut_byte].iter().rposition(|&b| b == b' ') {
            space + 1
        } else {
            cut_byte
        };
        remaining_chars = remaining_chars.saturating_sub(count_char_starts(&remaining[..next_row_start]));
        remaining = &remaining[next_row_start..];
    }
    rows
}

/// Char-at-a-time wrap state machine for lines that need tab expansion or
/// span several rope chunks.
///
/// Tracks the column within the current visual row and the length of the
/// word being typed so that, on overflow, the word moves to the next row
/// whole (or is split if it is longer than a row).
pub(crate) struct WrapScanner {
    wrap_columns: usize,
    rows: u32,
    column_in_row: usize,
    current_word_len: usize,
    /// Logical column from line start, needed to compute tab stop widths.
    column_in_line: usize,
}

impl WrapScanner {
    pub(crate) fn new(wrap_columns: usize) -> Self {
        Self {
            wrap_columns,
            rows: 1,
            column_in_row: 0,
            current_word_len: 0,
            column_in_line: 0,
        }
    }

    /// Advances by one char of the current line. Must not be fed line breaks.
    #[inline]
    pub(crate) fn feed_char(&mut self, ch: char) {
        if ch == ' ' || ch == '\t' {
            let advance = if ch == '\t' {
                TAB_WIDTH - (self.column_in_line % TAB_WIDTH)
            } else {
                1
            };
            self.column_in_line += advance;
            self.current_word_len = 0;
            if self.column_in_row + advance > self.wrap_columns {
                self.rows += 1;
                self.column_in_row = advance.min(self.wrap_columns);
            } else {
                self.column_in_row += advance;
            }
        } else {
            self.column_in_line += 1;
            self.current_word_len += 1;
            if self.column_in_row + 1 > self.wrap_columns {
                self.rows += 1;
                if self.current_word_len <= self.wrap_columns {
                    self.column_in_row = self.current_word_len;
                } else {
                    self.column_in_row = 1;
                    self.current_word_len = 1;
                }
            } else {
                self.column_in_row += 1;
            }
        }
    }

    /// Returns the row count for the line fed so far and resets for the next line.
    #[inline]
    pub(crate) fn finish_line(&mut self) -> u32 {
        let rows = self.rows;
        *self = Self::new(self.wrap_columns);
        rows
    }
}
