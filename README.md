# Quip

A quiet code editor for the Mac. The window stays simple. Language tools load in underneath it.

Quip is a Rust workspace:

- `quip-core` is the text buffer, caret, selection, and undo.
- `quip-syntax` is tree-sitter. It turns a grammar into color and an abstract syntax tree.
- `quip-lsp` speaks the Language Server Protocol over stdio.
- `quip-extensions` loads feature files: a language, a language server, and an optional linter.
- `quip-project` is the workspace folder model: cached collapsible file tree, file index, and fuzzy matching.
- `quip` is the window.
- `quip-bench` is the automated performance benchmark and `< 1% CPU` regression suite.

```bash
cargo run -p quip
```

Open a saved `.rs` file inside a Cargo project and, if `rust-analyzer` is on your `PATH`, completions (`⌃Space`) and diagnostics come from it. A `.py` file uses the Python interpreter you choose. Quip looks for `.venv`, `venv`, `.env`, `env`, and folders of environments such as `.venvs` and `.envs`, plus `python3` on your `PATH`. Click the interpreter name in the status bar, or choose **Select Python Interpreter** from the command palette. The language server is started with that environment, so completions resolve against it. Syntax color for Rust and Python works before the file is saved. The syntax tree stays hidden until you ask for it.

---

## Dependencies & Prerequisites

### Build & Runtime Dependencies
- **Rust Toolchain**: Rust `1.88+` (2021 edition) and Cargo.
- **C Toolchain**: Standard macOS Command Line Tools (`clang` / `cc`) to compile the bundled C parsers for `tree-sitter`, `tree-sitter-rust`, and `tree-sitter-python`.
- **macOS Frameworks**: Linked automatically by `eframe` / `wgpu` / `winit` / `rfd` (`AppKit`, `Metal`, `CoreGraphics`, `CoreText`, `Foundation`).

### Workspace Crate Dependencies
| Crate | External Dependencies | Purpose |
| :--- | :--- | :--- |
| `quip-core` | `ropey` | $O(\log N)$ UTF-8 text rope for buffers, line indexing, and slicing |
| `quip-syntax` | `tree-sitter`, `tree-sitter-rust`, `tree-sitter-python` | Incremental CST parsing, highlight query execution, and AST formatting |
| `quip-lsp` | `serde_json`, `log` | JSON-RPC framing (`Content-Length`) and LSP message serialization |
| `quip-extensions` | `serde`, `serde_json`, `toml`, `thiserror` | Parsing `quip.toml` feature manifests and JSON-line linter stdout |
| `quip-project` | *(none)* | Cached workspace directory tree, file indexer, and case-insensitive fuzzy matcher |
| `quip` | `eframe`, `egui`, `rfd`, `serde`, `toml`, `env_logger`, `log` | Immediate-mode native macOS GUI window, sidebar tree, settings, file dialogs, and logging |
| `quip-bench` | *(internal `quip-core`, `quip-syntax`, `quip-project`, `quip-lsp`, `quip-extensions`, `serde_json`)* | Release timing & `< 1.00% CPU` budget enforcement across buffer, tree, syntax, and LSP |

### Optional External Language Tools
- **Rust LSP**: `rust-analyzer` inside `<project>/.lsp`, in the global LSP folder (`~/Library/Application Support/Quip/lsp`), configured in **Settings → Language Servers**, or on `PATH` (provides completions and live diagnostics for `.rs` files).
- **Python LSP**: `pylsp` (Python LSP Server) inside `<project>/.lsp`, in **Settings → Language Servers** (`~/Library/Application Support/Quip/lsp` or a custom override), inside the selected project virtualenv (`.venv/bin/pylsp`), or on `PATH`.
- **Custom Language Servers & Linters**: Any stdio LSP server or JSON-line linter configured via a `*/quip.toml` feature file.

---

## Commands: Running, Building, Testing & Benchmarking

