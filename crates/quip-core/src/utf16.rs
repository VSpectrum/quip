//! Conversion between char columns (what the caret uses) and UTF-16 code
//! unit columns (what the Language Server Protocol uses by default).
//!
//! Characters outside the Basic Multilingual Plane, such as most emoji,
//! occupy one char but two UTF-16 units.

/// UTF-16 column of the char at `char_col` within a single line of `text`.
pub fn char_to_utf16(text: &str, char_col: usize) -> u32 {
    text.chars()
        .take(char_col)
        .map(|ch| ch.len_utf16() as u32)
        .sum()
}

/// Char column for a UTF-16 column within a single line of `text`.
///
/// A column that lands in the middle of a surrogate pair maps to the char
/// containing it. Columns past the end clamp to the line length.
pub fn utf16_to_char(text: &str, utf16_col: u32) -> usize {
    let mut units_before = 0u32;
    for (char_index, ch) in text.chars().enumerate() {
        let units_after = units_before + ch.len_utf16() as u32;
        if utf16_col < units_after {
            return char_index;
        }
        units_before = units_after;
    }
    text.chars().count()
}
