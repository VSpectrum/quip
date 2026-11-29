//! Top-level application state, tab lifecycle, language server orchestration,
//! Python interpreter selection, and headless UI performance regression tests.
//!
//! [`QuipApp`] coordinates:
//! - **Tabs & buffers**: Opening, creating, editing, saving, and closing documents.
//! - **Feature & grammar binding**: Matching file extensions against loaded
//!   [`FeatureHost`] manifests to bind syntax grammars, LSP servers, and linters.
//! - **Incremental syntax updates**: Updating `tab.highlights` in-place via
//!   [`SyntaxEngine::highlight_into`] and building S-expression trees when the
//!   Syntax Tree panel (`⌘⇧A`) is open.
//! - **Background services**: Polling stdio [`LspClient`] instances and background
//!   linter threads without blocking the UI thread.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use quip_core::{Diagnostic, DiagnosticOrigin, Document};
use quip_extensions::{
    discover_pythons, interpreter_from_executable, language_server_settings, FeatureHost, FeatureManifest,
    PythonInterpreter,
};
use quip_lsp::{CompletionEntry, LspClient, LspLaunch, LspStatus};
use quip_syntax::{SyntaxEngine, SyntaxTree};
use egui::{Frame, Id, Margin, Panel, Stroke};

use crate::chrome::{
    self, FeatureRow, FindState, InterpreterRow, Palette, PaletteChoice, PaletteMode, PromptAction, TabView,
};
use crate::editor::{self, FindHit, ViewState};
use crate::input::{self, Command, FocusTarget};
use crate::theme::{self, EditorColors};
use crate::EDITOR_ID;

const WELCOME: &str = r#"fn main() {
    // Quip
    //
    // A quiet window. Language tools load in underneath it:
    // tree-sitter for color and the syntax tree, a language server
    // for completions and diagnostics, and linters you add yourself.
    //
    // ⌘⇧P     command palette
    // ⌘T      go to file
    // ⌘F      find
    // ⌘S      save
    // ⌃Space  complete
    //
    // Python: click the interpreter in the status bar to choose a virtualenv.
    println!("hello");
}
"#;

struct Tab {
    id: u64,
    doc: Document,
    path: Option<PathBuf>,
    welcome: bool,
    title_hint: String,
    language_id: String,
    language_name: String,
    grammar_id: Option<String>,
    feature_id: Option<String>,
    lsp_command: Option<String>,
    highlights: Vec<quip_syntax::HighlightSpan>,
    highlighted_revision: u64,
    tree: Option<SyntaxTree>,
    tree_revision: u64,
    diagnostics: Vec<Diagnostic>,
    uri: Option<String>,
    lsp_root: Option<PathBuf>,
    /// Python executable this tab's language server was started with. Empty for other languages.
    lsp_tool: String,
    lsp_opened: bool,
    sent_revision: u64,
    change_at: Option<f64>,
    needs_did_save: bool,
    view: ViewState,
}

impl Tab {
    fn blank(id: u64, doc: Document, title: impl Into<String>) -> Self {
        Self {
            id,
            doc,
            path: None,
            welcome: false,
            title_hint: title.into(),
            language_id: "plaintext".to_string(),
            language_name: "Plain Text".to_string(),
            grammar_id: None,
            feature_id: None,
            lsp_command: None,
            highlights: Vec::new(),
            highlighted_revision: u64::MAX,
            tree: None,
            tree_revision: u64::MAX,
            diagnostics: Vec::new(),
            uri: None,
            lsp_root: None,
            lsp_tool: String::new(),
            lsp_opened: false,
            sent_revision: 0,
            change_at: None,
            needs_did_save: false,
            view: ViewState::default(),
        }
    }

    fn welcome(id: u64) -> Self {
        let mut tab = Self::blank(id, Document::from_text(WELCOME), "Welcome");
        tab.welcome = true;
        tab.language_id = "rust".to_string();
        tab.language_name = "Rust".to_string();
        tab.grammar_id = Some("rust".to_string());
        tab.feature_id = Some("rust".to_string());
        tab.lsp_command = Some("rust-analyzer".to_string());
        tab
    }

    fn name(&self) -> String {
        if let Some(path) = &self.path {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.title_hint.clone())
        } else {
            self.title_hint.clone()
        }
    }
}

struct Project {
    root: Option<PathBuf>,
    files: Vec<PathBuf>,
    choices: Vec<(String, PathBuf)>,
    choices_root: Option<PathBuf>,
    choices_count: usize,
    scanned_at: f64,
    expanded: HashSet<PathBuf>,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            root: None,
            files: Vec::new(),
            choices: Vec::new(),
            choices_root: None,
            choices_count: 0,
            scanned_at: 0.0,
            expanded: HashSet::new(),
        }
    }
}

