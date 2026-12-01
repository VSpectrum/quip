//! Problems reported against a buffer by a language server or a linter.

/// Where a diagnostic came from. The editor replaces one origin at a time
/// so a linter run does not wipe language-server results, or the reverse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticOrigin {
    LanguageServer,
    Linter,
}

/// How serious a diagnostic is. Mirrors LSP `DiagnosticSeverity` (1–4) and
/// drives the squiggle color and the status-bar error/warning counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

/// One problem in a buffer.
///
/// The range is kept in LSP coordinates (0-based line, UTF-16 column) rather
/// than char offsets so results can be stored exactly as received and mapped
/// to the current text only when painting, via [`crate::Document::offset_from_lsp`].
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
