//! Entry point for the Quip macOS code editor binary (`quip`).
//!
//! Configures `env_logger` and launches the native `eframe` / `egui` viewport
//! hosting [`app::QuipApp`].
//!
//! ## Core Features
//! - **Multi-tab text editing**: Rope-backed buffers (`quip-core`) with undo/redo,
//!   line-ending preservation (`LF`, `CRLF`, `CR`), and zero-idle-repaint caret blinking.
//! - **Incremental Tree-sitter syntax**: Built-in Rust and Python highlighting and
//!   on-demand abstract syntax tree (S-expression) inspection (`quip-syntax`).
//! - **Language Server Protocol (LSP) client**: Stdio JSON-RPC client (`quip-lsp`)
//!   supporting completions (`⌃Space`), live diagnostics, and debounced `didChange` sync.
//! - **Extensible feature manifests & Python environments**: Declarative `quip.toml`
//!   features (`quip-extensions`), save-triggered JSON-line linters, and automatic
//!   Python virtualenv discovery (`.venv`, `venv`, `.venvs`, `.envs`, `PATH`).

mod app;
mod chrome;
mod editor;
mod input;
mod project;
mod theme;

/// Focus widget ID for the main code editor canvas.
pub const EDITOR_ID: &str = "quip-editor";
/// Focus widget ID for the command/file/interpreter palette input.
pub const PALETTE_ID: &str = "quip-palette";
/// Focus widget ID for the find bar search input.
pub const FIND_ID: &str = "quip-find";

fn main() -> eframe::Result<()> {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size([680.0, 420.0])
            .with_title("Quip")
            .with_app_id("dev.quip.editor"),
        persist_window: true,
        ..Default::default()
    };

    eframe::run_native(
        "Quip",
        options,
        Box::new(|cc| Ok(Box::new(app::QuipApp::new(cc)))),
    )
}