struct LinterDone {
    path: PathBuf,
    result: Result<Vec<Diagnostic>, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ServerKey {
    feature: String,
    root: PathBuf,
    tool: String,
}

struct PythonProject {
    interpreters: Vec<PythonInterpreter>,
    selected: Option<PathBuf>,
}

struct Services {
    clients: HashMap<ServerKey, LspClient>,
    failed: HashMap<ServerKey, String>,
    linter_tx: Sender<LinterDone>,
    linter_rx: Receiver<LinterDone>,
    completion_epoch: u64,
}

impl Services {
    fn new() -> Self {
        let (linter_tx, linter_rx) = mpsc::channel();
        Self {
            clients: HashMap::new(),
            failed: HashMap::new(),
            linter_tx,
            linter_rx,
            completion_epoch: 0,
        }
    }
}

enum Prompt {
    Close(usize),
}

enum Dialog {
    OpenFile,
    OpenFolder,
    SaveAs { index: usize, close_after: bool },
    PickPython,
}

pub struct QuipApp {
    host: FeatureHost,
    syntax: Option<SyntaxEngine>,
    services: Services,
    tabs: Vec<Tab>,
    active: usize,
    next_tab_id: u64,
    project: Project,
    sidebar: bool,
    syntax_open: bool,
    palette: Palette,
    find: FindState,
    find_query_applied: String,
    find_doc_revision: u64,
    prompt: Option<Prompt>,
    dialog: Option<Dialog>,
    note: String,
    colors: EditorColors,
    styled: bool,
    grammar_warnings: HashSet<String>,
    load_notes: Vec<String>,
    pythons: HashMap<PathBuf, PythonProject>,
    last_title: String,
}

impl QuipApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut app = Self::blank();
        app.sync_theme(&cc.egui_ctx);
        app
    }

    fn blank() -> Self {
        let mut host = FeatureHost::with_builtins();
        let mut load_notes = Vec::new();
        for dir in feature_dirs() {
            load_notes.extend(host.load_dir(&dir));
        }
        let (syntax, syntax_note) = match SyntaxEngine::new() {
            Ok(engine) => (Some(engine), None),
            Err(err) => (None, Some(err)),
        };
        let mut note = load_notes.join(" · ");
        if let Some(err) = syntax_note {
            if !note.is_empty() {
                note.push_str(" · ");
            }
            note.push_str(&err);
        }
        let services = Services::new();
        let mut app = Self {
            host,
            syntax,
            services,
            tabs: vec![Tab::welcome(1)],
            active: 0,
            next_tab_id: 2,
            project: Project::default(),
            sidebar: false,
            syntax_open: false,
            palette: Palette::default(),
            find: FindState::default(),
            find_query_applied: String::new(),
            find_doc_revision: u64::MAX,
            prompt: None,
            dialog: None,
            note,
            colors: EditorColors::classic(),
            styled: false,
            grammar_warnings: HashSet::new(),
            load_notes,
            pythons: HashMap::new(),
            last_title: String::new(),
        };
        let _ = &mut app.load_notes;
        app
    }

    fn sync_theme(&mut self, ctx: &egui::Context) {
        let colors = EditorColors::for_theme(ctx.theme());
        if !self.styled || colors.dark != self.colors.dark {
            theme::apply(ctx, &colors);
            self.colors = colors;
            self.styled = true;
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    fn pump(&mut self, ctx: &egui::Context, now: f64) {
        self.poll_services(ctx);
        if let Some(index) = self.tabs.get(self.active).map(|_| self.active) {
            self.refresh_syntax(index);
        }
        let count = self.tabs.len();
        for index in 0..count {
            self.sync_one(index, now, ctx);
        }
        if self
            .services
            .clients
            .values()
            .any(|client| matches!(client.status(), LspStatus::Starting))
        {
            ctx.request_repaint_after(Duration::from_millis(40));
        }
    }

    fn poll_services(&mut self, ctx: &egui::Context) {
        let keys: Vec<_> = self.services.clients.keys().cloned().collect();
        let mut outputs = Vec::new();
        for key in keys {
            if let Some(client) = self.services.clients.get_mut(&key) {
                outputs.push(client.poll());
            }
        }
        let epoch = self.services.completion_epoch;
        for output in outputs {
            for (uri, diagnostics) in output.diagnostics {
                if let Some(path) = quip_lsp::uri_to_path(&uri) {
                    self.replace_diagnostics(&path, DiagnosticOrigin::LanguageServer, diagnostics);
                }
            }
            if let Some(entries) = output.completions {
                self.apply_completions(entries, epoch);
            }
            if !output.log.is_empty() {
                ctx.request_repaint();
            }
        }
        while let Ok(done) = self.services.linter_rx.try_recv() {
            match done.result {
                Ok(diagnostics) => {
                    self.replace_diagnostics(&done.path, DiagnosticOrigin::Linter, diagnostics);
                }
                Err(err) => self.note = err,
            }
        }
    }

    fn apply_completions(&mut self, entries: Vec<CompletionEntry>, epoch: u64) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.view.pending_epoch == 0 || tab.view.pending_epoch != epoch {
            return;
        }
        let explicit = tab.view.explicit;
        tab.view.explicit = false;
        if entries.is_empty() {
            tab.view.completion_open = false;
            tab.view.entries.clear();
            if explicit {
                self.note = "No completions".to_string();
            }
            return;
        }
        tab.view.entries = entries;
        tab.view.completion_index = 0;
        tab.view.completion_open = true;
    }

    fn replace_diagnostics(&mut self, path: &Path, origin: DiagnosticOrigin, diagnostics: Vec<Diagnostic>) {
        for tab in &mut self.tabs {
            let Some(tab_path) = tab.path.as_ref() else {
                continue;
            };
            if paths_equal(tab_path, path) {
                tab.diagnostics.retain(|diag| diag.origin != origin);
                tab.diagnostics.extend(diagnostics.iter().cloned());
            }
        }
    }

    fn refresh_syntax(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let revision = tab.doc.revision();
        let need_highlight = tab.highlighted_revision != revision;
        let need_tree = self.syntax_open && (need_highlight || tab.tree_revision != revision);
        if !need_highlight && !need_tree {
            return;
        }
        let grammar = tab.grammar_id.clone();
        let text = tab.doc.text();
        if need_highlight {
            let mut highlights = std::mem::take(&mut self.tabs[index].highlights);
            match (grammar.as_deref(), self.syntax.as_ref()) {
                (Some(grammar), Some(syntax)) => {
                    if let Err(err) = syntax.highlight_into(grammar, &text, &mut highlights) {
                        if self.grammar_warnings.insert(grammar.to_string()) {
                            log::warn!("{err}");
                        }
                        highlights.clear();
                    }
                }
                _ => highlights.clear(),
            }
            let tab = &mut self.tabs[index];
            tab.highlights = highlights;
            tab.highlighted_revision = revision;
            tab.tree = None;
            tab.tree_revision = u64::MAX;
        }
        if need_tree {
            let tree = match (grammar.as_deref(), self.syntax.as_ref()) {
                (Some(grammar), Some(syntax)) => syntax.syntax_tree(grammar, &text).ok(),
                _ => None,
            };
            let tab = &mut self.tabs[index];
            tab.tree = tree;
            tab.tree_revision = revision;
        }
    }

    fn launch_for(
        &mut self,
        feature_id: &str,
        lsp: &quip_extensions::ProcessSpec,
        root: &Path,
        file: &Path,
    ) -> (LspLaunch, String) {
        if feature_id != "python" {
            return (LspLaunch::new(&lsp.command, lsp.args.clone()), String::new());
        }
        self.ensure_pythons(root, file);
        let Some(interpreter) = self.active_python(root) else {
            return (LspLaunch::new(&lsp.command, lsp.args.clone()), String::new());
        };
        let (command, args) = interpreter.server_command(&lsp.command, &lsp.args);
        let settings = language_server_settings(&interpreter);
        let mut launch = LspLaunch::new(command, args);
        launch.env = interpreter.process_env();
        launch.initialization_options = settings.clone();
        launch.settings = settings;
        (launch, interpreter.python.display().to_string())
    }

    fn ensure_pythons(&mut self, root: &Path, file: &Path) {
        if !self.pythons.contains_key(root) {
            self.scan_pythons(root, Some(file));
        }
    }

    fn scan_pythons(&mut self, root: &Path, file: Option<&Path>) {
        let mut starts = vec![root.to_path_buf()];
        if let Some(parent) = file.and_then(Path::parent) {
            starts.push(parent.to_path_buf());
        }
        if let Some(folder) = &self.project.root {
            starts.push(folder.clone());
        }
        let path_env = std::env::var("PATH").ok();
        let mut interpreters = discover_pythons(&starts, root, path_env.as_deref());
        let selected = self
            .pythons
            .get(root)
            .and_then(|project| project.selected.clone())
            .filter(|path| path.is_file());
        if let Some(selected) = &selected {
            if !interpreters.iter().any(|item| &item.python == selected) {
                interpreters.insert(0, interpreter_from_executable(selected));
            }
        }
        self.pythons.insert(
            root.to_path_buf(),
            PythonProject {
                interpreters,
                selected,
            },
        );
    }

    fn active_python(&self, root: &Path) -> Option<PythonInterpreter> {
        let project = self.pythons.get(root)?;
        if let Some(path) = &project.selected {
            if let Some(found) = project.interpreters.iter().find(|item| &item.python == path) {
                return Some(found.clone());
            }
            if path.is_file() {
                return Some(interpreter_from_executable(path));
            }
        }
        project.interpreters.first().cloned()
    }

    fn python_root_of_active(&self) -> Option<PathBuf> {
        let tab = self.tabs.get(self.active)?;
        if tab.feature_id.as_deref() != Some("python") {
            return None;
        }
        let path = tab.path.as_ref()?;
        let markers = self
            .host
            .get("python")
            .and_then(|feature| feature.manifest.lsp.as_ref())
            .map(|lsp| lsp.root_markers.clone())
            .unwrap_or_default();
        Some(quip_extensions::find_project_root(
            path,
            &markers,
            self.project.root.as_deref(),
        ))
    }

    fn open_python_palette(&mut self, now: f64) {
        let Some(root) = self.python_root_of_active() else {
            self.note = "Open a Python file to choose an interpreter".to_string();
            return;
        };
        let file = self.tabs.get(self.active).and_then(|tab| tab.path.clone());
        self.scan_pythons(&root, file.as_deref());
        self.open_palette(PaletteMode::Interpreters, now);
    }

    fn select_python(&mut self, python: PathBuf) {
        let Some(root) = self.python_root_of_active() else {
            self.note = "Open a Python file to choose an interpreter".to_string();
            return;
        };
        let file = self.tabs.get(self.active).and_then(|tab| tab.path.clone());
        self.scan_pythons(&root, file.as_deref());
        if let Some(project) = self.pythons.get_mut(&root) {
            if !project.interpreters.iter().any(|item| item.python == python) {
                project.interpreters.insert(0, interpreter_from_executable(&python));
            }
            project.selected = Some(python);
        }
        self.services
            .clients
            .retain(|key, _| !(key.feature == "python" && key.root == root));
        self.services
            .failed
            .retain(|key, _| !(key.feature == "python" && key.root == root));
        for tab in &mut self.tabs {
            if tab.feature_id.as_deref() == Some("python") && tab.lsp_root.as_deref() == Some(root.as_path()) {
                tab.lsp_opened = false;
                tab.lsp_tool.clear();
                tab.diagnostics
                    .retain(|diag| diag.origin != DiagnosticOrigin::LanguageServer);
            }
        }
        let label = self
            .active_python(&root)
            .map(|item| item.label)
            .unwrap_or_else(|| "python".to_string());
        self.note = format!("Python interpreter: {label}");
    }

    fn interpreter_label(&self, index: usize) -> Option<String> {
        let tab = self.tabs.get(index)?;
        if tab.feature_id.as_deref() != Some("python") {
            return None;
        }
        let Some(root) = tab.lsp_root.as_ref() else {
            return Some("Python".to_string());
        };
        Some(
            self.active_python(root)
                .map(|item| item.label)
                .unwrap_or_else(|| "no interpreter".to_string()),
        )
    }

    fn interpreter_rows(&self) -> Vec<InterpreterRow> {
        let mut rows = Vec::new();
        if let Some(root) = self.python_root_of_active() {
            if let Some(project) = self.pythons.get(&root) {
                let current = self.active_python(&root).map(|item| item.python);
                for item in &project.interpreters {
                    let label = if current.as_ref() == Some(&item.python) {
                        format!("{}  ·  in use", item.label)
                    } else {
                        item.label.clone()
                    };
                    rows.push(InterpreterRow {
                        label,
                        detail: item.python.display().to_string(),
                        choice: PaletteChoice::Python(item.python.clone()),
                    });
                }
            }
        }
        rows.push(InterpreterRow {
            label: "Choose another Python…".to_string(),
            detail: String::new(),
            choice: PaletteChoice::Command(Command::PickPython),
        });
        rows
    }

    fn sync_one(&mut self, index: usize, now: f64, ctx: &egui::Context) {
        if self.tabs[index].path.is_none() {
            if self.tabs[index].view.want_completion {
                self.tabs[index].view.want_completion = false;
                self.tabs[index].view.completion_immediate = false;
                let server = self.tabs[index]
                    .lsp_command
                    .clone()
                    .unwrap_or_else(|| "a language server".to_string());
                self.note = format!("Save the file to start {server}");
            }
            self.tabs[index].needs_did_save = false;
            return;
        }
        let path = self.tabs[index].path.clone().expect("path");
        let Some(feature_id) = self.tabs[index].feature_id.clone() else {
            self.tabs[index].needs_did_save = false;
            return;
        };
        let Some(manifest) = self.host.get(&feature_id).map(|feature| feature.manifest.clone()) else {
            return;
        };
        let Some(lsp) = manifest.lsp.clone() else {
            self.tabs[index].needs_did_save = false;
            return;
        };
        let root = quip_extensions::find_project_root(&path, &lsp.root_markers, self.project.root.as_deref());
        let (launch, tool) = self.launch_for(&feature_id, &lsp, &root, &path);
        if self.tabs[index].lsp_tool != tool {
            let old = ServerKey {
                feature: feature_id.clone(),
                root: root.clone(),
                tool: std::mem::replace(&mut self.tabs[index].lsp_tool, tool),
            };
            self.tabs[index].lsp_opened = false;
            self.tabs[index]
                .diagnostics
                .retain(|diag| diag.origin != DiagnosticOrigin::LanguageServer);
            let still_used = self.tabs.iter().any(|tab| tab_key(tab).as_ref() == Some(&old));
            if !still_used {
                self.services.clients.remove(&old);
                self.services.failed.remove(&old);
            }
        }
        let key = ServerKey {
            feature: feature_id,
            root: root.clone(),
            tool: self.tabs[index].lsp_tool.clone(),
        };
        let uri = quip_lsp::file_uri(&path);
        self.tabs[index].lsp_root = Some(root.clone());
        self.tabs[index].uri = Some(uri.clone());

        if self.services.failed.contains_key(&key) {
            return;
        }
        if !self.services.clients.contains_key(&key) {
            match LspClient::spawn(&launch, &root) {
                Ok(client) => {
                    self.services.clients.insert(key.clone(), client);
                }
                Err(err) => {
                    self.note = err.clone();
                    self.services.failed.insert(key, err);
                    return;
                }
            }
        }

        let language_id = self.tabs[index].language_id.clone();
        let opened = self.tabs[index].lsp_opened;
        let revision = self.tabs[index].doc.revision();
        let sent = self.tabs[index].sent_revision;
        let mut change_at = self.tabs[index].change_at;
        let want = self.tabs[index].view.want_completion;
        let needs_save = self.tabs[index].needs_did_save;
        let position = self.tabs[index].doc.lsp_position(self.tabs[index].doc.caret());
        let due = opened && revision != sent && (want || change_at.is_some_and(|time| now - time >= 0.08));
        let needs_text = !opened || due || (needs_save && (sent == revision || due));
        let text = if needs_text {
            self.tabs[index].doc.text()
        } else {
            String::new()
        };

        let mut opened = opened;
        let mut sent = sent;
        let mut needs_save = needs_save;
        let mut want = want;
        let mut requested = false;

        {
            let Some(client) = self.services.clients.get_mut(&key) else {
                return;
            };
            if !client.is_ready() {
                ctx.request_repaint_after(Duration::from_millis(40));
                return;
            }
            if !opened {
                client.did_open(&uri, &language_id, version_of(revision), &text);
                opened = true;
                sent = revision;
                change_at = None;
            } else if revision != sent {
                if due {
                    client.did_change(&uri, version_of(revision), &text);
                    sent = revision;
                    change_at = None;
                } else {
                    if change_at.is_none() {
                        change_at = Some(now);
                    }
                    ctx.request_repaint_after(Duration::from_millis(90));
                }
            }
            if needs_save && sent == revision {
                client.did_save(&uri, &text);
                needs_save = false;
            }
            if want && sent == revision {
                client.request_completion(&uri, position.0, position.1);
                want = false;
                requested = true;
            }
        }

        let epoch = if requested {
            self.services.completion_epoch = self.services.completion_epoch.saturating_add(1);
            self.services.completion_epoch
        } else {
            0
        };
        let tab = &mut self.tabs[index];
        tab.lsp_opened = opened;
        tab.sent_revision = sent;
        tab.change_at = change_at;
        tab.needs_did_save = needs_save;
        tab.view.want_completion = want;
        if requested {
            tab.view.pending_epoch = epoch;
            tab.view.completion_immediate = false;
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }

    fn handle_input(&mut self, ui: &egui::Ui, now: f64) -> Option<Command> {
        if self.prompt.is_some() {
            return None;
        }
        let target = input::focus_target(ui);
        let mut palette_open = self.palette.open;
        let mut find_open = self.find.open;
        let dismissed = if let Some(tab) = self.tabs.get_mut(self.active) {
            input::dismiss_layers(ui, Some(&mut tab.view), &mut palette_open, &mut find_open)
        } else {
            input::dismiss_layers(ui, None, &mut palette_open, &mut find_open)
        };
        self.palette.open = palette_open;
        self.find.open = find_open;
        if dismissed {
            if !self.palette.open {
                ui.memory_mut(|memory| memory.request_focus(Id::unique(EDITOR_ID)));
            }
            return None;
        }
        if let Some(command) = input::shortcut(ui) {
            return Some(command);
        }
        match target {
            FocusTarget::Editor => {
                let before = self.tabs.get(self.active).map(|tab| tab.doc.revision());
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    input::edit_document(ui, &mut tab.doc, &mut tab.view, now);
                }
                let after = self.tabs.get(self.active).map(|tab| tab.doc.revision());
                if before != after && self.note.starts_with("Saved") {
                    self.note.clear();
                }
                None
            }
            FocusTarget::Palette | FocusTarget::Find | FocusTarget::Other => None,
        }
    }

    fn apply(&mut self, command: Option<Command>, now: f64) {
        let Some(command) = command else {
            return;
        };
        match command {
            Command::Save => {
                if !self.tabs.is_empty() {
                    self.save_tab(self.active, false);
                }
            }
            Command::SaveAs => {
                if !self.tabs.is_empty() {
                    self.dialog = Some(Dialog::SaveAs {
                        index: self.active,
                        close_after: false,
                    });
                }
            }
            Command::OpenFile => self.dialog = Some(Dialog::OpenFile),
            Command::OpenFolder => self.dialog = Some(Dialog::OpenFolder),
            Command::NewFile => self.new_file(),
            Command::CloseTab => {
                if !self.tabs.is_empty() {
                    self.request_close(self.active);
                }
            }
            Command::ToggleSidebar => self.sidebar = !self.sidebar,
            Command::ToggleSyntax => self.syntax_open = !self.syntax_open,
            Command::Find => self.open_find(),
            Command::FindNext => self.find_jump(true),
            Command::FindPrev => self.find_jump(false),
            Command::GoToFile => self.open_palette(PaletteMode::Files, now),
            Command::CommandPalette => self.open_palette(PaletteMode::Commands, now),
            Command::ShowFeatures => self.open_palette(PaletteMode::Features, now),
            Command::ReloadFeatures => self.reload_features(),
            Command::RestartLanguageServer => self.restart_lsp(),
            Command::SelectPython => self.open_python_palette(now),
            Command::PickPython => self.dialog = Some(Dialog::PickPython),
        }
    }

    fn open_palette(&mut self, mode: PaletteMode, now: f64) {
        if self.palette.open && self.palette.mode == mode {
            self.palette.open = false;
            return;
        }
        if mode == PaletteMode::Files {
            self.refresh_files(now, false);
        }
        self.palette.open = true;
        self.palette.mode = mode;
        self.palette.query.clear();
        self.palette.index = 0;
        self.palette.focus = true;
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.view.completion_open = false;
        }
    }

    fn open_find(&mut self) {
        if let Some(tab) = self.tabs.get(self.active) {
            if tab.doc.has_selection() {
                let selected = tab.doc.selected_text();
                if !selected.contains('\n') && selected.chars().count() < 200 {
                    self.find.query = selected;
                    self.find_query_applied.clear();
                }
            }
        }
        self.find.open = true;
        self.find.focus = true;
        self.recompute_find();
        if let Some(caret) = self.tabs.get(self.active).map(|tab| tab.doc.caret()) {
            self.find.arm_from_caret(caret);
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            self.find.select(&mut tab.doc);
            tab.view.ensure_caret = true;
        }
    }

    fn find_jump(&mut self, forward: bool) {
        if !self.find.open {
            self.find.open = true;
            self.find.focus = true;
        }
        self.recompute_find();
        if let Some(tab) = self.tabs.get_mut(self.active) {
            if self.find.jump(&mut tab.doc, forward) {
                tab.view.ensure_caret = true;
            } else if !self.find.query.is_empty() {
                self.note = "No matches".to_string();
            }
        }
    }

    fn recompute_find(&mut self) {
        if self.find.query == self.find_query_applied && self.find_doc_revision == self.current_revision() {
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let revision = tab.doc.revision();
        self.find.recompute(&tab.doc);
        self.find_query_applied = self.find.query.clone();
        self.find_doc_revision = revision;
    }

    fn current_revision(&self) -> u64 {
        self.tabs.get(self.active).map(|tab| tab.doc.revision()).unwrap_or(u64::MAX)
    }

    fn new_file(&mut self) {
        let title = self.fresh_title();
        let tab = Tab::blank(self.alloc_id(), Document::default(), title);
        if self.tabs.len() == 1 && self.tabs[0].welcome && !self.tabs[0].doc.is_dirty() {
            self.tabs[0] = tab;
            self.active = 0;
        } else {
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
        }
    }

    fn fresh_title(&self) -> String {
        let taken = |name: &str| self.tabs.iter().any(|tab| tab.path.is_none() && tab.title_hint == name);
        if !taken("Untitled") {
            return "Untitled".to_string();
        }
        let mut number = 2;
        loop {
            let name = format!("Untitled {number}");
            if !taken(&name) {
                return name;
            }
            number += 1;
        }
    }

    fn request_close(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if tab.doc.is_dirty() {
            self.prompt = Some(Prompt::Close(index));
        } else {
            self.close_tab_now(index);
        }
    }

    fn close_tab_now(&mut self, index: usize) {
        self.detach_server(index);
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.active = 0;
        } else if self.active > index {
            self.active -= 1;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
    }

    fn detach_server(&mut self, index: usize) {
        let uri = self.tabs[index].uri.clone();
        let key = tab_key(&self.tabs[index]);
        let opened = self.tabs[index].lsp_opened;
        if opened {
            if let (Some(uri), Some(key)) = (uri, key) {
                if let Some(client) = self.services.clients.get_mut(&key) {
                    client.did_close(&uri);
                }
            }
        }
        let tab = &mut self.tabs[index];
        tab.lsp_opened = false;
        tab.uri = None;
        tab.lsp_root = None;
        tab.lsp_tool.clear();
    }

    fn save_tab(&mut self, index: usize, close_after: bool) {
        if self.tabs.get(index).and_then(|tab| tab.path.clone()).is_some() {
            if self.write_tab(index) && close_after {
                self.close_tab_now(index);
            }
        } else {
            self.dialog = Some(Dialog::SaveAs { index, close_after });
        }
    }

    fn write_tab(&mut self, index: usize) -> bool {
        let Some(path) = self.tabs.get(index).and_then(|tab| tab.path.clone()) else {
            return false;
        };
        self.write_to(index, &path, false)
    }

    fn write_to(&mut self, index: usize, path: &Path, rebind: bool) -> bool {
        let Some(tab) = self.tabs.get(index) else {
            return false;
        };
        let text = tab.doc.to_file_string();
        if let Err(err) = fs::write(path, text) {
            self.note = format!("Could not save {}: {err}", path.display());
            return false;
        }
        if rebind {
            self.detach_server(index);
        }
        let tab = &mut self.tabs[index];
        tab.path = Some(path.to_path_buf());
        tab.welcome = false;
        tab.doc.mark_clean();
        tab.needs_did_save = true;
        if rebind {
            tab.highlighted_revision = u64::MAX;
            tab.tree_revision = u64::MAX;
            tab.diagnostics.clear();
        }
        let name = tab.name();
        self.note = format!("Saved {name}");
        if rebind {
            self.bind_language(index);
        }
        self.start_linter(index);
        true
    }

    fn bind_language(&mut self, index: usize) {
        let Some(path) = self.tabs[index].path.clone() else {
            return;
        };
        let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
        let bound = self.host.feature_for_extension(extension).map(|feature| BoundLanguage::from(&feature.manifest));
        let tab = &mut self.tabs[index];
        tab.highlighted_revision = u64::MAX;
        tab.tree = None;
        tab.tree_revision = u64::MAX;
        tab.diagnostics.clear();
        tab.lsp_opened = false;
        match bound {
            Some(bound) => {
                tab.language_id = bound.language_id;
                tab.language_name = bound.language_name;
                tab.grammar_id = bound.grammar_id;
                tab.feature_id = Some(bound.feature_id);
                tab.lsp_command = bound.lsp_command;
            }
            None => {
                tab.language_id = "plaintext".to_string();
                tab.language_name = "Plain Text".to_string();
                tab.grammar_id = None;
                tab.feature_id = None;
                tab.lsp_command = None;
            }
        }
    }

    fn start_linter(&self, index: usize) {
        let Some(path) = self.tabs.get(index).and_then(|tab| tab.path.clone()) else {
            return;
        };
        let Some(feature_id) = self.tabs.get(index).and_then(|tab| tab.feature_id.clone()) else {
            return;
        };
        let Some(linter) = self
            .host
            .get(&feature_id)
            .and_then(|feature| feature.manifest.linter.clone())
        else {
            return;
        };
        let text = self.tabs[index].doc.text();
        let tx = self.services.linter_tx.clone();
        std::thread::spawn(move || {
            let result = quip_extensions::run_linter(&linter, &path, &text);
            let _ = tx.send(LinterDone { path, result });
        });
    }

    fn open_path(&mut self, path: PathBuf) {
        if path.is_dir() {
            self.project.root = Some(path.clone());
            self.project.expanded.insert(path);
            self.project.scanned_at = 0.0;
            self.sidebar = true;
            return;
        }
        if let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.path.as_ref().is_some_and(|open| paths_equal(open, &path)))
        {
            self.active = index;
            return;
        }
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.note = format!("Could not open {}: {err}", path.display());
                return;
            }
        };
        if bytes.len() > 4_000_000 {
            self.note = format!("{} is larger than 4 MB", path.display());
            return;
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => {
                self.note = format!("{} is not UTF-8 text", path.display());
                return;
            }
        };
        let mut tab = Tab::blank(self.alloc_id(), Document::from_text(&text), "");
        tab.path = Some(path);
        tab.welcome = false;
        let replace_welcome = self.tabs.len() == 1 && self.tabs[0].welcome && !self.tabs[0].doc.is_dirty();
        if replace_welcome {
            self.tabs[0] = tab;
            self.active = 0;
        } else {
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
        }
        self.bind_language(self.active);
        self.note.clear();
    }

    fn reload_features(&mut self) {
        self.services.clients.clear();
        self.services.failed.clear();
        self.host = FeatureHost::with_builtins();
        let mut notes = Vec::new();
        for dir in feature_dirs() {
            notes.extend(self.host.load_dir(&dir));
        }
        let count = self.tabs.len();
        for index in 0..count {
            self.tabs[index].lsp_opened = false;
            self.tabs[index].uri = None;
            self.tabs[index].lsp_root = None;
            self.tabs[index].lsp_tool.clear();
            self.bind_language(index);
        }
        self.note = if notes.is_empty() {
            format!("{} features loaded", self.host.features().len())
        } else {
            notes.join(" · ")
        };
    }

    fn restart_lsp(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let Some(key) = tab_key(tab) else {
            self.note = "This file has no language server".to_string();
            return;
        };
        self.services.failed.remove(&key);
        self.services.clients.remove(&key);
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.lsp_opened = false;
        }
        self.note = "Restarting language server".to_string();
    }

    fn refresh_files(&mut self, now: f64, force: bool) {
        let Some(root) = self.project.root.clone() else {
            self.project.files.clear();
            self.project.choices.clear();
            self.project.choices_root = None;
            self.project.choices_count = 0;
            return;
        };
        if !force && now - self.project.scanned_at < 2.0 && !self.project.files.is_empty() {
            return;
        }
        self.project.files = crate::project::list_files(&root, 4_000);
        self.project.choices.clear();
        self.project.choices_root = None;
        self.project.choices_count = 0;
        self.project.scanned_at = now;
    }

    fn ensure_file_choices(&mut self) {
        let tab_paths: HashSet<PathBuf> = self
            .tabs
            .iter()
            .filter_map(|tab| tab.path.clone())
            .collect();
        if self.project.choices_root == self.project.root
            && self.project.choices_count == self.project.files.len() + tab_paths.len()
            && !self.project.choices.is_empty()
        {
            return;
        }
        let mut choices = Vec::with_capacity(tab_paths.len() + self.project.files.len());
        let mut seen = HashSet::with_capacity(tab_paths.len());
        for tab in &self.tabs {
            if let Some(path) = &tab.path {
                if seen.insert(path.clone()) {
                    let label = self
                        .project
                        .root
                        .as_ref()
                        .and_then(|root| path.strip_prefix(root).ok())
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    choices.push((label, path.clone()));
                }
            }
        }
        if let Some(root) = &self.project.root {
            for path in &self.project.files {
                if !seen.contains(path) {
                    let label = path
                        .strip_prefix(root)
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|_| path.display().to_string());
                    choices.push((label, path.clone()));
                }
            }
        }
        self.project.choices = choices;
        self.project.choices_root = self.project.root.clone();
        self.project.choices_count = self.project.files.len() + seen.len();
    }

    fn feature_rows(&self) -> Vec<FeatureRow> {
        self.host
            .features()
            .iter()
            .map(|feature| {
                let server = feature
                    .manifest
                    .lsp
                    .as_ref()
                    .map(|lsp| lsp.command.as_str())
                    .unwrap_or("no language server");
                let grammar = feature
                    .manifest
                    .language
                    .as_ref()
                    .and_then(|language| language.grammar.as_deref())
                    .unwrap_or("no grammar");
                FeatureRow {
                    name: feature.manifest.name.clone(),
                    detail: format!("{server}  ·  {grammar}"),
                }
            })
            .collect()
    }

    fn server_label(&self, index: usize) -> String {
        let Some(tab) = self.tabs.get(index) else {
            return String::new();
        };
        let Some(command) = tab.lsp_command.as_ref() else {
            return "plain text".to_string();
        };
        if tab.path.is_none() {
            return format!("save to start {command}");
        }
        let Some(key) = tab_key(tab) else {
            return command.clone();
        };
        if let Some(err) = self.services.failed.get(&key) {
            return err.clone();
        }
        if let Some(client) = self.services.clients.get(&key) {
            return client.status_line();
        }
        format!("{command} · connecting")
    }

    fn run_dialog(&mut self) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        match dialog {
            Dialog::OpenFile => {
                let mut picker = rfd::FileDialog::new();
                if let Some(dir) = self.dialog_dir() {
                    picker = picker.set_directory(dir);
                }
                if let Some(path) = picker.pick_file() {
                    self.open_path(path);
                }
            }
            Dialog::OpenFolder => {
                let mut picker = rfd::FileDialog::new();
                if let Some(dir) = self.dialog_dir() {
                    picker = picker.set_directory(dir);
                }
                if let Some(path) = picker.pick_folder() {
                    self.open_path(path);
                    self.project.scanned_at = 0.0;
                }
            }
            Dialog::PickPython => {
                let mut picker = rfd::FileDialog::new();
                if let Some(dir) = self.dialog_dir() {
                    picker = picker.set_directory(dir);
                }
                if let Some(path) = picker.pick_file() {
                    if path.is_file() {
                        self.select_python(path);
                    } else {
                        self.note = "Choose the python executable inside the environment".to_string();
                    }
                }
            }
            Dialog::SaveAs { index, close_after } => {
                let suggested = self
                    .tabs
                    .get(index)
                    .map(|tab| {
                        if tab.title_hint.is_empty() {
                            "Untitled".to_string()
                        } else {
                            tab.title_hint.clone()
                        }
                    })
                    .unwrap_or_else(|| "Untitled".to_string());
                let mut picker = rfd::FileDialog::new().set_file_name(suggested);
                if let Some(dir) = self.dialog_dir() {
                    picker = picker.set_directory(dir);
                }
                if let Some(path) = picker.save_file() {
                    if self.write_to(index, &path, true) && close_after {
                        self.close_tab_now(index);
                    }
                }
            }
        }
    }

    fn dialog_dir(&self) -> Option<PathBuf> {
        self.tabs
            .get(self.active)
            .and_then(|tab| tab.path.as_ref())
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .or_else(|| self.project.root.clone())
    }

    fn apply_palette(&mut self, choice: PaletteChoice, now: f64) {
        match choice {
            PaletteChoice::Open(path) => {
                self.palette.open = false;
                self.open_path(path);
            }
            PaletteChoice::Python(path) => {
                self.palette.open = false;
                self.select_python(path);
            }
            PaletteChoice::Command(command) => match command {
                Command::GoToFile => self.open_palette(PaletteMode::Files, now),
                Command::ShowFeatures => {
                    if self.palette.mode != PaletteMode::Features {
                        self.open_palette(PaletteMode::Features, now);
                    }
                }
                Command::CommandPalette => self.open_palette(PaletteMode::Commands, now),
                other => {
                    self.palette.open = false;
                    self.apply(Some(other), now);
                }
            },
        }
    }

    fn apply_prompt(&mut self, action: PromptAction) {
        let Some(Prompt::Close(index)) = self.prompt.take() else {
            return;
        };
        match action {
            PromptAction::Save => self.save_tab(index, true),
            PromptAction::Discard => self.close_tab_now(index),
            PromptAction::Cancel => self.prompt = Some(Prompt::Close(index)),
        }
    }
}

