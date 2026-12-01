//! Word-boundary scanning for Option+Arrow movement and double-click selection.
//!
//! A "word" is a run of identifier characters (alphanumerics and `_`) or a
//! run of punctuation. Whitespace separates words and is skipped over.

use ropey::Rope;

/// True for characters that belong to identifier-like words.
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Start of the word before `offset` (Option+Left). Skips whitespace first,
/// then the run of same-class characters.
pub(crate) fn previous_word_start(rope: &Rope, offset: usize) -> usize {
    let mut index = offset.min(rope.len_chars());
    if index == 0 {
        return 0;
    }
    index -= 1;
    while index > 0 && rope.char(index).is_whitespace() {
        index -= 1;
    }
    let is_identifier_run = is_word_char(rope.char(index));
    while index > 0
        && !rope.char(index - 1).is_whitespace()
        && is_word_char(rope.char(index - 1)) == is_identifier_run
    {
        index -= 1;
    }
    index
}

/// Start of the next word after `offset` (Option+Right). Skips the current
/// same-class run, then any whitespace after it.
pub(crate) fn next_word_start(rope: &Rope, offset: usize) -> usize {
    let len = rope.len_chars();
    let mut index = offset.min(len);
    if index >= len {
        return len;
    }
    let is_identifier_run = is_word_char(rope.char(index));
    if !rope.char(index).is_whitespace() {
        while index < len
            && !rope.char(index).is_whitespace()
            && is_word_char(rope.char(index)) == is_identifier_run
        {
            index += 1;
        }
    }
    while index < len && rope.char(index).is_whitespace() {
        index += 1;
    }
    index
}

/// The `[start, end)` range of the word under `offset` (double-click).
///
/// Clicking on whitespace returns an empty range at the click point so a
/// double-click in an indent does not select neighbouring code.
pub(crate) fn word_range_at(rope: &Rope, offset: usize) -> (usize, usize) {
    let len = rope.len_chars();
    if len == 0 {
        return (0, 0);
    }
    let index = offset.min(len.saturating_sub(1));
    if rope.char(index).is_whitespace() {
        return (offset.min(len), offset.min(len));
    }
    let is_identifier_run = is_word_char(rope.char(index));
    let same_run =
        |ch: char| !ch.is_whitespace() && is_word_char(ch) == is_identifier_run;
    let mut start = index;
    while start > 0 && same_run(rope.char(start - 1)) {
        start -= 1;
    }
    let mut end = index + 1;
    while end < len && same_run(rope.char(end)) {
        end += 1;
    }
    (start, end)
}