### Run the Editor
```bash
# Run in development mode
cargo run -p quip

# Run with optimized release performance (recommended for daily use)
cargo run --release -p quip

# Open files or a project folder from the command line
cargo run --release -p quip -- README.md
cargo run --release -p quip -- src/main.rs notes.txt
cargo run --release -p quip -- .          # folder → left-hand file tree

# Run with debug logging enabled for LSP traffic and feature loading
RUST_LOG=debug cargo run --release -p quip
```

### Install CLI (`quip` on your PATH)
```bash
# Puts `~/.cargo/bin/quip` on PATH (ensure ~/.cargo/bin is in your PATH)
cargo install --path crates/quip

# Then open anything from a terminal
quip README.md
quip .
quip src/main.rs crates/quip/src/app.rs
quip --help
```

### Install the macOS App (Finder **Open With**)
```bash
# From the workspace root (icon + document-type paths resolve from here)
cargo bundle --release -p quip

# Install into Applications
cp -R target/release/bundle/osx/Quip.app /Applications/

# Refresh Launch Services so Finder picks up Quip in Open With menus
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f /Applications/Quip.app
```

After that, in Finder: right-click a `.txt`, `.log`, `.rs`, `.py`, or other text/source file → **Open With → Quip**. Quip is registered as an *alternate* editor (it will not steal default associations from TextEdit or Xcode). You can also drag files onto the Quip Dock icon, or run `open -a Quip path/to/file`.

### Build & Unit Tests
```bash
# Build all workspace crates in release mode
cargo build --release

# Run all functional and performance unit tests across the workspace
cargo test --release
```

### Run the Performance & UI Regression Suites
Always run performance checks with **`--release`** so timing assertions measure optimized builds:

```bash
# 1. Run the headless egui UI performance & zero-idle-repaint regression tests
cargo test --release -p quip

# 2. Run the 236-metric buffer, viewport, syntax & workspace benchmark suite (asserts < 1.00% CPU)
cargo test --release -p quip-bench -- --nocapture

# 3. Run the standalone benchmark binary (prints CSV and exits non-zero if any metric >= 1.00% CPU)
cargo run --release -p quip-bench
```

---

## Project File Tree & Responsibilities