struct BoundLanguage {
    feature_id: String,
    language_id: String,
    language_name: String,
    grammar_id: Option<String>,
    lsp_command: Option<String>,
}

impl BoundLanguage {
    fn from(manifest: &FeatureManifest) -> Self {
        let language = manifest.language.as_ref();
        Self {
            feature_id: manifest.id.clone(),
            language_id: language
                .map(|language| language.id.clone())
                .unwrap_or_else(|| "plaintext".to_string()),
            language_name: manifest.name.clone(),
            grammar_id: language.and_then(|language| language.grammar.clone()),
            lsp_command: manifest.lsp.as_ref().map(|lsp| lsp.command.clone()),
        }
    }
}

fn tab_key(tab: &Tab) -> Option<ServerKey> {
    Some(ServerKey {
        feature: tab.feature_id.clone()?,
        root: tab.lsp_root.clone()?,
        tool: tab.lsp_tool.clone(),
    })
}

fn version_of(revision: u64) -> i32 {
    i32::try_from(revision).unwrap_or(i32::MAX)
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn feature_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("features"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join("Library/Application Support/Quip/Features"));
    }
    dirs
}

fn caret_diagnostic(tab: &Tab) -> Option<&Diagnostic> {
    let (line, column) = tab.doc.caret_line_col();
    let line_u = line as u32;
    let utf16 = quip_core::char_to_utf16(&tab.doc.line(line), column);
    if let Some(diagnostic) = tab.diagnostics.iter().find(|diag| {
        diag.start_line <= line_u
            && diag.end_line >= line_u
            && (line_u, utf16) >= (diag.start_line, diag.start_utf16)
            && (line_u, utf16) <= (diag.end_line, diag.end_utf16)
    }) {
        return Some(diagnostic);
    }
    tab.diagnostics.iter().find(|diag| diag.start_line == line_u)
}

