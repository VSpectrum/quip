//! Entry point for the Quip macOS code editor binary (`quip`).
//!
//! Configures `env_logger` and launches the native `eframe` / `egui` host
//! ([`app::QuipHost`]) with a root window and optional extra windows.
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

//! - **Workspace file tree & fuzzy picker**: Optional collapsible sidebar (`⌘B`, `⌘⇧O`, or
//!   `quip <folder>`) and workspace-aware file opening from `Go to File` (`⌘P`) and the
//!   Command Palette (`⌘⇧P`) (`quip-project`).
//! - **Settings & remappable shortcuts**: Persistent `settings.toml` and interactive Settings
//!   panel (`⌘,`) with live shortcut recording, conflict detection, and defaults restoration.
//! - **CLI & Finder open**: `quip path…` opens files or folders; the bundled `.app` accepts
//!   Finder **Open With** / double-click via macOS Apple Events.

use std::path::PathBuf;

mod app;
mod backup;
mod chrome;
mod editor;
mod input;
mod keymap;
mod macos_open;
mod project;
mod settings;
mod theme;

/// Focus widget ID for the main code editor canvas.
pub const EDITOR_ID: &str = "quip-editor";
/// Focus widget ID for the command/file/interpreter palette input.
pub const PALETTE_ID: &str = "quip-palette";
/// Focus widget ID for the find bar search input.
pub const FIND_ID: &str = "quip-find";
/// Focus widget ID for the keyboard shortcuts search input inside Settings.
pub const SETTINGS_FILTER_ID: &str = "quip-settings-filter";
/// Focus widget ID for the selectable file path inside the tab hover popup.
pub const TAB_PATH_ID: &str = "quip-tab-path";

fn main() -> eframe::Result<()> {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    let startup_paths = match parse_args() {
        Args::Help => {
            print_help();
            return Ok(());
        }
        Args::Version => {
            println!("quip {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Args::Open(paths) => paths,
    };

    // Catch Finder "Open With" / double-click before the event loop runs.
    macos_open::install();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size([680.0, 420.0])
            .with_title("Quip")
            .with_app_id("dev.quip.editor")
            // An empty icon tells eframe not to override the OS icon. Without this it
            // replaces the Dock icon at runtime with egui's default, hiding the
            // `Quip.icns` that cargo-bundle puts in the app bundle.
            .with_icon(egui::IconData::default()),
        persist_window: true,
        ..Default::default()
    };

    eframe::run_native(
        "Quip",
        options,
        Box::new(move |cc| Ok(Box::new(app::QuipHost::new(cc, startup_paths)))),
    )
}

enum Args {
    Help,
    Version,
    Open(Vec<PathBuf>),
}

fn parse_args() -> Args {
    let mut paths = Vec::new();
    let mut saw_separator = false;

    for arg in std::env::args_os().skip(1) {
        if !saw_separator {
            let text = arg.to_string_lossy();
            match text.as_ref() {
                "-h" | "--help" => return Args::Help,
                "-V" | "--version" => return Args::Version,
                "--" => {
                    saw_separator = true;
                    continue;
                }
                flag if flag.starts_with('-') => {
                    // Ignore unknown flags so future eframe/wgpu args do not
                    // get treated as file paths.
                    continue;
                }
                _ => {}
            }
        }
        paths.push(PathBuf::from(arg));
    }

    Args::Open(paths)
}

fn print_help() {
    println!(
        "\
Quip — a quiet code editor for macOS

Usage:
  quip [options] [path…]

Paths:
  file        Open each file in a tab
  directory   Open as the workspace folder (shows the file tree)

Options:
  -h, --help       Show this help
  -V, --version    Show version

Examples:
  quip README.md
  quip src/main.rs src/lib.rs
  quip .
  quip /path/to/project notes.txt

Finder:
  After installing Quip.app, use Open With → Quip on .txt, .log, source
  files, and other text documents."
    );
}