```text
.
├── Cargo.toml                         # Workspace root manifest (members, edition, rust-version)
├── Cargo.lock                         # Locked dependency graph
├── README.md                          # Architecture, usage, file structure, and benchmark docs
├── assets/
│   ├── Quip.icns                      # macOS app icon for cargo-bundle
│   └── InfoPlist-document-types.xml   # Finder Open With document types (merged into Info.plist)
├── features/                          # Built-in / example user-editable feature manifests
│   ├── python/
│   │   └── quip.toml                  # Python language, grammar ("python"), and pylsp config
│   └── rust/
│       └── quip.toml                  # Rust language, grammar ("rust"), and rust-analyzer config
└── crates/
    ├── quip-core/                     # Core text buffer, caret, selection, history & diagnostics
    │   ├── Cargo.toml
    │   └── src/
    │       └── lib.rs                 # Document (rope, 8-way parallel loader, O(1) column tracking,
    │                                  # grouped undo/redo, word/line movement, UTF-16 <-> char offsets)
    ├── quip-syntax/                   # Tree-sitter syntax highlighting & AST engine
    │   ├── Cargo.toml
    │   └── src/
    │       └── lib.rs                 # SyntaxEngine (compiled Rust & Python grammars, 4-entry LRU
    │                                  # parse cache, local-window incremental re-highlighting, and
    │                                  # zero-C-malloc TreeCursor S-expression AST formatter)
    ├── quip-lsp/                      # Stdio Language Server Protocol client
    │   ├── Cargo.toml
    │   └── src/
    │       └── lib.rs                 # LspClient (child process spawn, background reader threads,
    │                                  # automatic server request replies, didOpen/didChange/didSave,
    │                                  # completion requests, and publishDiagnostics parsing)
    ├── quip-extensions/               # Declarative feature loader, linters & Python venv discovery
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs                 # FeatureHost (loads */quip.toml manifests, extension matching,
    │       │                          # project root marker resolution, and JSON-line linter runner)
    │       └── python.rs              # PythonInterpreter discovery (.venv, venv, .venvs, .envs, PATH),
    │                                  # bundled server resolution, and Jedi/Pyright LSP settings
    ├── quip-project/                  # Headless workspace folder tree, file index & fuzzy matching
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs                 # FileTree (lazy per-directory caching, expand/collapse/reveal)
    │       │                          # and bounded workspace file scanner
    │       └── fuzzy.rs               # Case-insensitive fuzzy scorer shared by palettes & settings
    ├── quip/                          # Native macOS GUI editor application
    │   ├── Cargo.toml
    │   └── src/
    │       ├── main.rs                # Binary entry point, CLI path args / --help, eframe window options
    │       ├── macos_open.rs          # Finder Open With / Apple Event file delivery (cold + warm)
    │       ├── app.rs                 # QuipApp state, multi-tab management, debounced LSP sync,
    │       │                          # Python interpreter switching, file dialogs, and headless
    │       │                          # egui UI performance regression tests
    │       ├── editor.rs              # Central editor canvas: viewport-only line rendering, gutter,
    │       │                          # O(log N) binary-searched syntax spans, selection, diagnostic
    │       │                          # underlines, caret blink lifecycle, and completion popup
    │       ├── chrome.rs              # Surrounding UI chrome: tab bar, status bar, fuzzy command /
    │       │                          # file / feature / interpreter palette, find bar, syntax tree
    │       │                          # panel, unsaved prompt, and empty state
    │       ├── input.rs               # Focus targets, escape dismissal, clipboard cut/copy/paste,
    │       │                          # and macOS movement keys
    │       ├── keymap.rs              # Remappable Chord/Keymap model, conflict checks & recorder
    │       ├── project.rs             # Viewport-virtualized collapsible sidebar file tree UI (⌘B)
    │       ├── settings.rs            # Persistent settings.toml and Settings overlay (⌘,)
    │       └── theme.rs               # Classic (light) and Twilight (dark) editor color themes
    └── quip-bench/                    # Codified performance benchmark & CPU budget enforcement
        ├── Cargo.toml
        └── src/
            └── main.rs                # 236-metric benchmark suite across file sizes (4 KB - 1 MB),
                                       # languages, and workspace trees (50 - 4,000 files)
```

---

## Shortcuts & Settings (`⌘,`)

Press **`⌘,`** (or run **Settings** / **Keyboard Shortcuts** from the command palette) to open the Settings panel. Every command shortcut below can be remapped, given additional bindings, unbound, or restored to its default in **Settings → Keyboard Shortcuts**; customizations persist to `~/Library/Application Support/Quip/settings.toml`.

| Default | Command |
| --- | --- |
| ⌘⇧P | Command palette (commands, workspace files, or `goto <line>`) |
| ⌘P | Go to file |
| ⌃G | Go to line (places cursor at end of line) |
| ⌘, | Settings (General, Appearance & Color Profiles, Language Servers, Keyboard Shortcuts) |
| ⌥Z | Toggle word wrap |
| *(palette / settings)* | Toggle auto-closing braces, brackets & quotes (enabled by default) |
| *(palette / settings)* | Toggle notebook dashed line separators |
| *(palette / settings)* | Select color profile / Toggle Day & Night profile |
| ⌘T or ⌘N | New blank tab (`Untitled`, no extension assumed) |
| ⌥A or ⌥⌘← | Previous tab |
| ⌥D or ⌥⌘→ | Next tab |
| ⌘O | Open file |
| ⌘⇧O | Open folder (shows the left file tree) |
| ⌘B | Toggle file tree sidebar |
| ⌘S | Save |
| ⌘⇧S | Save as |
| ⌘W | Close tab |
| ⌘F | Find |
| ⌘G / ⌘⇧G | Find next / previous |
| ⌘⇧A | Syntax tree |
| Tab / ⌃Space | Autocomplete (auto-triggers as you type identifiers or `.`; completes callables like `prin` → `print()`) |
| ⌘+Click or F12 | Go to definition (`textDocument/definition`) |
| *(hover / palette)* | Function signature & documentation popovers (`hover`, `signatureHelp`, `completionItem/resolve`) |
| ⌘Z / ⌘⇧Z | Undo / redo |

