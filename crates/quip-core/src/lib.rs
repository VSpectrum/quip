//! The text the editor is editing.
//!
//! Offsets in this crate are Unicode scalar values (Rust `char` indexes),
//! which is what the caret uses. Language servers speak UTF-16 columns, so
//! conversion lives next to the buffer.
//!
//! Module map:
//!
//! - [`document`] — the rope-backed [`Document`]: caret, selection, editing,
//!   navigation, grouped undo, soft-wrap row counting.
//! - `history` — undo/redo records and the rule that merges keystrokes into
//!   one undo step.
//! - `loader` — turning a file's text into a rope quickly (parallel build for
//!   large files, a small cache for re-opened files).
//! - `columns` / `wrap` — display-width measurement and soft-wrap row counts.
//! - `words` — word-boundary scanning for Option+Arrow and double-click.
//! - [`utf16`] — char ↔ UTF-16 column conversion for the LSP wire format.

#![forbid(unsafe_code)]

mod columns;
mod delimiters;
mod diagnostic;
pub mod document;
mod history;
mod line_ending;
mod loader;
pub mod utf16;
mod words;
mod wrap;

pub use columns::display_columns;
pub use diagnostic::{Diagnostic, DiagnosticOrigin, Severity};
pub use document::{Document, TypeOutcome};
pub use line_ending::LineEnding;
pub use utf16::{char_to_utf16, utf16_to_char};

#[cfg(test)]
mod tests;