impl eframe::App for QuipApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.colors.clear()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.step(ui);
    }
}

impl QuipApp {
    pub(crate) fn step(&mut self, ui: &mut egui::Ui) {
        self.sync_theme(ui.ctx());
        let now = ui.input(|input| input.time);
        let dropped: Vec<PathBuf> = ui.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
        for path in dropped {
            self.open_path(path);
        }

        let command = self.handle_input(ui, now);
        self.apply(command, now);
        self.pump(ui.ctx(), now);

        let colors = self.colors.clone();
        let tab_views: Vec<TabView<'_>> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| TabView {
                title: "",
                active: index == self.active,
                dirty: tab.doc.is_dirty(),
            })
            .collect();
        // Titles need owned strings because TabView borrows. Rebuild below.
        let _ = tab_views;
        let titles: Vec<String> = self.tabs.iter().map(Tab::name).collect();
        let views: Vec<TabView<'_>> = titles
            .iter()
            .enumerate()
            .map(|(index, title)| TabView {
                title,
                active: index == self.active,
                dirty: self.tabs[index].doc.is_dirty(),
            })
            .collect();

        let mut tab_action = chrome::TabAction::None;
        let status = self.tabs.get(self.active).map(|tab| {
            let (line, column) = tab.doc.caret_line_col();
            (
                tab.language_name.clone(),
                format!("Ln {}, Col {}", line + 1, column + 1),
                tab.doc.line_ending().label().to_string(),
                caret_diagnostic(tab).cloned(),
            )
        });
        let server = self.server_label(self.active);
        let interpreter = self.interpreter_label(self.active);
        let note = self.note.clone();
        let mut status_action = chrome::StatusAction::None;
        Panel::bottom("status")
            .exact_size(28.0)
            .frame(panel_frame(colors.chrome, colors.border))
            .show(ui, |ui| {
                if let Some((language, position, ending, diagnostic)) = &status {
                    status_action = chrome::status(
                        ui,
                        language,
                        interpreter.as_deref(),
                        &server,
                        position,
                        ending,
                        diagnostic.as_ref(),
                        &note,
                        &colors,
                    );
                } else {
                    chrome::status(ui, "Quip", None, "", "", "", None, &note, &colors);
                }
            });
        if matches!(status_action, chrome::StatusAction::SelectInterpreter) {
            self.open_python_palette(now);
        }

        if self.syntax_open {
            let language = self
                .tabs
                .get(self.active)
                .map(|tab| tab.language_name.clone())
                .unwrap_or_else(|| "Text".to_string());
            Panel::bottom("syntax")
                .resizable(true)
                .default_size(180.0)
                .size_range(80.0..=420.0)
                .frame(panel_frame(colors.chrome, colors.border))
                .show(ui, |ui| {
                    let tree = self.tabs.get(self.active).and_then(|tab| tab.tree.as_ref());
                    chrome::syntax_tree(ui, &language, tree, &colors);
                });
        }

        Panel::top("tabs")
            .exact_size(34.0)
            .frame(panel_frame(colors.chrome, colors.border))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                tab_action = chrome::tabs(ui, &views, &colors);
            });

        let mut pending_open = None;
        if self.sidebar {
            if let Some(root) = self.project.root.clone() {
                let active_path = self.tabs.get(self.active).and_then(|tab| tab.path.clone());
                egui::Panel::left("files")
                    .resizable(true)
                    .default_size(220.0)
                    .size_range(160.0..=420.0)
                    .frame(panel_frame(colors.chrome, colors.border))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                            if let Some(path) = crate::project::show_tree(
                                ui,
                                &root,
                                &mut self.project.expanded,
                                active_path.as_deref(),
                                &colors,
                            ) {
                                pending_open = Some(path);
                            }
                        });
                    });
            }
        }
        if let Some(path) = pending_open {
            self.open_path(path);
            ui.memory_mut(|memory| memory.request_focus(Id::unique(EDITOR_ID)));
        }

        let query_before = self.find.query.clone();
        let find_submitted = chrome::find_bar(ui, &mut self.find, &colors);
        let query_changed = self.find.query != query_before;
        if self.find.open {
            self.recompute_find();
        }
        if find_submitted {
            if query_changed {
                if let Some(caret) = self.tabs.get(self.active).map(|tab| tab.doc.caret()) {
                    self.find.arm_from_caret(caret);
                }
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    self.find.select(&mut tab.doc);
                    tab.view.ensure_caret = true;
                }
            } else {
                self.find_jump(true);
            }
        }

        let hits = if self.find.open {
            find_hits(&self.find)
        } else {
            Vec::new()
        };
        let mut close_palette = false;
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(colors.editor_bg))
            .show(ui, |ui| {
                if self.tabs.is_empty() {
                    chrome::empty_state(ui, &colors);
                    return;
                }
                let index = self.active;
                let tab = &mut self.tabs[index];
                let output = editor::show(
                    ui,
                    tab.id,
                    &mut tab.doc,
                    &mut tab.view,
                    &tab.highlights,
                    &tab.diagnostics,
                    &hits,
                    &colors,
                );
                close_palette = output.clicked;
            });
        if close_palette {
            self.palette.open = false;
        }

        match tab_action {
            chrome::TabAction::Select(index) => {
                self.active = index;
                ui.memory_mut(|memory| memory.request_focus(Id::unique(EDITOR_ID)));
            }
            chrome::TabAction::Close(index) => self.request_close(index),
            chrome::TabAction::None => {}
        }

        if self.palette.open {
            if self.palette.mode == PaletteMode::Files {
                self.ensure_file_choices();
            }
            let feature_rows = if self.palette.mode == PaletteMode::Features {
                self.feature_rows()
            } else {
                Vec::new()
            };
            let interpreter_rows = if self.palette.mode == PaletteMode::Interpreters {
                self.interpreter_rows()
            } else {
                Vec::new()
            };
            let choice = chrome::palette(
                ui,
                &mut self.palette,
                chrome::command_rows(),
                &self.project.choices,
                &feature_rows,
                &interpreter_rows,
                &colors,
            );
            if let Some(choice) = choice {
                self.apply_palette(choice, now);
            }
        }

        if let Some(Prompt::Close(index)) = self.prompt {
            let name = self.tabs.get(index).map(Tab::name).unwrap_or_else(|| "This file".to_string());
            if let Some(action) = chrome::unsaved(ui, &name, &colors) {
                self.apply_prompt(action);
            }
        }

        let title = self
            .tabs
            .get(self.active)
            .map(|tab| {
                if tab.doc.is_dirty() {
                    format!("● {} — Quip", tab.name())
                } else {
                    format!("{} — Quip", tab.name())
                }
            })
            .unwrap_or_else(|| "Quip".to_string());
        if title != self.last_title {
            self.last_title = title.clone();
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(title));
        }

        self.run_dialog();
    }
}