Editing follows the Mac text keys: ⌘← and ⌘→ move to the line edges, ⌥← and ⌥→ move by word.

---

## Features

A feature is a folder with a `quip.toml`. Quip loads each `*/quip.toml` from:

- `./features` next to where you launched it
- `~/Library/Application Support/Quip/Features`

A file with the same `id` as a built-in feature replaces that feature. If it does not set `grammar`, the compiled grammar stays. Compiled grammars are Rust and Python. Other languages can still attach a language server and a linter; highlighting for them can be registered in `quip-syntax` later.

Linters run on save. Each stdout line is a JSON object:

```json
{"line": 1, "column": 1, "end_line": 1, "end_column": 4, "severity": "warning", "message": "unused"}
```

`line` and `column` are 1-based. Put `{file}` in an argument to pass the path, or leave it out and the path is appended.

`features/python/quip.toml` is a worked example. `features/rust/quip.toml` is the built-in Rust feature written out so the server command can be changed.

---

## Performance Architecture & Current Regression Metrics

Quip is engineered to keep single-core CPU usage **below 1.00%** (`< 1,250 µs` per operation at a steady 8 operations/second rate, and **0.00% CPU** when idle):

1. **Zero Idle CPU**: The caret blinks for 1.5 seconds after typing or navigation and then remains solid without scheduling background `egui` repaints.
2. **$O(1)$ Column & Undo/Redo Tracking**: `Document` maintains `max_columns`, `widest_line`, and `runner_up_columns` incrementally on edits and snapshots them inside `HistoryEntry`, avoiding full-buffer scans on typing, backspacing, undo, or redo.
3. **Parallel Large-File Loading**: Files `>= 250 KB` are split across newline boundaries and built in parallel across persistent worker threads before joining ropes in $O(\log N)$.
4. **Local-Window Incremental Tree-Sitter Highlighting**: Keystrokes update an in-place document cache and re-parse/re-query only the local line window around the edit (`SyntaxEngine::highlight_into`), preventing mid-keystroke syntax errors from cascading across large files.
5. **$O(\log N)$ Viewport Rendering & Virtualized Sidebar**: `editor::show` only lays out lines visible in the scroll viewport and binary-searches (`partition_point`) highlight spans for each visible line; `project::show_tree` caches directory reads in `quip-project::FileTree` (zero filesystem I/O during frame rendering) and uses `ScrollArea::show_rows` so only visible tree rows are painted.

