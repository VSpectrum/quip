# Quip

A quiet code editor for the Mac. The window stays simple. Language tools load in underneath it.

Quip is a Rust workspace:

- `quip-core` is the text buffer, caret, selection, and undo.
- `quip-syntax` is tree-sitter. It turns a grammar into color and an abstract syntax tree.
- `quip-lsp` speaks the Language Server Protocol over stdio.
- `quip-extensions` loads feature files: a language, a language server, and an optional linter.
- `quip` is the window.

```bash
cargo run -p quip
```

Open a saved `.rs` file inside a Cargo project and, if `rust-analyzer` is on your `PATH`, completions (`⌃Space`) and diagnostics come from it. A `.py` file uses the Python interpreter you choose. Quip looks for `.venv`, `venv`, `.env`, `env`, and folders of environments such as `.venvs` and `.envs`, plus `python3` on your `PATH`. Click the interpreter name in the status bar, or choose **Select Python Interpreter** from the command palette. The language server is started with that environment, so completions resolve against it. Syntax color for Rust and Python works before the file is saved. The syntax tree stays hidden until you ask for it.

## Shortcuts

| | |
| --- | --- |
| ⌘⇧P | Command palette |
| ⌘T or ⌘P | Go to file |
| ⌘O | Open file |
| ⌘⇧O | Open folder |
| ⌘N | New file |
| ⌘S | Save |
| ⌘⇧S | Save as |
| ⌘W | Close tab |
| ⌘F | Find |
| ⌘G / ⌘⇧G | Find next / previous |
| ⌘B | Sidebar |
| ⌘⇧A | Syntax tree |
| ⌃Space | Completion |
| ⌘Z / ⌘⇧Z | Undo / redo |

Editing follows the Mac text keys: ⌘← and ⌘→ move to the line edges, ⌥← and ⌥→ move by word.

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