fn find_hits(find: &FindState) -> Vec<FindHit> {
    find.matches
        .iter()
        .enumerate()
        .map(|(index, start)| FindHit {
            start: *start,
            end: *start + find.needle,
            current: index == find.index,
        })
        .collect()
}

fn panel_frame(fill: egui::Color32, border: egui::Color32) -> Frame {
    Frame::NONE
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .inner_margin(Margin::symmetric(0, 4))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const MAX_UI_CPU_PCT: f64 = 1.0;

    fn generate_source(language: &str, bytes: usize) -> String {
        let mut out = String::with_capacity(bytes + 128);
        let mut index = 0usize;
        while out.len() < bytes {
            let chunk = match language {
                "rust" => format!(
                    "fn f{index}() {{\n    let value = \"{index}\";\n    println!(\"{{}}\", value);\n}}\n"
                ),
                "python" => format!(
                    "def f{index}():\n    value = \"{index}\"\n    return value\n\n"
                ),
                _ => format!("line {index} the quick brown fox jumps over the lazy dog\n"),
            };
            out.push_str(&chunk);
            index += 1;
        }
        out
    }

    fn configure_tab(app: &mut QuipApp, language: &str, source: &str) {
        let mut tab = Tab::blank(1, Document::from_text(source), format!("test.{language}"));
        match language {
            "rust" => {
                tab.language_id = "rust".to_string();
                tab.language_name = "Rust".to_string();
                tab.grammar_id = Some("rust".to_string());
                tab.feature_id = Some("rust".to_string());
            }
            "python" => {
                tab.language_id = "python".to_string();
                tab.language_name = "Python".to_string();
                tab.grammar_id = Some("python".to_string());
                tab.feature_id = Some("python".to_string());
            }
            _ => {}
        }
        app.tabs = vec![tab];
        app.active = 0;
    }

    fn raw_input_at(time: f64, events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1080.0, 720.0),
            )),
            time: Some(time),
            events,
            focused: true,
            ..Default::default()
        }
    }

    fn median(samples: &mut [u128]) -> u128 {
        samples.sort_unstable();
        samples[samples.len() / 2]
    }

    #[test]
    fn idle_ui_does_not_schedule_continuous_repaints() {
        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        let source = generate_source("rust", 256_000);
        configure_tab(&mut app, "rust", &source);

        // Initial pass warms up fonts, theme, and focus at t = 0.0.
        let _ = ctx.run_ui(raw_input_at(0.0, Vec::new()), |ui| app.step(ui));
        // Advance past the 1.5s caret blink window (t = 10.0) so the editor is idle.
        let _ = ctx.run_ui(raw_input_at(10.0, Vec::new()), |ui| app.step(ui));
        let out = ctx.run_ui(raw_input_at(10.5, Vec::new()), |ui| app.step(ui));

        let repaint_delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .unwrap_or(Duration::MAX);

        assert!(
            repaint_delay > Duration::from_secs(60),
            "Idle UI scheduled a repaint after {:?}; expected no background repaints when idle (0% idle CPU)",
            repaint_delay
        );
    }

    #[test]
    fn ui_frames_and_typing_stay_under_one_percent_cpu() {
        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        // Warm up egui fonts & initial layout pass.
        let _ = ctx.run_ui(raw_input_at(0.0, Vec::new()), |ui| app.step(ui));

        for &bytes in &[4_000usize, 64_000, 256_000, 1_000_000] {
            for &language in &["plain", "rust", "python"] {
                let source = generate_source(language, bytes);
                configure_tab(&mut app, language, &source);
                app.tabs[0].doc.place(25, false);

                // Warm up initial syntax highlight for this tab.
                let _ = ctx.run_ui(raw_input_at(1.0, Vec::new()), |ui| app.step(ui));

                // 1. Measure steady-state UI render frame.
                let mut idle_frames = Vec::with_capacity(7);
                for i in 0..7 {
                    let input = raw_input_at(10.0 + i as f64 * 0.1, Vec::new());
                    let started = Instant::now();
                    let _ = ctx.run_ui(input, |ui| app.step(ui));
                    idle_frames.push(started.elapsed().as_micros());
                }
                let idle_us = median(&mut idle_frames);
                let idle_cpu = idle_us as f64 * 8.0 / 10_000.0;
                assert!(
                    idle_cpu < MAX_UI_CPU_PCT,
                    "UI steady frame regression on {language} ({bytes} bytes): {idle_us} us ({idle_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
                );

                // 2. Measure interactive keystroke UI frame (input -> edit -> incremental tree-sitter -> viewport galley layout).
                let mut key_frames = Vec::with_capacity(9);
                for i in 0..9 {
                    let events = vec![egui::Event::Text("x".to_string())];
                    let input = raw_input_at(20.0 + i as f64 * 0.125, events);
                    let started = Instant::now();
                    let _ = ctx.run_ui(input, |ui| app.step(ui));
                    key_frames.push(started.elapsed().as_micros());
                }
                let key_us = median(&mut key_frames);
                let key_cpu = key_us as f64 * 8.0 / 10_000.0;
                assert!(
                    key_cpu < MAX_UI_CPU_PCT,
                    "UI typing frame regression on {language} ({bytes} bytes): {key_us} us ({key_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
                );

                // 3. Measure interactive backspace UI frame.
                let mut bs_frames = Vec::with_capacity(9);
                for i in 0..9 {
                    let events = vec![egui::Event::Key {
                        key: egui::Key::Backspace,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }];
                    let input = raw_input_at(30.0 + i as f64 * 0.125, events);
                    let started = Instant::now();
                    let _ = ctx.run_ui(input, |ui| app.step(ui));
                    bs_frames.push(started.elapsed().as_micros());
                }
                let bs_us = median(&mut bs_frames);
                let bs_cpu = bs_us as f64 * 8.0 / 10_000.0;
                assert!(
                    bs_cpu < MAX_UI_CPU_PCT,
                    "UI backspace frame regression on {language} ({bytes} bytes): {bs_us} us ({bs_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
                );
            }
        }
    }

    #[test]
    fn ui_find_and_command_palette_stay_under_one_percent_cpu() {
        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        let source = generate_source("rust", 256_000);
        configure_tab(&mut app, "rust", &source);
        app.project.root = Some(PathBuf::from("/workspace"));
        app.project.files = (0..4_000)
            .map(|i| PathBuf::from(format!("/workspace/src/module_{i}/file_{i}.rs")))
            .collect();
        app.project.scanned_at = 100.0;

        let _ = ctx.run_ui(raw_input_at(1.0, Vec::new()), |ui| app.step(ui));

        // 1. Open Find bar with active query across 256 KB buffer.
        app.find.open = true;
        app.find.query = "println".to_string();
        let mut find_frames = Vec::with_capacity(7);
        for i in 0..7 {
            let input = raw_input_at(50.0 + i as f64 * 0.1, Vec::new());
            let started = Instant::now();
            let _ = ctx.run_ui(input, |ui| app.step(ui));
            find_frames.push(started.elapsed().as_micros());
        }
        let find_us = median(&mut find_frames);
        let find_cpu = find_us as f64 * 8.0 / 10_000.0;
        assert!(
            find_cpu < MAX_UI_CPU_PCT,
            "UI find bar frame regression: {find_us} us ({find_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
        );
        app.find.open = false;

        // 2. Open Command Palette (Go to File) filtering 4,000 project files.
        app.palette.open = true;
        app.palette.mode = PaletteMode::Files;
        app.palette.query = "file_199".to_string();
        let mut palette_frames = Vec::with_capacity(7);
        for i in 0..7 {
            let input = raw_input_at(60.0 + i as f64 * 0.1, Vec::new());
            let started = Instant::now();
            let _ = ctx.run_ui(input, |ui| app.step(ui));
            palette_frames.push(started.elapsed().as_micros());
        }
        let palette_us = median(&mut palette_frames);
        let palette_cpu = palette_us as f64 * 8.0 / 10_000.0;
        assert!(
            palette_cpu < MAX_UI_CPU_PCT,
            "UI file palette frame regression: {palette_us} us ({palette_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
        );
    }
}