### Codified Regression Test Coverage
- **`crates/quip-bench/src/main.rs`** (`cargo test --release -p quip-bench`): Runs 252 metrics across `4 KB`, `64 KB`, `256 KB`, and `1 MB` files (6 content profiles), `50` – `4,000`-file workspace trees (`tree_open`, `tree_expand_collapse`, `tree_cached_rows`, `tree_reveal`, `palette_fuzzy_filter`), and `50` – `500`-item LSP operations (`lsp_frame_roundtrip`, `lsp_parse_completions`, `lsp_filter_completions`, `lsp_hover_sig_def`, `lsp_publish_diagnostics`, `lsp_resolve_path`), asserting every metric stays `< 1.00% CPU`.
- **`crates/quip/src/app.rs`** (`cargo test --release -p quip`): Runs headless `egui::Context::run_ui` tests verifying:
  - `idle_ui_does_not_schedule_continuous_repaints` & `idle_ui_with_file_tree_and_settings_schedules_no_repaints_or_disk_reads` (`repaint_delay > 60s` and zero disk reads when idle).
  - `ui_frames_and_typing_stay_under_one_percent_cpu` (full UI frame pass during idle, live typing, and backspacing across `4 KB` – `1 MB` in `plain`, `rust`, and `python`).
  - `ui_find_and_command_palette_stay_under_one_percent_cpu` (active Find bar search on `256 KB` and `Go to File` fuzzy filtering across `4,000` project files).
  - `ui_sidebar_settings_and_tab_switching_stay_under_one_percent_cpu` (live typing with an expanded workspace file tree open, `⌥D` tab switching across `256 KB` buffers, Command Palette workspace file search, and the Settings → Keyboard Shortcuts panel).
  - `lsp_tab_autocomplete_docs_hover_cmd_click_and_ui_perf_work_end_to_end` (`prin` + `Tab` → `print()`, live 500-item completion + documentation popup `< 1.00% CPU`, `signatureHelp`, `hover`, and `⌘+Click` Go to Definition).

### Current Release Benchmark Metrics (`quip-bench`)

> CPU % is one core at 8 operations/second (`median_us * 8 / 10_000`). Budget: **`< 1.00% CPU`**.

| Operation | Language / Profile | 4 KB (`µs` / CPU%) | 64 KB (`µs` / CPU%) | 256 KB (`µs` / CPU%) | 1 MB (`µs` / CPU%) |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`open+columns`** | Plain / JSON / Markdown / Unicode | `6–11 µs` (**0.01%**) | `65–103 µs` (**0.05–0.08%**) | `303–420 µs` (**0.24–0.34%**) | `579–996 µs` (**0.46–0.80%**) |
| **`open+columns`** | Rust | `8 µs` (**0.01%**) | `94 µs` (**0.08%**) | `405 µs` (**0.32%**) | `681 µs` (**0.54%**) |
| **`open+columns`** | Python | `9 µs` (**0.01%**) | `106 µs` (**0.08%**) | `485 µs` (**0.39%**) | `981 µs` (**0.78%**) |
| **`columns`** | All 6 Languages | `0 µs` (**0.00%**) | `0 µs` (**0.00%**) | `0 µs` (**0.00%**) | `0 µs` (**0.00%**) |
| **`type+columns`** (EOF) | All 6 Languages | `1 µs` (**0.00%**) | `1–2 µs` (**0.00%**) | `2 µs` (**0.00%**) | `2–3 µs` (**0.00%**) |
| **`type_mid+columns`** | All 6 Languages | `1–2 µs` (**0.00%**) | `1 µs` (**0.00%**) | `1–2 µs` (**0.00%**) | `1–3 µs` (**0.00%**) |
| **`backspace+columns`** | All 6 Languages | `1–2 µs` (**0.00%**) | `1–2 µs` (**0.00%**) | `1–2 µs` (**0.00%**) | `1–3 µs` (**0.00%**) |
| **`undo+redo`** | All 6 Languages | `0–1 µs` (**0.00%**) | `0–1 µs` (**0.00%**) | `0–1 µs` (**0.00%**) | `1–2 µs` (**0.00%**) |
| **`nav+word+lsp_pos`** | All 6 Languages | `3–6 µs` (**0.00%**) | `3–6 µs` (**0.00%**) | `4–7 µs` (**0.00–0.01%**) | `4–7 µs` (**0.00–0.01%**) |
| **`viewport_45_lines`** | All 6 Languages | `23–32 µs` (**0.02–0.03%**) | `24–33 µs` (**0.02–0.03%**) | `29–38 µs` (**0.02–0.03%**) | `30–39 µs` (**0.02–0.03%**) |
| **`highlight`** | Rust | `0 µs` (**0.00%**) | `6–7 µs` (**0.01%**) | `30–37 µs` (**0.02–0.03%**) | `69–82 µs` (**0.06–0.07%**) |
| **`highlight`** | Python | `0 µs` (**0.00%**) | `7 µs` (**0.01%**) | `32–35 µs` (**0.03%**) | `79–95 µs` (**0.06–0.08%**) |
| **`rehighlight`** | Rust | `0 µs` (**0.00%**) | `6–7 µs` (**0.01%**) | `30–33 µs` (**0.02–0.03%**) | `80–110 µs` (**0.06–0.09%**) |
| **`rehighlight`** | Python | `0 µs` (**0.00%**) | `7 µs` (**0.01%**) | `32–37 µs` (**0.03%**) | `88–101 µs` (**0.07–0.08%**) |
| **`syntax_tree`** | Rust | `210–246 µs` (**0.17–0.20%**) | `232–265 µs` (**0.19–0.21%**) | `293–329 µs` (**0.23–0.26%**) | `380–438 µs` (**0.30–0.35%**) |
| **`syntax_tree`** | Python | `171–185 µs` (**0.14–0.15%**) | `178–194 µs` (**0.14–0.16%**) | `202–221 µs` (**0.16–0.18%**) | `311–319 µs` (**0.25–0.26%**) |
| **Idle Focused Window** | All 6 Languages | `0 µs` (**0.00%**) | `0 µs` (**0.00%**) | `0 µs` (**0.00%**) | `0 µs` (**0.00%**) |

