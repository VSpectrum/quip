//! Line-ending detection and normalization.
//!
//! The rope always stores `\n`. The file's original style is remembered so
//! saving writes the same bytes back, and so the status bar can show it.

use std::borrow::Cow;

/// The line-break style a file was loaded with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
    Cr,
}

impl LineEnding {
    /// Picks the style from the first `\r` in the file. A file with any
    /// `\r\n` is treated as CRLF; a bare `\r` with no CRLF anywhere is
    /// classic Mac. Files without `\r` are LF.
    pub(crate) fn detect(text: &str) -> Self {
        let Some(first_cr) = text.find('\r') else {
            return Self::Lf;
        };
        let followed_by_lf = text.as_bytes().get(first_cr + 1) == Some(&b'\n');
        if followed_by_lf || text[first_cr + 1..].contains("\r\n") {
            Self::Crlf
        } else {
            Self::Cr
        }
    }

    /// Rewrites `text` to use `\n` only. Borrows when already LF so loading a
    /// typical Unix file does not copy it.
    pub(crate) fn normalize(self, text: &str) -> Cow<'_, str> {
        match self {
            Self::Lf => Cow::Borrowed(text),
            Self::Crlf => Cow::Owned(text.replace("\r\n", "\n")),
            Self::Cr => Cow::Owned(text.replace('\r', "\n")),
        }
    }

    /// Converts `\n`-normalized buffer text back to this style for saving.
    pub(crate) fn denormalize(self, text: String) -> String {
        match self {
            Self::Lf => text,
            Self::Crlf => text.replace('\n', "\r\n"),
            Self::Cr => text.replace('\n', "\r"),
        }
    }

    /// Short label for the status bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
            Self::Cr => "CR",
        }
    }
}
