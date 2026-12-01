//! Character classes used by delimiter auto-closing.
//!
//! The editor pairs three brackets (`{}`, `[]`, `()`) and three quotes
//! (`""`, `''`, `` `` ``). Quotes open and close with the same character, which
//! is why typing a quote checks for overtyping before it checks for pairing.

/// The closing partner of an opening delimiter, if `open` is one.
#[inline]
pub(crate) fn closing_partner(open: char) -> Option<char> {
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

/// The two-character string inserted when `open` is typed with auto-close on.
///
/// Returned as a `&'static str` so the common typing path does not allocate.
#[inline]
pub(crate) fn auto_closed_pair(open: char) -> Option<&'static str> {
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

/// True for characters that may be "typed over" when they already sit right
/// after the caret.
#[inline]
pub(crate) fn is_closing_delimiter(ch: char) -> bool {
    matches!(ch, '}' | ']' | ')' | '"' | '\'' | '`')
}

/// True for the symmetric delimiters. A third consecutive quote is inserted
/// literally so triple-quoted strings and Markdown fences type naturally.
#[inline]
pub(crate) fn is_quote(ch: char) -> bool {
    matches!(ch, '"' | '\'' | '`')
}

/// True when `open` immediately followed by `close` is an empty auto-closed
/// pair that Backspace should delete as a unit.
#[inline]
pub(crate) fn is_empty_auto_pair(open: char, close: char) -> bool {
    matches!(
        (open, close),
        ('{', '}') | ('[', ']') | ('(', ')') | ('"', '"') | ('\'', '\'') | ('`', '`')
    )
}

/// True for an empty bracket pair that Enter should expand into an indented
/// block. Quotes are deliberately excluded.
#[inline]
pub(crate) fn is_empty_bracket_pair(open: char, close: char) -> bool {
    matches!((open, close), ('{', '}') | ('[', ']') | ('(', ')'))
}