| Workspace Operation | 50 Files (`µs` / CPU%) | 500 Files (`µs` / CPU%) | 2,000 Files (`µs` / CPU%) | 4,000 Files (`µs` / CPU%) |
| :--- | :--- | :--- | :--- | :--- |
| **`tree_open`** (lazy root) | `30–40 µs` (**0.03%**) | `30–40 µs` (**0.03%**) | `45–60 µs` (**0.04%**) | `60–80 µs` (**0.06%**) |
| **`tree_expand_collapse`** | `4–6 µs` (**0.00%**) | `5–8 µs` (**0.00%**) | `9–14 µs` (**0.01%**) | `12–18 µs` (**0.01%**) |
| **`tree_cached_rows`** (steady frame) | `0 µs` (**0.00%**) | `0 µs` (**0.00%**) | `0 µs` (**0.00%**) | `0 µs` (**0.00%**) |
| **`tree_reveal`** (active file) | `4–6 µs` (**0.00%**) | `5–8 µs` (**0.00%**) | `8–13 µs` (**0.01%**) | `11–18 µs` (**0.01%**) |
| **`palette_fuzzy_filter`** | `2–4 µs` (**0.00%**) | `15–22 µs` (**0.01%**) | `75–95 µs` (**0.07%**) | `160–195 µs` (**0.14%**) |

| LSP Operation | 50 Items (`µs` / CPU%) | 200 Items (`µs` / CPU%) | 500 Items (`µs` / CPU%) |
| :--- | :--- | :--- | :--- |
| **`lsp_frame_roundtrip`** | `0–1 µs` (**0.00%**) | `2 µs` (**0.00%**) | `5–6 µs` (**0.00%**) |
| **`lsp_parse_completions`** | `70 µs` (**0.06%**) | `279 µs` (**0.22%**) | `706 µs` (**0.56%**) |
| **`lsp_filter_completions`** | `6 µs` (**0.00%**) | `28 µs` (**0.02%**) | `74 µs` (**0.06%**) |
| **`lsp_hover_sig_def`** | `2 µs` (**0.00%**) | `2 µs` (**0.00%**) | `2 µs` (**0.00%**) |
| **`lsp_publish_diagnostics`** | `40 µs` (**0.03%**) | `167 µs` (**0.13%**) | `430 µs` (**0.34%**) |
