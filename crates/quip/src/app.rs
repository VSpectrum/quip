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
    discover_pythons, expand_user_path, format_lsp_not_found, interpreter_from_executable,
    language_server_settings, resolve_lsp_command, FeatureHost, FeatureManifest, LspResolveContext,
    PythonInterpreter,
};
use quip_lsp::{CompletionEntry, LocationTarget, LspClient, LspLaunch, LspStatus};
use quip_syntax::{SyntaxEngine, SyntaxTree};
use egui::{Frame, Id, Margin, Panel, Stroke};

use crate::backup::{self, BackupEntry, BackupIndex};
use crate::chrome::{
    self, FeatureRow, FindState, InterpreterRow, NewWindowChoice, Palette, PaletteChoice, PaletteMode,
    PromptAction, TabView,
};
use crate::editor::{self, FindHit, ViewState};
use crate::input::{self, Command, FocusTarget};
use crate::project::SidebarAction;
use crate::settings::{self, LspBrowseRequest, LspSettingsContext, Settings, SettingsPage, SettingsPanel};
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
    // ⌘P      go to file
    // ⌘⇧O     open folder
    // ⌘T      new tab
    // ⌘N      new window
    // ⌘,      settings & hotkeys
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
    /// Resolved LSP executable (and active Python executable, for Python) for `ServerKey`.
    lsp_tool: String,
    lsp_generation: u64,
    lsp_opened: bool,
    sent_revision: u64,
    change_at: Option<f64>,
    needs_did_save: bool,
    /// Stable id under `<backup_root>/.tmp-quip/` for unnamed tabs.
    backup_id: Option<String>,
    /// Document revision last written to the unnamed backup.
    last_backed_revision: Option<u64>,
    /// Absolute time when an unnamed backup write is due (`None` if idle).
    backup_due_at: Option<f64>,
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
            lsp_generation: 0,
            lsp_opened: false,
            sent_revision: 0,
            change_at: None,
            needs_did_save: false,
            backup_id: None,
            last_backed_revision: None,
            backup_due_at: None,
            view: ViewState::default(),
        }
    }

    fn should_backup(&self) -> bool {
        self.path.is_none() && (!self.welcome || self.doc.is_dirty())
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

    fn full_path(&self) -> Option<String> {
        let path = self.path.as_ref()?;
        if path.is_relative() {
            Some(normalize_path(path.clone()).display().to_string())
        } else {
            Some(path.display().to_string())
        }
    }
}

struct Project {
    root: Option<PathBuf>,
    tree: Option<quip_project::FileTree>,
    scroll_to_row: Option<usize>,
    files: Vec<PathBuf>,
    choices: Vec<(String, PathBuf)>,
    choices_root: Option<PathBuf>,
    choices_count: usize,
    scanned_at: f64,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            root: None,
            tree: None,
            scroll_to_row: None,
            files: Vec::new(),
            choices: Vec::new(),
            choices_root: None,
            choices_count: 0,
            scanned_at: -10.0,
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
    lsp_generation: u64,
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
            lsp_generation: 1,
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
    BrowseLsp(LspBrowseRequest),
    NewWindow,
}

/// How a newly spawned window should initialize its workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnWindow {
    SameWorkspace,
    BlankWorkspace,
}

pub struct QuipApp {
    host: FeatureHost,
    syntax: Option<SyntaxEngine>,
    services: Services,
    tabs: Vec<Tab>,
    active: usize,
    next_tab_id: u64,
    project: Project,
    /// Parent of the first file opened at launch when no folder is open.
    launch_file_dir: Option<PathBuf>,
    sidebar: bool,
    syntax_open: bool,
    palette: Palette,
    settings: Settings,
    settings_file: Option<PathBuf>,
    settings_panel: SettingsPanel,
    find: FindState,
    find_query_applied: String,
    find_doc_revision: u64,
    prompt: Option<Prompt>,
    dialog: Option<Dialog>,
    /// Filled when the user confirms New Window; drained by [`QuipHost`].
    pub(crate) spawn_window: Option<SpawnWindow>,
    note: String,
    colors: EditorColors,
    last_system_theme: egui::Theme,
    styled: bool,
    grammar_warnings: HashSet<String>,
    load_notes: Vec<String>,
    pythons: HashMap<PathBuf, PythonProject>,
    last_title: String,
}

impl QuipApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup_paths: Vec<PathBuf>) -> Self {
        let mut app = Self::blank();
        if let Some(path) = settings::settings_path() {
            let (loaded, warnings) = Settings::load(&path);
            app.settings = loaded;
            app.settings_file = Some(path);
            for warning in warnings {
                if !app.note.is_empty() {
                    app.note.push_str(" · ");
                }
                app.note.push_str(&warning);
            }
        }
        // Warm Finder "Open With" handler + wake-on-open while Quip is already running.
        crate::macos_open::set_ctx(cc.egui_ctx.clone());
        app.apply_startup_paths(startup_paths);
        for path in crate::macos_open::take_opened_files() {
            app.note_launch_file(&path);
            app.open_path(path);
        }
        app.restore_unnamed_backups();
        app.sync_theme(&cc.egui_ctx);
        app
    }

    /// Builds another window that shares settings with this one.
    pub fn spawn_sibling(&self, kind: SpawnWindow) -> Self {
        let mut app = Self::blank();
        app.settings = self.settings.clone();
        app.settings_file = self.settings_file.clone();
        app.colors = self.colors.clone();
        app.last_system_theme = self.last_system_theme;
        app.styled = false;
        match kind {
            SpawnWindow::SameWorkspace => {
                if let Some(root) = self.project.root.clone() {
                    app.open_folder(root);
                } else {
                    app.launch_file_dir = self.launch_file_dir.clone();
                    app.restore_unnamed_backups();
                }
            }
            SpawnWindow::BlankWorkspace => {
                app.restore_unnamed_backups();
            }
        }
        app
    }

    fn apply_startup_paths(&mut self, startup_paths: Vec<PathBuf>) {
        for path in startup_paths {
            self.note_launch_file(&path);
            self.open_path(path);
        }
    }

    fn note_launch_file(&mut self, path: &Path) {
        if self.launch_file_dir.is_some() || path.is_dir() {
            return;
        }
        if let Some(parent) = path.parent() {
            self.launch_file_dir = Some(normalize_path(parent.to_path_buf()));
        }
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
            launch_file_dir: None,
            sidebar: false,
            syntax_open: false,
            palette: Palette::default(),
            settings: Settings::default(),
            settings_file: None,
            settings_panel: SettingsPanel::default(),
            find: FindState::default(),
            find_query_applied: String::new(),
            find_doc_revision: u64::MAX,
            prompt: None,
            dialog: None,
            spawn_window: None,
            note,
            colors: EditorColors::classic(),
            last_system_theme: egui::Theme::Light,
            styled: false,
            grammar_warnings: HashSet::new(),
            load_notes,
            pythons: HashMap::new(),
            last_title: String::new(),
        };
        let _ = &mut app.load_notes;
        app
    }

    fn backup_root(&self) -> PathBuf {
        backup::resolve_backup_root(self.project.root.as_deref(), self.launch_file_dir.as_deref())
    }

    fn sync_theme(&mut self, ctx: &egui::Context) {
        self.last_system_theme = ctx.theme();
        let colors = self.settings.resolve_colors(self.last_system_theme);
        if !self.styled || colors != self.colors {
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
        self.poll_services(now);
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
            ctx.request_repaint_after(Duration::from_millis(25));
        }
    }

    fn poll_services(&mut self, now: f64) {
        let keys: Vec<_> = self.services.clients.keys().cloned().collect();
        let mut outputs = Vec::new();
        for key in keys {
            if let Some(client) = self.services.clients.get_mut(&key) {
                outputs.push(client.poll());
            }
        }
        let epoch = self.services.completion_epoch;
        let auto_close = self.settings.auto_close_braces;
        for output in outputs {
            for (uri, diagnostics) in output.diagnostics {
                if let Some(path) = quip_lsp::uri_to_path(&uri) {
                    self.replace_diagnostics(&path, DiagnosticOrigin::LanguageServer, diagnostics);
                }
            }
            if let Some(entries) = output.completions {
                self.apply_completions(entries, epoch, auto_close, now);
            }
            if let Some((label, detail, docs)) = output.resolved_completion {
                self.apply_resolved_completion(&label, detail, docs);
            }
            if let Some(hover_opt) = output.hover {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    match hover_opt {
                        Some(info) => {
                            let rect = tab.view.hover_anchor_rect.take().unwrap_or_else(|| {
                                let pos = tab
                                    .view
                                    .last_caret_pos
                                    .unwrap_or(egui::pos2(120.0, 96.0));
                                egui::Rect::from_min_size(pos, egui::vec2(24.0, 20.0))
                            });
                            tab.view.hover_info = Some((info, rect));
                        }
                        None => {
                            tab.view.hover_anchor_rect = None;
                            tab.view.hover_info = None;
                        }
                    }
                }
            }
            if let Some(sig_opt) = output.signature_help {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.view.signature_help = sig_opt;
                }
            }
            if let Some(def_opt) = output.definition {
                match def_opt {
                    Some(target) => self.jump_to_location(target, now),
                    None => self.note = "No definition found".to_string(),
                }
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

    fn apply_completions(
        &mut self,
        entries: Vec<CompletionEntry>,
        epoch: u64,
        auto_close_braces: bool,
        now: f64,
    ) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.view.pending_epoch == 0 || tab.view.pending_epoch != epoch {
            return;
        }
        tab.view.pending_epoch = 0;
        let explicit = tab.view.explicit;
        let accept_now = tab.view.accept_on_arrival;
        tab.view.explicit = false;
        tab.view.accept_on_arrival = false;
        tab.view.resolved_raw_index = None;
        tab.view.want_resolve_index = None;

        if entries.is_empty() {
            tab.view.close_completions();
            if explicit {
                self.note = "No completions".to_string();
            }
            return;
        }
        tab.view.entries = entries;
        tab.view.refilter_completions(&tab.doc);

        if accept_now {
            if let Some(&raw_idx) = tab.view.filtered_indices.first() {
                if let Some(entry) = tab.view.entries.get(raw_idx).cloned() {
                    let inside_call =
                        editor::apply_completion(&mut tab.doc, &entry, auto_close_braces);
                    tab.view.close_completions();
                    tab.view.ensure_caret = true;
                    tab.view.solid_caret_until = now + 0.6;
                    tab.view.columns_revision = u64::MAX;
                    if inside_call {
                        tab.view.want_signature_help = true;
                        tab.view.signature_line = Some(tab.doc.line_of(tab.doc.caret()));
                    }
                    return;
                }
            }
        }

        if tab.view.filtered_indices.is_empty() && explicit {
            self.note = "No completions".to_string();
        }
    }

    fn apply_resolved_completion(
        &mut self,
        label: &str,
        detail: Option<String>,
        docs: Option<String>,
    ) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        for entry in &mut tab.view.entries {
            if entry.label == label {
                if let Some(d) = detail.as_ref() {
                    entry.detail = Some(d.clone());
                }
                if let Some(doc) = docs.as_ref() {
                    entry.documentation = Some(doc.clone());
                }
                entry.raw_resolve = None;
            }
        }
    }

    fn jump_to_location(&mut self, target: LocationTarget, now: f64) {
        let Some(path) = quip_lsp::uri_to_path(&target.uri) else {
            self.note = "Could not open definition URI".to_string();
            return;
        };
        self.open_path(path);
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let offset = tab.doc.offset_from_lsp(target.line, target.character);
            tab.doc.place(offset, false);
            tab.view.ensure_caret = true;
            tab.view.solid_caret_until = now + 0.6;
            tab.view.close_completions();
            tab.view.hover_info = None;
            tab.view.hover_candidate = None;
        }
    }

    fn tab_has_lsp(&self, index: usize) -> bool {
        let Some(tab) = self.tabs.get(index) else {
            return false;
        };
        if tab.path.is_none() || tab.lsp_command.is_none() {
            return false;
        }
        if let Some(key) = tab_key(tab) {
            if self.services.failed.contains_key(&key) {
                return false;
            }
        }
        true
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

    fn invalidate_lsp_resolution(&mut self) {
        self.services.lsp_generation = self.services.lsp_generation.wrapping_add(1).max(1);
        self.services.failed.clear();
        self.settings_panel.invalidate_lsp_preview();
        if self.note.contains("not found") {
            self.note.clear();
        }
    }

    fn launch_for(
        &mut self,
        feature_id: &str,
        lsp: &quip_extensions::ProcessSpec,
        root: &Path,
        file: &Path,
    ) -> (Result<LspLaunch, String>, String) {
        if feature_id != "python" {
            let resolve_ctx = LspResolveContext {
                project_folder: self.project.root.as_deref(),
                local_lsp_dir: &self.settings.local_lsp_dir,
                override_path: self.settings.lsp_servers.get(feature_id).map(String::as_str),
                global_lsp_dir: &self.settings.global_lsp_dir,
                bundled_venv_server: None,
                path_env: None,
                home_dir: None,
            };
            return match resolve_lsp_command(feature_id, &lsp.command, &resolve_ctx) {
                Some(resolved) => {
                    let cmd = resolved.executable.to_string_lossy().into_owned();
                    let tool = cmd.clone();
                    (Ok(LspLaunch::new(cmd, lsp.args.clone())), tool)
                }
                None => (
                    Err(format_lsp_not_found(
                        &lsp.command,
                        self.project.root.is_some(),
                        &self.settings.local_lsp_dir,
                    )),
                    format!("missing:{}", lsp.command),
                ),
            };
        }

        self.ensure_pythons(root, file);
        let interpreter = self.active_python(root);
        let bundled = interpreter
            .as_ref()
            .and_then(|interp| interp.bundled_server(&lsp.command));
        let resolve_ctx = LspResolveContext {
            project_folder: self.project.root.as_deref(),
            local_lsp_dir: &self.settings.local_lsp_dir,
            override_path: self.settings.lsp_servers.get("python").map(String::as_str),
            global_lsp_dir: &self.settings.global_lsp_dir,
            bundled_venv_server: bundled.as_deref(),
            path_env: None,
            home_dir: None,
        };
        let py_key = interpreter
            .as_ref()
            .map(|interp| interp.python.display().to_string())
            .unwrap_or_default();

        match resolve_lsp_command("python", &lsp.command, &resolve_ctx) {
            Some(resolved) => {
                let cmd = resolved.executable.to_string_lossy().into_owned();
                let tool = format!("{cmd}|{py_key}");
                let mut launch = LspLaunch::new(cmd, lsp.args.clone());
                if let Some(interpreter) = interpreter {
                    let settings = language_server_settings(&interpreter);
                    launch.env = interpreter.process_env();
                    launch.initialization_options = settings.clone();
                    launch.settings = settings;
                }
                (Ok(launch), tool)
            }
            None => (
                Err(format_lsp_not_found(
                    &lsp.command,
                    self.project.root.is_some(),
                    &self.settings.local_lsp_dir,
                )),
                format!("missing:{}|{py_key}", lsp.command),
            ),
        }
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

    fn active_python_ref(&self) -> Option<&PythonInterpreter> {
        let root = self
            .tabs
            .get(self.active)
            .and_then(|tab| tab.lsp_root.as_deref())?;
        let project = self.pythons.get(root)?;
        if let Some(path) = &project.selected {
            if let Some(found) = project.interpreters.iter().find(|item| &item.python == path) {
                return Some(found);
            }
        }
        project.interpreters.first()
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
                tab.lsp_generation = 0;
                tab.diagnostics
                    .retain(|diag| diag.origin != DiagnosticOrigin::LanguageServer);
            }
        }
        self.settings_panel.invalidate_lsp_preview();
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

        let needs_resolve = self.tabs[index].lsp_generation != self.services.lsp_generation
            || self.tabs[index].lsp_root.is_none()
            || self.tabs[index].uri.is_none();

        if needs_resolve {
            let root = quip_extensions::find_project_root(
                &path,
                &lsp.root_markers,
                self.project.root.as_deref(),
            );
            let (launch_res, tool) = self.launch_for(&feature_id, &lsp, &root, &path);
            let old_uri = self.tabs[index].uri.clone();
            let old_root = self.tabs[index].lsp_root.replace(root.clone());
            let old_tool = std::mem::replace(&mut self.tabs[index].lsp_tool, tool);
            self.tabs[index].uri = Some(quip_lsp::file_uri(&path));
            self.tabs[index].lsp_generation = self.services.lsp_generation;

            if old_root.as_deref() != Some(root.as_path()) || old_tool != self.tabs[index].lsp_tool
            {
                if let Some(prev_root) = old_root {
                    let old_key = ServerKey {
                        feature: feature_id.clone(),
                        root: prev_root,
                        tool: old_tool,
                    };
                    if self.tabs[index].lsp_opened {
                        if let Some(prev_uri) = old_uri.as_deref() {
                            if let Some(client) = self.services.clients.get_mut(&old_key) {
                                client.did_close(prev_uri);
                            }
                        }
                    }
                    let still_used = self
                        .tabs
                        .iter()
                        .any(|tab| tab_key(tab).as_ref() == Some(&old_key));
                    if !still_used {
                        self.services.clients.remove(&old_key);
                        self.services.failed.remove(&old_key);
                    }
                }
                self.tabs[index].lsp_opened = false;
                self.tabs[index]
                    .diagnostics
                    .retain(|diag| diag.origin != DiagnosticOrigin::LanguageServer);
            }

            let key = ServerKey {
                feature: feature_id.clone(),
                root: root.clone(),
                tool: self.tabs[index].lsp_tool.clone(),
            };
            if !self.services.failed.contains_key(&key)
                && !self.services.clients.contains_key(&key)
            {
                let wake_ctx = ctx.clone();
                let spawn_res = launch_res.and_then(|mut launch| {
                    launch.wake = Some(std::sync::Arc::new(move || wake_ctx.request_repaint()));
                    LspClient::spawn(&launch, &root)
                });
                match spawn_res {
                    Ok(client) => {
                        self.services.clients.insert(key, client);
                    }
                    Err(err) => {
                        self.note = err.clone();
                        self.services.failed.insert(key, err);
                        return;
                    }
                }
            }
        }

        let Some(root) = self.tabs[index].lsp_root.clone() else {
            return;
        };
        let Some(uri) = self.tabs[index].uri.clone() else {
            return;
        };
        let key = ServerKey {
            feature: feature_id,
            root,
            tool: self.tabs[index].lsp_tool.clone(),
        };
        if self.services.failed.contains_key(&key) {
            return;
        }

        let language_id = self.tabs[index].language_id.clone();
        let opened = self.tabs[index].lsp_opened;
        let revision = self.tabs[index].doc.revision();
        let sent = self.tabs[index].sent_revision;
        let mut change_at = self.tabs[index].change_at;
        let want = self.tabs[index].view.want_completion;
        let want_sig = self.tabs[index].view.want_signature_help;
        let want_hover = self.tabs[index].view.want_hover_at;
        let want_def = self.tabs[index].view.want_definition_at;
        let resolve_item = self.tabs[index]
            .view
            .want_resolve_index
            .and_then(|idx| self.tabs[index].view.entries.get(idx))
            .and_then(|entry| entry.raw_resolve.clone());
        let urgent_rpc = want || want_sig || want_hover.is_some() || want_def.is_some();
        let needs_save = self.tabs[index].needs_did_save;
        let position = self.tabs[index].doc.lsp_position(self.tabs[index].doc.caret());
        let due = opened
            && revision != sent
            && (urgent_rpc || change_at.is_some_and(|time| now - time >= 0.03));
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
        let mut want_sig = want_sig;
        let mut want_hover = want_hover;
        let mut want_def = want_def;
        let mut resolved_sent = false;
        let mut requested = false;
        let mut hover_rect_sent = None;

        {
            let Some(client) = self.services.clients.get_mut(&key) else {
                return;
            };
            if !client.is_ready() {
                ctx.request_repaint_after(Duration::from_millis(25));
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
                    ctx.request_repaint_after(Duration::from_millis(35));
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
            if let Some(item) = resolve_item.as_ref() {
                client.request_completion_resolve(item);
                resolved_sent = true;
            }
            if want_sig && sent == revision {
                client.request_signature_help(&uri, position.0, position.1);
                want_sig = false;
            }
            if let Some((hl, hc, rect)) = want_hover {
                if sent == revision {
                    client.request_hover(&uri, hl, hc);
                    hover_rect_sent = Some(rect);
                    want_hover = None;
                }
            }
            if let Some((dl, dc)) = want_def {
                if sent == revision {
                    client.request_definition(&uri, dl, dc);
                    want_def = None;
                }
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
        tab.view.want_signature_help = want_sig;
        tab.view.want_hover_at = want_hover;
        tab.view.want_definition_at = want_def;
        if resolved_sent {
            tab.view.want_resolve_index = None;
        }
        if let Some(rect) = hover_rect_sent {
            tab.view.hover_anchor_rect = Some(rect);
        }
        if requested {
            tab.view.pending_epoch = epoch;
            tab.view.completion_immediate = false;
        }
    }

    fn handle_input(&mut self, ui: &egui::Ui, now: f64) -> Option<Command> {
        if self.prompt.is_some() {
            return None;
        }
        if self.settings_panel.open && self.settings_panel.recording.is_some() {
            if let Some(captured) = crate::keymap::capture(ui.ctx()) {
                if self.settings_panel.apply_capture(&mut self.settings, captured) {
                    self.persist_settings();
                }
            }
            return None;
        }
        let target = input::focus_target(ui);
        let mut palette_open = self.palette.open;
        let mut settings_open = self.settings_panel.open;
        let mut find_open = self.find.open;
        let dismissed = if let Some(tab) = self.tabs.get_mut(self.active) {
            input::dismiss_layers(
                ui,
                Some(&mut tab.view),
                &mut palette_open,
                &mut settings_open,
                &mut find_open,
            )
        } else {
            input::dismiss_layers(ui, None, &mut palette_open, &mut settings_open, &mut find_open)
        };
        let was_settings_open = self.settings_panel.open;
        self.palette.open = palette_open;
        if was_settings_open && !settings_open {
            self.settings_panel.close();
        }
        self.find.open = find_open;
        if dismissed {
            if !self.palette.open && !self.settings_panel.open {
                ui.memory_mut(|memory| memory.request_focus(Id::unique(EDITOR_ID)));
            }
            return None;
        }
        if let Some(command) = crate::keymap::dispatch(ui.ctx(), &self.settings.keymap) {
            return Some(command);
        }
        if self.palette.open || self.settings_panel.open {
            return None;
        }
        match target {
            FocusTarget::Editor => {
                let has_lsp = self.tab_has_lsp(self.active);
                let before = self.tabs.get(self.active).map(|tab| tab.doc.revision());
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    input::edit_document(
                        ui,
                        &mut tab.doc,
                        &mut tab.view,
                        self.settings.auto_close_braces,
                        has_lsp,
                        now,
                    );
                }
                let after = self.tabs.get(self.active).map(|tab| tab.doc.revision());
                if before != after {
                    if self.note.starts_with("Saved") {
                        self.note.clear();
                    }
                    self.schedule_unnamed_backup(self.active, now);
                }
                None
            }
            FocusTarget::Palette | FocusTarget::Find | FocusTarget::Settings | FocusTarget::Other => None,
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
            Command::CloseFolder => self.close_folder(),
            Command::NewTab => self.new_tab(),
            Command::NewWindow => self.dialog = Some(Dialog::NewWindow),
            Command::CloseTab => {
                if !self.tabs.is_empty() {
                    self.request_close(self.active);
                }
            }
            Command::NextTab => self.step_tab(true),
            Command::PrevTab => self.step_tab(false),
            Command::ToggleSidebar => {
                self.sidebar = !self.sidebar;
                if self.sidebar && self.settings.reveal_active_file {
                    self.reveal_active_in_tree(false);
                }
            }
            Command::RevealInTree => self.reveal_active_in_tree(true),
            Command::RefreshTree => self.refresh_workspace(now),
            Command::CollapseTree => {
                if let Some(tree) = &mut self.project.tree {
                    tree.collapse_all();
                }
            }
            Command::ToggleSyntax => self.syntax_open = !self.syntax_open,
            Command::ToggleWordWrap => {
                self.settings.word_wrap = !self.settings.word_wrap;
                self.note = if self.settings.word_wrap {
                    "Word wrap: on".to_string()
                } else {
                    "Word wrap: off".to_string()
                };
                self.persist_settings();
            }
            Command::ToggleAutoCloseBraces => {
                self.settings.auto_close_braces = !self.settings.auto_close_braces;
                self.note = if self.settings.auto_close_braces {
                    "Auto-close braces: on".to_string()
                } else {
                    "Auto-close braces: off".to_string()
                };
                self.persist_settings();
            }
            Command::ToggleLineSeparators => {
                self.settings.line_separators = !self.settings.line_separators;
                self.note = if self.settings.line_separators {
                    "Notebook line separators: on".to_string()
                } else {
                    "Notebook line separators: off".to_string()
                };
                self.persist_settings();
            }
            Command::SelectColorProfile => {
                self.settings_panel.close();
                self.open_palette(PaletteMode::ColorProfiles, now);
            }
            Command::ToggleDayNight => {
                let label = self.settings.toggle_day_night(self.last_system_theme);
                self.note = format!("Color profile: {label}");
                self.persist_settings();
            }
            Command::OpenAppearance => {
                self.palette.open = false;
                self.settings_panel.show_page(SettingsPage::Appearance);
            }
            Command::Find => self.open_find(),
            Command::FindNext => self.find_jump(true),
            Command::FindPrev => self.find_jump(false),
            Command::GoToFile => {
                self.settings_panel.close();
                self.open_palette(PaletteMode::Files, now);
            }
            Command::GoToLine => {
                self.settings_panel.close();
                self.open_palette(PaletteMode::GoToLine, now);
            }
            Command::GoToDefinition => {
                if !self.tab_has_lsp(self.active) {
                    self.note = "Save the file or configure a language server to go to definition"
                        .to_string();
                } else if let Some(tab) = self.tabs.get_mut(self.active) {
                    let pos = tab.doc.lsp_position(tab.doc.caret());
                    tab.view.want_definition_at = Some(pos);
                }
            }
            Command::ShowHover => {
                if !self.tab_has_lsp(self.active) {
                    self.note = "No language server active for documentation".to_string();
                } else if let Some(tab) = self.tabs.get_mut(self.active) {
                    let pos = tab.doc.lsp_position(tab.doc.caret());
                    let caret_pt = tab
                        .view
                        .last_caret_pos
                        .unwrap_or(egui::pos2(120.0, 96.0));
                    let rect = egui::Rect::from_min_size(caret_pt, egui::vec2(24.0, 20.0));
                    tab.view.want_hover_at = Some((pos.0, pos.1, rect));
                }
            }
            Command::CommandPalette => {
                self.settings_panel.close();
                self.open_palette(PaletteMode::Commands, now);
            }
            Command::OpenSettings => {
                self.palette.open = false;
                if self.settings_panel.open && self.settings_panel.page == SettingsPage::General {
                    self.settings_panel.close();
                } else {
                    self.settings_panel.show_page(SettingsPage::General);
                }
            }
            Command::OpenLanguageServers => {
                self.palette.open = false;
                self.settings_panel.show_page(SettingsPage::LanguageServers);
            }
            Command::KeyboardShortcuts => {
                self.palette.open = false;
                self.settings_panel.show_page(SettingsPage::Shortcuts);
            }
            Command::ShowFeatures => {
                self.settings_panel.close();
                self.open_palette(PaletteMode::Features, now);
            }
            Command::ReloadFeatures => self.reload_features(),
            Command::RestartLanguageServer => self.restart_lsp(),
            Command::SelectPython => {
                self.settings_panel.close();
                self.open_python_palette(now);
            }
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

    fn new_tab(&mut self) {
        let title = self.fresh_title();
        let tab = Tab::blank(self.alloc_id(), Document::default(), title);
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
    }

    fn step_tab(&mut self, forward: bool) {
        if self.tabs.len() <= 1 {
            return;
        }
        let next = if forward {
            (self.active + 1) % self.tabs.len()
        } else if self.active == 0 {
            self.tabs.len() - 1
        } else {
            self.active - 1
        };
        self.select_tab(next);
    }

    fn select_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.active = index;
        if self.sidebar && self.settings.reveal_active_file {
            self.reveal_active_in_tree(false);
        }
    }

    fn persist_settings(&mut self) {
        let Some(path) = self.settings_file.clone() else {
            return;
        };
        if let Err(err) = self.settings.save(&path) {
            self.note = err;
        }
    }

    fn open_folder(&mut self, root: PathBuf) {
        let root = normalize_path(root);
        let previous_root = self.backup_root();
        self.project.root = Some(root.clone());
        self.project.tree = Some(quip_project::FileTree::new(root, self.settings.show_hidden_files));
        self.project.scroll_to_row = None;
        self.project.files.clear();
        self.project.choices.clear();
        self.project.choices_root = None;
        self.project.choices_count = 0;
        self.project.scanned_at = -10.0;
        if self.settings.tree_on_open_folder {
            self.sidebar = true;
        }
        if self.sidebar && self.settings.reveal_active_file {
            self.reveal_active_in_tree(false);
        }
        self.invalidate_lsp_resolution();
        self.remap_unnamed_backups(&previous_root);
        self.restore_unnamed_backups();
    }

    fn close_folder(&mut self) {
        let previous_root = self.backup_root();
        self.project = Project::default();
        self.launch_file_dir = None;
        self.sidebar = false;
        self.invalidate_lsp_resolution();
        self.remap_unnamed_backups(&previous_root);
    }

    fn refresh_workspace(&mut self, now: f64) {
        if let Some(tree) = &mut self.project.tree {
            tree.refresh();
        }
        self.refresh_files(now, true);
    }

    fn reveal_active_in_tree(&mut self, explicit: bool) {
        let Some(path) = self.tabs.get(self.active).and_then(|tab| tab.path.clone()) else {
            if explicit {
                self.note = "Save this file first to reveal it in the file tree".to_string();
            }
            return;
        };
        let Some(tree) = &mut self.project.tree else {
            if explicit {
                self.note = "Open a folder to reveal files in the file tree".to_string();
            }
            return;
        };
        if let Some(row) = tree.reveal(&path) {
            if explicit {
                self.sidebar = true;
            }
            self.project.scroll_to_row = Some(row);
        } else if explicit {
            self.note = "Active file is outside the open folder".to_string();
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
        self.delete_tab_backup(index);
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
        tab.lsp_generation = 0;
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
        self.delete_tab_backup(index);
        let tab = &mut self.tabs[index];
        tab.path = Some(path.to_path_buf());
        tab.welcome = false;
        tab.backup_id = None;
        tab.last_backed_revision = None;
        tab.backup_due_at = None;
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
            if let (Some(tree), Some(parent)) = (&mut self.project.tree, path.parent()) {
                tree.refresh_dir(parent);
            }
            self.project.scanned_at = -10.0;
            self.project.choices.clear();
            if self.sidebar && self.settings.reveal_active_file && index == self.active {
                self.reveal_active_in_tree(false);
            }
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
        tab.lsp_generation = 0;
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
        let path = normalize_path(path);
        if path.is_dir() {
            self.open_folder(path);
            return;
        }
        if let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.path.as_ref().is_some_and(|open| paths_equal(open, &path)))
        {
            self.select_tab(index);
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
        if self.sidebar && self.settings.reveal_active_file {
            self.reveal_active_in_tree(false);
        }
        self.note.clear();
    }

    fn reload_features(&mut self) {
        self.services.clients.clear();
        self.services.failed.clear();
        self.services.lsp_generation = self.services.lsp_generation.wrapping_add(1).max(1);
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
            self.tabs[index].lsp_generation = 0;
            self.bind_language(index);
        }
        self.settings_panel.invalidate_lsp_preview();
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
        for tab in &mut self.tabs {
            if tab_key(tab).as_ref() == Some(&key) {
                tab.lsp_opened = false;
                tab.lsp_generation = 0;
            }
        }
        self.settings_panel.invalidate_lsp_preview();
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
        if !force && now - self.project.scanned_at < 2.0 {
            return;
        }
        self.project.files = quip_project::list_files(&root, 4_000, self.settings.show_hidden_files);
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
        if matches!(dialog, Dialog::NewWindow) {
            // Rendered each frame in `step` until the user chooses.
            self.dialog = Some(dialog);
            return;
        }
        match dialog {
            Dialog::NewWindow => unreachable!("handled above"),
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
                    .map(Tab::name)
                    .filter(|name| !name.is_empty())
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
            Dialog::BrowseLsp(req) => {
                let home = std::env::var_os("HOME").map(PathBuf::from);
                match req {
                    LspBrowseRequest::LocalFolder => {
                        let mut picker = rfd::FileDialog::new();
                        if let Some(dir) = self.project.root.clone().or_else(|| self.dialog_dir()) {
                            picker = picker.set_directory(dir);
                        }
                        if let Some(chosen) = picker.pick_folder() {
                            self.settings.local_lsp_dir = settings::abbreviate_path(
                                &chosen,
                                self.project.root.as_deref(),
                                home.as_deref(),
                            );
                            self.invalidate_lsp_resolution();
                            self.persist_settings();
                        }
                    }
                    LspBrowseRequest::GlobalFolder => {
                        let mut picker = rfd::FileDialog::new();
                        let start = expand_user_path(
                            &self.settings.global_lsp_dir,
                            None,
                            home.as_deref(),
                        )
                        .filter(|p| p.is_dir())
                        .or_else(|| home.clone());
                        if let Some(dir) = start {
                            picker = picker.set_directory(dir);
                        }
                        if let Some(chosen) = picker.pick_folder() {
                            self.settings.global_lsp_dir =
                                settings::abbreviate_path(&chosen, None, home.as_deref());
                            self.invalidate_lsp_resolution();
                            self.persist_settings();
                        }
                    }
                    LspBrowseRequest::ServerExecutable { feature_id } => {
                        let mut picker = rfd::FileDialog::new();
                        let start = expand_user_path(
                            &self.settings.global_lsp_dir,
                            None,
                            home.as_deref(),
                        )
                        .filter(|p| p.is_dir())
                        .or_else(|| self.dialog_dir());
                        if let Some(dir) = start {
                            picker = picker.set_directory(dir);
                        }
                        if let Some(chosen) = picker.pick_file() {
                            let formatted =
                                settings::abbreviate_path(&chosen, None, home.as_deref());
                            self.settings.lsp_servers.insert(feature_id, formatted);
                            self.invalidate_lsp_resolution();
                            self.persist_settings();
                        }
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

    fn goto_line(&mut self, line_one_based: usize, now: f64) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        tab.doc.goto_line_end(line_one_based);
        tab.view.ensure_caret = true;
        tab.view.solid_caret_until = now + 0.6;
        tab.view.completion_open = false;
    }

    fn color_profile_rows(&self) -> Vec<InterpreterRow> {
        let mut rows = Vec::new();
        for &preset in theme::BUILTIN_PROFILES {
            let active = theme::BuiltinProfile::from_id(&self.settings.color_profile) == Some(preset);
            let label = if active {
                format!("{}  ·  in use", preset.label())
            } else {
                preset.label().to_string()
            };
            rows.push(InterpreterRow {
                label,
                detail: preset.category().to_string(),
                choice: PaletteChoice::ColorProfile(preset.id().to_string()),
            });
        }
        for saved in &self.settings.custom_profiles {
            let active = self
                .settings
                .color_profile
                .trim()
                .eq_ignore_ascii_case(&saved.name);
            let label = if active {
                format!("{}  ·  in use", saved.name)
            } else {
                saved.name.clone()
            };
            let detail = if saved.dark {
                "Saved · Night".to_string()
            } else {
                "Saved · Day".to_string()
            };
            rows.push(InterpreterRow {
                label,
                detail,
                choice: PaletteChoice::ColorProfile(saved.name.clone()),
            });
        }
        rows.push(InterpreterRow {
            label: "Customize Color Profiles in Settings…".to_string(),
            detail: String::new(),
            choice: PaletteChoice::Command(Command::OpenAppearance),
        });
        rows
    }

    fn apply_palette(&mut self, choice: PaletteChoice, now: f64) {
        match choice {
            PaletteChoice::Open(path) => {
                self.palette.open = false;
                self.open_path(path);
            }
            PaletteChoice::GoToLine(line) => {
                self.palette.open = false;
                self.goto_line(line, now);
            }
            PaletteChoice::ColorProfile(id) => {
                self.palette.open = false;
                self.settings.select_profile(id, self.last_system_theme);
                self.note = format!("Color profile: {}", self.settings.active_profile_label());
                self.persist_settings();
            }
            PaletteChoice::Python(path) => {
                self.palette.open = false;
                self.select_python(path);
            }
            PaletteChoice::Command(command) => match command {
                Command::GoToFile => self.open_palette(PaletteMode::Files, now),
                Command::GoToLine => self.open_palette(PaletteMode::GoToLine, now),
                Command::SelectColorProfile => self.open_palette(PaletteMode::ColorProfiles, now),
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
            // `take()` already cleared the prompt; leave it dismissed.
            PromptAction::Cancel => {}
        }
    }

    fn schedule_unnamed_backup(&mut self, index: usize, now: f64) {
        let needs_title = {
            let Some(tab) = self.tabs.get_mut(index) else {
                return;
            };
            if !tab.should_backup() {
                return;
            }
            let was_welcome = tab.welcome;
            if was_welcome {
                tab.welcome = false;
            }
            tab.backup_due_at = Some(now + backup::IDLE_SECS);
            was_welcome && tab.title_hint == "Welcome"
        };
        if needs_title {
            let title = self.fresh_title();
            if let Some(tab) = self.tabs.get_mut(index) {
                tab.title_hint = title;
            }
        }
    }

    fn pump_unnamed_backups(&mut self, ctx: &egui::Context, now: f64) {
        let mut due = false;
        let mut soonest: Option<f64> = None;
        for tab in &self.tabs {
            if let Some(at) = tab.backup_due_at {
                if at <= now {
                    due = true;
                } else {
                    soonest = Some(soonest.map_or(at, |s| s.min(at)));
                }
            }
        }
        if due {
            self.flush_due_unnamed_backups(now, false);
        }
        if let Some(at) = soonest {
            let delay_ms = ((at - now).max(0.0) * 1000.0).ceil() as u64;
            ctx.request_repaint_after(Duration::from_millis(delay_ms.max(50)));
        }
    }

    /// Writes unnamed backups that are due, or all pending diffs when `force`.
    pub fn flush_unnamed_backups(&mut self) {
        self.flush_due_unnamed_backups(f64::MAX, true);
    }

    fn flush_due_unnamed_backups(&mut self, now: f64, force: bool) {
        let root = self.backup_root();
        let mut dirty_write = false;
        for index in 0..self.tabs.len() {
            let should = {
                let tab = &self.tabs[index];
                if !tab.should_backup() {
                    false
                } else if force {
                    tab.last_backed_revision != Some(tab.doc.revision())
                        || tab.backup_id.is_none() && tab.doc.is_dirty()
                } else {
                    tab.backup_due_at.is_some_and(|at| at <= now)
                        && tab.last_backed_revision != Some(tab.doc.revision())
                }
            };
            if !should {
                if let Some(tab) = self.tabs.get_mut(index) {
                    if tab.backup_due_at.is_some_and(|at| at <= now) {
                        tab.backup_due_at = None;
                    }
                }
                continue;
            }
            if self.persist_unnamed_tab(index, &root).is_ok() {
                dirty_write = true;
            }
        }
        if dirty_write {
            let _ = self.rewrite_backup_index(&root);
        }
    }

    fn persist_unnamed_tab(&mut self, index: usize, root: &Path) -> Result<(), String> {
        let tab = self.tabs.get_mut(index).ok_or_else(|| "missing tab".to_string())?;
        if tab.welcome && tab.doc.is_dirty() {
            tab.welcome = false;
        }
        if tab.backup_id.is_none() {
            tab.backup_id = Some(backup::new_backup_id());
        }
        let id = tab.backup_id.clone().unwrap();
        let text = tab.doc.text();
        let revision = tab.doc.revision();
        backup::write_buffer(root, &id, &text)?;
        tab.last_backed_revision = Some(revision);
        tab.backup_due_at = None;
        Ok(())
    }

    fn rewrite_backup_index(&self, root: &Path) -> Result<(), String> {
        let tabs: Vec<BackupEntry> = self
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(index, tab)| {
                let id = tab.backup_id.as_ref()?;
                if tab.path.is_some() {
                    return None;
                }
                Some(BackupEntry {
                    id: id.clone(),
                    title_hint: tab.title_hint.clone(),
                    caret: tab.doc.caret(),
                    active: index == self.active,
                })
            })
            .collect();
        backup::save_index(root, &BackupIndex { tabs })
    }

    fn delete_tab_backup(&mut self, index: usize) {
        let Some(id) = self.tabs.get(index).and_then(|tab| tab.backup_id.clone()) else {
            return;
        };
        let root = self.backup_root();
        if let Err(err) = backup::remove_entry(&root, &id) {
            self.note = err;
        }
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.backup_id = None;
            tab.last_backed_revision = None;
            tab.backup_due_at = None;
        }
    }

    fn remap_unnamed_backups(&mut self, previous_root: &Path) {
        let next_root = self.backup_root();
        if previous_root == next_root {
            return;
        }
        for index in 0..self.tabs.len() {
            let Some(id) = self.tabs.get(index).and_then(|tab| tab.backup_id.clone()) else {
                continue;
            };
            if self.tabs[index].path.is_some() {
                continue;
            }
            let text = self.tabs[index].doc.text();
            let _ = backup::remove_entry(previous_root, &id);
            if let Err(err) = backup::write_buffer(&next_root, &id, &text) {
                self.note = err;
                continue;
            }
            let revision = self.tabs[index].doc.revision();
            self.tabs[index].last_backed_revision = Some(revision);
            self.tabs[index].backup_due_at = None;
        }
        let _ = self.rewrite_backup_index(&next_root);
    }

    fn restore_unnamed_backups(&mut self) {
        let root = self.backup_root();
        let index = backup::load_index(&root);
        if index.tabs.is_empty() {
            return;
        }
        let existing: HashSet<String> = self
            .tabs
            .iter()
            .filter_map(|tab| tab.backup_id.clone())
            .collect();
        let only_clean_welcome = self.tabs.len() == 1
            && self.tabs[0].welcome
            && !self.tabs[0].doc.is_dirty()
            && self.tabs[0].path.is_none();

        let mut restored: Vec<(Tab, bool)> = Vec::new();
        for entry in index.tabs {
            if existing.contains(&entry.id) {
                continue;
            }
            let Ok(text) = backup::read_buffer(&root, &entry.id) else {
                continue;
            };
            let mut doc = Document::from_text(&text);
            doc.mark_dirty();
            let caret = entry.caret.min(doc.len_chars());
            doc.place(caret, false);
            let mut tab = Tab::blank(self.alloc_id(), doc, entry.title_hint);
            tab.backup_id = Some(entry.id);
            tab.last_backed_revision = Some(tab.doc.revision());
            restored.push((tab, entry.active));
        }
        if restored.is_empty() {
            return;
        }
        if only_clean_welcome {
            self.tabs.clear();
            self.active = 0;
        }
        let mut active_index = None;
        for (tab, active) in restored {
            if active {
                active_index = Some(self.tabs.len());
            }
            self.tabs.push(tab);
        }
        if let Some(index) = active_index {
            self.active = index;
        } else if only_clean_welcome {
            self.active = 0;
        }
    }

    fn handle_close_request(&mut self, ui: &egui::Ui) {
        let close = ui.input(|input| input.viewport().close_requested());
        if close {
            self.flush_unnamed_backups();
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

fn normalize_path(path: PathBuf) -> PathBuf {
    if path.is_relative() {
        if let Ok(canonical) = path.canonicalize() {
            return canonical;
        }
        if let Ok(cwd) = std::env::current_dir() {
            return cwd.join(path);
        }
    }
    path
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

struct ChildWindow {
    id: u64,
    app: QuipApp,
}

/// Top-level eframe app: root window plus optional deferred/immediate child windows.
pub struct QuipHost {
    root: QuipApp,
    children: Vec<ChildWindow>,
    next_window_id: u64,
}

impl QuipHost {
    pub fn new(cc: &eframe::CreationContext<'_>, startup_paths: Vec<PathBuf>) -> Self {
        Self {
            root: QuipApp::new(cc, startup_paths),
            children: Vec::new(),
            next_window_id: 1,
        }
    }

    fn drain_spawns(app: &mut QuipApp) -> Option<SpawnWindow> {
        app.spawn_window.take()
    }

    fn spawn(&mut self, kind: SpawnWindow, from_root: bool) {
        let source = if from_root {
            &self.root
        } else {
            // Spawn requests originate from the focused child; use the last child as source.
            self.children.last().map(|child| &child.app).unwrap_or(&self.root)
        };
        let child = source.spawn_sibling(kind);
        let id = self.next_window_id;
        self.next_window_id += 1;
        self.children.push(ChildWindow { id, app: child });
    }

    fn flush_all(&mut self) {
        self.root.flush_unnamed_backups();
        for child in &mut self.children {
            child.app.flush_unnamed_backups();
        }
    }
}

impl eframe::App for QuipHost {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.root.colors.clear()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.root.step(ui);
        if let Some(kind) = Self::drain_spawns(&mut self.root) {
            self.spawn(kind, true);
        }

        let ctx = ui.ctx().clone();
        let mut closed = Vec::new();
        let mut spawn_from_child: Option<(usize, SpawnWindow)> = None;

        let child_ids: Vec<u64> = self.children.iter().map(|child| child.id).collect();
        for (index, child_id) in child_ids.into_iter().enumerate() {
            let Some(child) = self.children.get_mut(index) else {
                continue;
            };
            let viewport_id = egui::ViewportId::from_hash_of(("quip-window", child_id));
            let builder = egui::ViewportBuilder::default()
                .with_inner_size([1080.0, 720.0])
                .with_min_inner_size([680.0, 420.0])
                .with_title("Quip")
                .with_app_id("dev.quip.editor");

            let mut close_child = false;
            let mut spawn_kind = None;
            ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
                if ui.input(|input| input.viewport().close_requested()) {
                    child.app.flush_unnamed_backups();
                    close_child = true;
                }
                child.app.step(ui);
                spawn_kind = child.app.spawn_window.take();
            });
            if close_child {
                closed.push(index);
            }
            if let Some(kind) = spawn_kind {
                spawn_from_child = Some((index, kind));
            }
        }

        for index in closed.into_iter().rev() {
            if index < self.children.len() {
                self.children.remove(index);
            }
        }

        if let Some((index, kind)) = spawn_from_child {
            let child = if index < self.children.len() {
                self.children[index].app.spawn_sibling(kind)
            } else {
                self.root.spawn_sibling(kind)
            };
            let id = self.next_window_id;
            self.next_window_id += 1;
            self.children.push(ChildWindow { id, app: child });
        }
    }

    fn on_exit(&mut self) {
        self.flush_all();
    }
}

impl QuipApp {
    pub(crate) fn step(&mut self, ui: &mut egui::Ui) {
        self.sync_theme(ui.ctx());
        self.handle_close_request(ui);
        let now = ui.input(|input| input.time);
        let accept_external_opens = ui.input(|input| input.focused);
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
        if accept_external_opens {
            for path in crate::macos_open::take_opened_files() {
                self.note_launch_file(&path);
                self.open_path(path);
            }
        }

        let command = self.handle_input(ui, now);
        self.apply(command, now);
        self.pump(ui.ctx(), now);
        self.pump_unnamed_backups(ui.ctx(), now);

        let colors = self.colors.clone();
        let modal_open = self.palette.open
            || self.settings_panel.open
            || self.prompt.is_some()
            || matches!(self.dialog, Some(Dialog::NewWindow));
        if modal_open {
            chrome::dismiss_tab_popup(ui.ctx());
        }
        let titles: Vec<String> = self.tabs.iter().map(Tab::name).collect();
        let paths: Vec<Option<String>> = if modal_open {
            vec![None; self.tabs.len()]
        } else {
            self.tabs.iter().map(Tab::full_path).collect()
        };
        let views: Vec<TabView<'_>> = titles
            .iter()
            .enumerate()
            .map(|(index, title)| TabView {
                title,
                path: paths[index].as_deref(),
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
        match status_action {
            chrome::StatusAction::SelectInterpreter => self.open_python_palette(now),
            chrome::StatusAction::OpenLanguageServers => {
                self.palette.open = false;
                self.settings_panel.show_page(SettingsPage::LanguageServers);
            }
            chrome::StatusAction::GoToLine => {
                self.settings_panel.close();
                self.open_palette(PaletteMode::GoToLine, now);
            }
            chrome::StatusAction::None => {}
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

        let new_tab_hint = self.settings.keymap.label(Command::NewTab);
        Panel::top("tabs")
            .exact_size(34.0)
            .frame(panel_frame(colors.chrome, colors.border))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                tab_action = chrome::tabs(ui, &views, &new_tab_hint, &colors);
            });

        let mut sidebar_action = SidebarAction::None;
        if self.sidebar {
            let active_path = self.tabs.get(self.active).and_then(|tab| tab.path.clone());
            let open_folder_hint = self.settings.keymap.label(Command::OpenFolder);
            let scroll_to_row = self.project.scroll_to_row.take();
            egui::Panel::left("files")
                .resizable(true)
                .default_size(220.0)
                .size_range(160.0..=420.0)
                .frame(panel_frame(colors.chrome, colors.border))
                .show(ui, |ui| {
                    if let Some(tree) = &mut self.project.tree {
                        sidebar_action = crate::project::show_tree(
                            ui,
                            tree,
                            active_path.as_deref(),
                            scroll_to_row,
                            &colors,
                        );
                    } else {
                        sidebar_action = crate::project::show_empty(ui, &open_folder_hint, &colors);
                    }
                });
        }
        match sidebar_action {
            SidebarAction::None => {}
            SidebarAction::OpenFile(path) => {
                self.open_path(path);
                ui.memory_mut(|memory| memory.request_focus(Id::unique(EDITOR_ID)));
            }
            SidebarAction::OpenFolderDialog => self.dialog = Some(Dialog::OpenFolder),
            SidebarAction::CloseFolder => self.close_folder(),
            SidebarAction::RevealActive => self.reveal_active_in_tree(true),
            SidebarAction::Refresh => self.refresh_files(now, true),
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
        let editor_options = editor::EditorOptions {
            word_wrap: self.settings.word_wrap,
            line_separators: self.settings.line_separators,
            separator_color: self.settings.effective_separator_color(&colors),
            auto_close_braces: self.settings.auto_close_braces,
            has_lsp: self.tab_has_lsp(self.active),
        };
        let mut close_overlays = false;
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(colors.editor_bg))
            .show(ui, |ui| {
                if self.tabs.is_empty() {
                    chrome::empty_state(ui, &self.settings.keymap, &colors);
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
                    editor_options,
                    &colors,
                );
                close_overlays = output.clicked;
            });
        // Flush any LSP requests armed during `editor::show` (`⌘+Click`, hover, or doc resolve)
        // immediately on the same frame so there is zero extra frame delay.
        if let Some(tab) = self.tabs.get(self.active) {
            if tab.view.want_definition_at.is_some()
                || tab.view.want_hover_at.is_some()
                || tab.view.want_resolve_index.is_some()
                || tab.view.want_signature_help
                || tab.view.want_completion
            {
                self.sync_one(self.active, now, ui.ctx());
            }
        }
        if close_overlays {
            self.palette.open = false;
            if self.settings_panel.recording.is_none() {
                self.settings_panel.close();
            }
        }

        match tab_action {
            chrome::TabAction::Select(index) => {
                self.select_tab(index);
                ui.memory_mut(|memory| memory.request_focus(Id::unique(EDITOR_ID)));
            }
            chrome::TabAction::Close(index) => self.request_close(index),
            chrome::TabAction::New => {
                self.new_tab();
                ui.memory_mut(|memory| memory.request_focus(Id::unique(EDITOR_ID)));
            }
            chrome::TabAction::None => {}
        }

        if self.palette.open {
            let wants_files = self.palette.mode == PaletteMode::Files
                || (self.palette.mode == PaletteMode::Commands && !self.palette.query.trim().is_empty());
            if wants_files {
                self.refresh_files(now, false);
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
            let profile_rows = if self.palette.mode == PaletteMode::ColorProfiles {
                self.color_profile_rows()
            } else {
                Vec::new()
            };
            let doc_lines = self.tabs.get(self.active).map(|tab| {
                let (line, _) = tab.doc.caret_line_col();
                (line + 1, tab.doc.line_count())
            });
            let choice = chrome::palette(
                ui,
                &mut self.palette,
                &self.settings.keymap,
                &self.project.choices,
                &feature_rows,
                &interpreter_rows,
                &profile_rows,
                doc_lines,
                &colors,
            );
            if let Some(choice) = choice {
                self.apply_palette(choice, now);
                self.sync_theme(ui.ctx());
                if !self.palette.open && !self.settings_panel.open && !self.find.open {
                    ui.memory_mut(|memory| memory.request_focus(Id::unique(EDITOR_ID)));
                }
            }
        }

        if self.settings_panel.open {
            let prev_hidden = self.settings.show_hidden_files;
            let py_interp = self.active_python_ref().cloned();
            let lsp_ctx = LspSettingsContext {
                host: &self.host,
                project_folder: self.project.root.as_deref(),
                python_interpreter: py_interp.as_ref(),
            };
            let settings_out = settings::show(
                ui,
                &mut self.settings_panel,
                &mut self.settings,
                self.settings_file.as_deref(),
                &lsp_ctx,
                &colors,
            );
            if let Some(browse) = self.settings_panel.pending_browse.take() {
                self.dialog = Some(Dialog::BrowseLsp(browse));
            }
            if settings_out.lsp_changed {
                self.invalidate_lsp_resolution();
            }
            if settings_out.changed {
                if self.settings.show_hidden_files != prev_hidden {
                    if let Some(tree) = &mut self.project.tree {
                        tree.set_show_hidden(self.settings.show_hidden_files);
                    }
                    self.project.scanned_at = -10.0;
                    self.project.files.clear();
                    self.project.choices.clear();
                }
                self.sync_theme(ui.ctx());
                self.persist_settings();
            }
        }

        if let Some(Prompt::Close(index)) = self.prompt {
            let name = self.tabs.get(index).map(Tab::name).unwrap_or_else(|| "This file".to_string());
            if let Some(action) = chrome::unsaved(ui, &name, &colors) {
                self.apply_prompt(action);
            }
        }

        if matches!(self.dialog, Some(Dialog::NewWindow)) {
            if let Some(choice) = chrome::new_window(ui, &colors) {
                self.dialog = None;
                match choice {
                    NewWindowChoice::SameWorkspace => {
                        self.spawn_window = Some(SpawnWindow::SameWorkspace);
                    }
                    NewWindowChoice::BlankWorkspace => {
                        self.spawn_window = Some(SpawnWindow::BlankWorkspace);
                    }
                    NewWindowChoice::Cancel => {}
                }
            }
        }

        let folder_suffix = self
            .project
            .tree
            .as_ref()
            .map(|tree| format!(" — {}", tree.root_name()))
            .unwrap_or_default();
        let title = self
            .tabs
            .get(self.active)
            .map(|tab| {
                if tab.doc.is_dirty() {
                    format!("● {}{folder_suffix} — Quip", tab.name())
                } else {
                    format!("{}{folder_suffix} — Quip", tab.name())
                }
            })
            .unwrap_or_else(|| {
                if folder_suffix.is_empty() {
                    "Quip".to_string()
                } else {
                    format!("{} — Quip", folder_suffix.trim_start_matches(" — "))
                }
            });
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

    fn mac_mods(command: bool, alt: bool, shift: bool) -> egui::Modifiers {
        egui::Modifiers {
            alt,
            ctrl: false,
            shift,
            mac_cmd: command,
            command,
        }
    }

    fn key_input_at(
        time: f64,
        key: egui::Key,
        modifiers: egui::Modifiers,
        typed_text: Option<&str>,
    ) -> egui::RawInput {
        let mut events = vec![egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        }];
        if let Some(text) = typed_text {
            events.push(egui::Event::Text(text.to_string()));
        }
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

    #[test]
    fn opening_directory_shows_file_tree_while_single_file_stays_minimal() {
        let root = std::env::temp_dir().join(format!("quip-app-dir-test-{}", std::process::id()));
        quip_project::make_fixture(&root, 40).expect("fixture");
        let single_file = root.join("README.md");
        let nested_file = root.join("pkg_000/mod_001/file_00025.rs");

        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();

        // Opening a single file keeps the minimalistic editor view (sidebar hidden).
        app.open_path(single_file.clone());
        assert!(!app.sidebar, "opening a single file must keep the file tree hidden");
        assert_eq!(app.tabs[app.active].path.as_deref(), Some(single_file.as_path()));

        // Opening a directory enables the file tree sidebar automatically.
        app.open_path(root.clone());
        assert!(app.sidebar, "opening a folder should display the file tree");
        assert_eq!(app.project.root.as_deref(), Some(root.as_path()));

        // Expanding and collapsing directories works cleanly.
        let pkg = root.join("pkg_000");
        app.project.tree.as_mut().unwrap().toggle(&pkg);
        assert!(app.project.tree.as_ref().unwrap().is_expanded(&pkg));
        app.project.tree.as_mut().unwrap().toggle(&pkg);
        assert!(!app.project.tree.as_ref().unwrap().is_expanded(&pkg));

        // Command Palette (⌘⇧P) can open files directly from the open file tree context.
        let _ = ctx.run_ui(
            key_input_at(1.0, egui::Key::P, mac_mods(true, false, true), None),
            |ui| app.step(ui),
        );
        assert!(app.palette.open && app.palette.mode == PaletteMode::Commands);
        app.palette.query = "file_00025.rs".to_string();
        let _ = ctx.run_ui(raw_input_at(1.1, Vec::new()), |ui| app.step(ui));
        assert!(
            app.project.choices.iter().any(|(_, p)| p == &nested_file),
            "command palette should populate choices from the open file tree"
        );
        app.apply_palette(PaletteChoice::Open(nested_file.clone()), 1.2);
        assert_eq!(app.tabs[app.active].path.as_deref(), Some(nested_file.as_path()));
        // Revealing the newly opened nested file expands its ancestor folders automatically.
        assert!(
            app.project
                .tree
                .as_ref()
                .unwrap()
                .is_expanded(&root.join("pkg_000/mod_001"))
        );

        // ⌘B hides the file tree when the user wants the minimal view back.
        let _ = ctx.run_ui(
            key_input_at(1.5, egui::Key::B, mac_mods(true, false, false), None),
            |ui| app.step(ui),
        );
        assert!(!app.sidebar);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn new_tab_tab_switching_settings_and_hotkey_remapping_work_end_to_end() {
        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        let _ = ctx.run_ui(raw_input_at(0.0, Vec::new()), |ui| app.step(ui));
        assert_eq!(app.tabs.len(), 1); // Welcome tab

        // ⌘T opens a new blank tab with no assumed file extension (.txt, etc.).
        let _ = ctx.run_ui(
            key_input_at(1.0, egui::Key::T, mac_mods(true, false, false), None),
            |ui| app.step(ui),
        );
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, 1);
        assert_eq!(app.tabs[1].name(), "Untitled");
        assert!(app.tabs[1].path.is_none());
        assert_eq!(app.tabs[1].language_id, "plaintext");
        assert_eq!(app.tabs[1].doc.text(), "");
        assert!(!app.tabs[1].name().contains('.'));

        // Another ⌘T opens "Untitled 2".
        let _ = ctx.run_ui(
            key_input_at(1.2, egui::Key::T, mac_mods(true, false, false), None),
            |ui| app.step(ui),
        );
        assert_eq!(app.tabs.len(), 3);
        assert_eq!(app.active, 2);
        assert_eq!(app.tabs[2].name(), "Untitled 2");

        // ⌥A switches to the tab on the left and swallows macOS Option-key text ("å").
        let _ = ctx.run_ui(
            key_input_at(1.4, egui::Key::A, mac_mods(false, true, false), Some("å")),
            |ui| app.step(ui),
        );
        assert_eq!(app.active, 1);
        assert_eq!(app.tabs[1].doc.text(), "");
        assert_eq!(app.tabs[2].doc.text(), "");

        // ⌥D switches to the tab on the right and swallows macOS Option-key text ("∂").
        let _ = ctx.run_ui(
            key_input_at(1.6, egui::Key::D, mac_mods(false, true, false), Some("∂")),
            |ui| app.step(ui),
        );
        assert_eq!(app.active, 2);
        assert_eq!(app.tabs[2].doc.text(), "");

        // ⌥⌘→ wraps around to tab 0, and ⌥⌘← wraps back to tab 2.
        let _ = ctx.run_ui(
            key_input_at(1.8, egui::Key::ArrowRight, mac_mods(true, true, false), None),
            |ui| app.step(ui),
        );
        assert_eq!(app.active, 0);
        let _ = ctx.run_ui(
            key_input_at(2.0, egui::Key::ArrowLeft, mac_mods(true, true, false), None),
            |ui| app.step(ui),
        );
        assert_eq!(app.active, 2);

        // ⌘, opens the Settings panel.
        let _ = ctx.run_ui(
            key_input_at(2.2, egui::Key::Comma, mac_mods(true, false, false), None),
            |ui| app.step(ui),
        );
        assert!(app.settings_panel.open);
        assert_eq!(app.settings_panel.page, SettingsPage::General);

        // Switch to Keyboard Shortcuts submenu and record ⌥← for Previous Tab.
        app.apply(Some(Command::KeyboardShortcuts), 2.3);
        assert_eq!(app.settings_panel.page, SettingsPage::Shortcuts);
        app.settings_panel.recording = Some((Command::PrevTab, None));
        let _ = ctx.run_ui(
            key_input_at(2.4, egui::Key::ArrowLeft, mac_mods(false, true, false), None),
            |ui| app.step(ui),
        );
        assert!(app.settings_panel.recording.is_none());

        // Esc closes the Settings panel.
        let _ = ctx.run_ui(
            key_input_at(2.5, egui::Key::Escape, egui::Modifiers::NONE, None),
            |ui| app.step(ui),
        );
        assert!(!app.settings_panel.open);

        // Newly bound ⌥← now switches to the tab on the left!
        let _ = ctx.run_ui(
            key_input_at(2.6, egui::Key::ArrowLeft, mac_mods(false, true, false), None),
            |ui| app.step(ui),
        );
        assert_eq!(app.active, 1);
    }

    #[test]
    fn idle_ui_with_file_tree_and_settings_schedules_no_repaints_or_disk_reads() {
        let root = std::env::temp_dir().join(format!("quip-idle-tree-test-{}", std::process::id()));
        quip_project::make_fixture(&root, 200).expect("fixture");

        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        let source = generate_source("rust", 128_000);
        configure_tab(&mut app, "rust", &source);
        app.open_path(root.clone());
        app.project.tree.as_mut().unwrap().expand_all(50);

        let _ = ctx.run_ui(raw_input_at(0.0, Vec::new()), |ui| app.step(ui));
        let _ = ctx.run_ui(raw_input_at(10.0, Vec::new()), |ui| app.step(ui));
        let reads_before = app.project.tree.as_ref().unwrap().disk_reads();
        let out = ctx.run_ui(raw_input_at(10.5, Vec::new()), |ui| app.step(ui));
        let reads_after = app.project.tree.as_ref().unwrap().disk_reads();
        assert_eq!(reads_before, reads_after, "steady UI frame must not perform disk reads");

        let repaint_delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .unwrap_or(Duration::MAX);
        assert!(
            repaint_delay > Duration::from_secs(60),
            "Idle UI with open file tree scheduled a repaint after {:?}",
            repaint_delay
        );

        // Open Settings -> Keyboard Shortcuts, let Area + ScrollArea settle (2 frames), then assert zero idle repaints.
        app.settings_panel.show_page(SettingsPage::Shortcuts);
        let _ = ctx.run_ui(raw_input_at(20.0, Vec::new()), |ui| app.step(ui));
        let _ = ctx.run_ui(raw_input_at(20.3, Vec::new()), |ui| app.step(ui));
        let out_settings = ctx.run_ui(raw_input_at(20.6, Vec::new()), |ui| app.step(ui));
        let settings_delay = out_settings
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .unwrap_or(Duration::MAX);
        assert!(
            settings_delay > Duration::from_secs(60),
            "Idle UI with Settings panel open scheduled a repaint after {:?}",
            settings_delay
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn ui_sidebar_settings_and_tab_switching_stay_under_one_percent_cpu() {
        let root = std::env::temp_dir().join(format!("quip-perf-tree-test-{}", std::process::id()));
        quip_project::make_fixture(&root, 400).expect("fixture");

        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        let rust_src = generate_source("rust", 256_000);
        let py_src = generate_source("python", 256_000);
        configure_tab(&mut app, "rust", &rust_src);
        let mut second = Tab::blank(2, Document::from_text(&py_src), "second.py");
        second.language_id = "python".to_string();
        second.language_name = "Python".to_string();
        second.grammar_id = Some("python".to_string());
        second.feature_id = Some("python".to_string());
        app.tabs.push(second);

        app.open_path(root.clone());
        app.project.tree.as_mut().unwrap().expand_all(500);

        // Warm up fonts, tree cache, and highlights for both tabs.
        let _ = ctx.run_ui(raw_input_at(0.0, Vec::new()), |ui| app.step(ui));
        app.active = 1;
        let _ = ctx.run_ui(raw_input_at(0.5, Vec::new()), |ui| app.step(ui));
        app.active = 0;
        let _ = ctx.run_ui(raw_input_at(1.0, Vec::new()), |ui| app.step(ui));

        // 1. Typing in a 256 KB Rust buffer while a 2,000-file expanded tree sidebar is visible.
        let mut tree_typing = Vec::with_capacity(9);
        for i in 0..9 {
            let input = raw_input_at(10.0 + i as f64 * 0.125, vec![egui::Event::Text("x".to_string())]);
            let started = Instant::now();
            let _ = ctx.run_ui(input, |ui| app.step(ui));
            tree_typing.push(started.elapsed().as_micros());
        }
        let tree_us = median(&mut tree_typing);
        let tree_cpu = tree_us as f64 * 8.0 / 10_000.0;
        assert!(
            tree_cpu < MAX_UI_CPU_PCT,
            "UI sidebar+typing regression: {tree_us} us ({tree_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
        );

        // 2. Switching tabs via ⌥D across 256 KB buffers with sidebar open.
        let mut switch_frames = Vec::with_capacity(9);
        for i in 0..9 {
            let input = key_input_at(20.0 + i as f64 * 0.125, egui::Key::D, mac_mods(false, true, false), Some("∂"));
            let started = Instant::now();
            let _ = ctx.run_ui(input, |ui| app.step(ui));
            switch_frames.push(started.elapsed().as_micros());
        }
        let switch_us = median(&mut switch_frames);
        let switch_cpu = switch_us as f64 * 8.0 / 10_000.0;
        assert!(
            switch_cpu < MAX_UI_CPU_PCT,
            "UI tab switch regression: {switch_us} us ({switch_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
        );

        // 3. Command Palette (⌘⇧P) searching files from the open 2,000-file workspace context.
        app.palette.open = true;
        app.palette.mode = PaletteMode::Commands;
        app.palette.query = "file_0199".to_string();
        let _ = ctx.run_ui(raw_input_at(29.0, Vec::new()), |ui| app.step(ui));
        let mut cmd_file_frames = Vec::with_capacity(7);
        for i in 0..7 {
            let input = raw_input_at(30.0 + i as f64 * 0.1, Vec::new());
            let started = Instant::now();
            let _ = ctx.run_ui(input, |ui| app.step(ui));
            cmd_file_frames.push(started.elapsed().as_micros());
        }
        let cmd_file_us = median(&mut cmd_file_frames);
        let cmd_file_cpu = cmd_file_us as f64 * 8.0 / 10_000.0;
        assert!(
            cmd_file_cpu < MAX_UI_CPU_PCT,
            "UI command palette file-context regression: {cmd_file_us} us ({cmd_file_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
        );
        app.palette.open = false;

        // 4. Settings panel (⌘,) Keyboard Shortcuts submenu frame budget.
        app.settings_panel.show_page(SettingsPage::Shortcuts);
        let _ = ctx.run_ui(raw_input_at(39.0, Vec::new()), |ui| app.step(ui));
        let mut settings_frames = Vec::with_capacity(7);
        for i in 0..7 {
            let input = raw_input_at(40.0 + i as f64 * 0.1, Vec::new());
            let started = Instant::now();
            let _ = ctx.run_ui(input, |ui| app.step(ui));
            settings_frames.push(started.elapsed().as_micros());
        }
        let settings_us = median(&mut settings_frames);
        let settings_cpu = settings_us as f64 * 8.0 / 10_000.0;
        assert!(
            settings_cpu < MAX_UI_CPU_PCT,
            "UI settings shortcuts panel regression: {settings_us} us ({settings_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn command_palette_goto_line_jumps_to_end_of_target_line() {
        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        let source = (1..=500)
            .map(|n| format!("let item_{n} = {n};"))
            .collect::<Vec<_>>()
            .join("\n");
        configure_tab(&mut app, "rust", &source);
        let _ = ctx.run_ui(raw_input_at(0.0, Vec::new()), |ui| app.step(ui));
        assert_eq!(app.tabs[0].doc.caret_line_col(), (0, 0));

        // Open Command Palette (⌘⇧P), type "goto 354", and press Enter.
        let _ = ctx.run_ui(
            key_input_at(1.0, egui::Key::P, mac_mods(true, false, true), None),
            |ui| app.step(ui),
        );
        assert!(app.palette.open && app.palette.mode == PaletteMode::Commands);
        let _ = ctx.run_ui(
            raw_input_at(1.1, vec![egui::Event::Text("goto 354".to_string())]),
            |ui| app.step(ui),
        );
        assert_eq!(app.palette.query, "goto 354");
        let _ = ctx.run_ui(
            key_input_at(1.2, egui::Key::Enter, egui::Modifiers::NONE, None),
            |ui| app.step(ui),
        );

        assert!(!app.palette.open, "palette should close after jumping to line");
        let expected_line_text = "let item_354 = 354;";
        assert_eq!(
            app.tabs[0].doc.caret_line_col(),
            (353, expected_line_text.len()),
            "caret must land at the end of 1-based line 354"
        );

        // Let editor scroll settle and verify immediate typing appends at the end of line 354.
        let _ = ctx.run_ui(
            raw_input_at(1.3, vec![egui::Event::Text(" // here".to_string())]),
            |ui| app.step(ui),
        );
        assert_eq!(app.tabs[0].doc.line(353), "let item_354 = 354; // here");
    }

    #[test]
    fn word_wrap_notebook_separators_and_color_profiles_work_end_to_end() {
        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        let long_line = "word ".repeat(60); // ~300 cols -> wraps across multiple rows in a 1080px window
        let source = format!("{long_line}\nshort second line\nthird line");
        configure_tab(&mut app, "rust", &source);
        let _ = ctx.run_ui(raw_input_at(0.0, Vec::new()), |ui| app.step(ui));
        assert!(!app.settings.word_wrap);
        assert!(!app.settings.line_separators);

        // Toggle Word Wrap via ⌥Z (ensuring macOS Option-Z text "Ω" is swallowed).
        let _ = ctx.run_ui(
            key_input_at(1.0, egui::Key::Z, mac_mods(false, true, false), Some("Ω")),
            |ui| app.step(ui),
        );
        assert!(app.settings.word_wrap);
        assert!(!app.tabs[0].doc.text().contains('Ω'));

        // Enable Notebook Dashed Line Separators via Command Palette command and customize subtle color.
        app.apply(Some(Command::ToggleLineSeparators), 1.2);
        assert!(app.settings.line_separators);
        let custom_sep = egui::Color32::from_rgb(0xE2, 0xE6, 0xEE);
        app.settings.line_separator_color = Some(custom_sep);
        let _ = ctx.run_ui(raw_input_at(1.3, Vec::new()), |ui| app.step(ui));

        // Verify line 0 wrapped across multiple visual rows, and visible_spans has 1 span per logical line.
        let spans = &app.tabs[0].view.visible_spans;
        assert_eq!(spans.len(), 3);
        let line0_h = spans[0].2 - spans[0].1;
        let line1_h = spans[1].2 - spans[1].1;
        assert!(
            line0_h > line1_h * 1.9,
            "wrapped first line ({line0_h}) must span multiple visual rows compared to short line ({line1_h})"
        );
        assert_eq!(app.settings.effective_separator_color(&app.colors), custom_sep);

        // Select preset Day & Night color profiles via Command Palette choice & Day/Night toggle.
        app.apply_palette(PaletteChoice::ColorProfile("paper".to_string()), 1.5);
        let _ = ctx.run_ui(raw_input_at(1.6, Vec::new()), |ui| app.step(ui));
        assert_eq!(app.colors.editor_bg, EditorColors::paper_warm().editor_bg);
        assert!(!app.colors.dark);

        app.apply(Some(Command::ToggleDayNight), 1.7);
        let _ = ctx.run_ui(raw_input_at(1.8, Vec::new()), |ui| app.step(ui));
        assert!(app.colors.dark);

        // Save and activate a custom profile and verify Select Color Profile palette lists it.
        let saved = theme::SavedColorProfile::from_colors("Soft Notebook", &EditorColors::solarized_day());
        app.settings.custom_profiles.push(saved);
        app.apply_palette(PaletteChoice::ColorProfile("Soft Notebook".to_string()), 1.9);
        let _ = ctx.run_ui(raw_input_at(2.0, Vec::new()), |ui| app.step(ui));
        assert_eq!(app.colors.editor_bg, EditorColors::solarized_day().editor_bg);
        assert!(
            app.color_profile_rows()
                .iter()
                .any(|row| row.label.starts_with("Soft Notebook")),
            "saved profile must appear in Select Color Profile palette"
        );
    }

    #[test]
    fn ui_word_wrap_separators_and_appearance_stay_under_one_percent_cpu() {
        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        // Build a ~256 KB buffer containing wrapped lines (~160 columns per line) with both
        // Word Wrap and Notebook Dashed Line Separators enabled!
        let mut source = String::with_capacity(260_000);
        let mut idx = 0usize;
        while source.len() < 256_000 {
            source.push_str(&format!(
                "fn wrapped_fn_{idx}() {{\n    let description = \"a long wrapped line {idx} with multiple words so word wrap breaks across rows cleanly in the viewport\";\n    println!(\"{{}}\", description);\n}}\n"
            ));
            idx += 1;
        }
        configure_tab(&mut app, "rust", &source);
        app.tabs[0].doc.place(45, false);
        app.settings.word_wrap = true;
        app.settings.line_separators = true;
        app.settings.select_profile("paper", egui::Theme::Light);

        // Warm up initial syntax highlight & wrap prefix.
        let _ = ctx.run_ui(raw_input_at(0.0, Vec::new()), |ui| app.step(ui));
        let _ = ctx.run_ui(raw_input_at(10.0, Vec::new()), |ui| app.step(ui));

        // 1. Verify zero idle repaints with Word Wrap + Notebook Dashed Separators active.
        let idle_out = ctx.run_ui(raw_input_at(10.5, Vec::new()), |ui| app.step(ui));
        let delay = idle_out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .unwrap_or(Duration::MAX);
        assert!(
            delay > Duration::from_secs(60),
            "Idle UI with word wrap + notebook separators scheduled repaint after {:?}",
            delay
        );

        // 2. Measure live typing frame time with Word Wrap + Notebook Dashed Separators active.
        let mut wrap_key_frames = Vec::with_capacity(9);
        for i in 0..9 {
            let input = raw_input_at(20.0 + i as f64 * 0.125, vec![egui::Event::Text("x".to_string())]);
            let started = Instant::now();
            let _ = ctx.run_ui(input, |ui| app.step(ui));
            wrap_key_frames.push(started.elapsed().as_micros());
        }
        let wrap_us = median(&mut wrap_key_frames);
        let wrap_cpu = wrap_us as f64 * 8.0 / 10_000.0;
        assert!(
            wrap_cpu < MAX_UI_CPU_PCT,
            "UI word-wrap + notebook-separators typing regression: {wrap_us} us ({wrap_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
        );

        // 3. Measure Settings -> Appearance & Color Profiles page frame time.
        app.settings_panel.show_page(SettingsPage::Appearance);
        let _ = ctx.run_ui(raw_input_at(30.0, Vec::new()), |ui| app.step(ui));
        let mut app_frames = Vec::with_capacity(7);
        for i in 0..7 {
            let input = raw_input_at(31.0 + i as f64 * 0.1, Vec::new());
            let started = Instant::now();
            let _ = ctx.run_ui(input, |ui| app.step(ui));
            app_frames.push(started.elapsed().as_micros());
        }
        let app_us = median(&mut app_frames);
        let app_cpu = app_us as f64 * 8.0 / 10_000.0;
        assert!(
            app_cpu < MAX_UI_CPU_PCT,
            "UI appearance settings panel regression: {app_us} us ({app_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
        );
    }

    #[test]
    fn typing_enter_and_space_with_pointer_over_editor_moves_caret_and_sets_text_cursor() {
        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        configure_tab(&mut app, "plain", "");

        let run = |ctx: &egui::Context, input: egui::RawInput, app: &mut QuipApp| {
            let mut out = ctx.run_ui(input, |ui| app.step(ui));
            out.textures_delta.clear();
            out
        };

        // Initial pass lays out the window so hit-testing rects are populated.
        let _ = run(&ctx, raw_input_at(0.0, Vec::new()), &mut app);

        // 1. Hover over the editable text area (x = 180, y = 45, on line 1) and verify OS text I-beam cursor.
        let line1_pos = egui::pos2(180.0, 45.0);
        let out_hover = run(
            &ctx,
            raw_input_at(0.1, vec![egui::Event::PointerMoved(line1_pos)]),
            &mut app,
        );
        assert_eq!(
            out_hover.platform_output.cursor_icon,
            egui::CursorIcon::Text,
            "hovering over the editable line area must set the OS I-beam text cursor"
        );

        // Hovering well below the first line in empty editor canvas space must also show the OS text cursor.
        let empty_canvas_pos = egui::pos2(240.0, 420.0);
        let out_below = run(
            &ctx,
            raw_input_at(0.2, vec![egui::Event::PointerMoved(empty_canvas_pos)]),
            &mut app,
        );
        assert_eq!(
            out_below.platform_output.cursor_icon,
            egui::CursorIcon::Text,
            "hovering over empty space below existing lines must still set the OS I-beam text cursor"
        );

        // Hovering over the line-number gutter (x = 12) keeps the standard pointer cursor.
        let out_gutter = run(
            &ctx,
            raw_input_at(0.3, vec![egui::Event::PointerMoved(egui::pos2(12.0, 45.0))]),
            &mut app,
        );
        assert_eq!(
            out_gutter.platform_output.cursor_icon,
            egui::CursorIcon::Default,
            "hovering over the line-number gutter should keep the standard pointer"
        );

        // 2. Click onto line 1 with the mouse pointer and leave the mouse pointer resting on line 1!
        let _ = run(
            &ctx,
            raw_input_at(
                0.4,
                vec![
                    egui::Event::PointerMoved(line1_pos),
                    egui::Event::PointerButton {
                        pos: line1_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos: line1_pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            ),
            &mut app,
        );

        // 3. Type "hello world" (including Space, which previously triggered egui FAKE_PRIMARY_CLICKED!).
        let _ = run(
            &ctx,
            raw_input_at(
                0.5,
                vec![
                    egui::Event::Text("hello".to_string()),
                    egui::Event::Key {
                        key: egui::Key::Space,
                        physical_key: Some(egui::Key::Space),
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::Text(" ".to_string()),
                    egui::Event::Text("world".to_string()),
                ],
            ),
            &mut app,
        );
        assert_eq!(app.tabs[0].doc.text(), "hello world");
        assert_eq!(app.tabs[0].doc.caret_line_col(), (0, 11));
        let caret_line1 = app.tabs[0]
            .view
            .last_caret_pos
            .expect("active blinking caret must be rendered on line 1");

        // 4. Press Enter while the mouse pointer is STILL resting on line 1!
        let _ = run(
            &ctx,
            key_input_at(0.6, egui::Key::Enter, egui::Modifiers::NONE, None),
            &mut app,
        );
        assert_eq!(app.tabs[0].doc.text(), "hello world\n");
        assert_eq!(app.tabs[0].doc.line_count(), 2);
        assert_eq!(
            app.tabs[0].doc.caret_line_col(),
            (1, 0),
            "pressing Enter must move the active caret onto the newly created line"
        );
        let caret_line2 = app.tabs[0]
            .view
            .last_caret_pos
            .expect("active blinking caret must be rendered on line 2");
        assert!(
            caret_line2.y > caret_line1.y + 15.0,
            "rendered blinking caret Y ({}) must advance to the new line below line 1 ({})",
            caret_line2.y,
            caret_line1.y
        );
        assert!(
            caret_line2.x < caret_line1.x,
            "rendered blinking caret X ({}) must return to column 0 (< {})",
            caret_line2.x,
            caret_line1.x
        );

        // 5. Continue typing on the new line (plus Tab + ArrowUp + ArrowDown) and verify focus never leaves the editor.
        let _ = run(
            &ctx,
            raw_input_at(
                0.7,
                vec![
                    egui::Event::Key {
                        key: egui::Key::Tab,
                        physical_key: Some(egui::Key::Tab),
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::Text("second line".to_string()),
                ],
            ),
            &mut app,
        );
        assert_eq!(app.tabs[0].doc.text(), "hello world\n    second line");
        assert_eq!(app.tabs[0].doc.caret_line_col(), (1, 15));
        assert!(
            ctx.memory(|m| m.has_focus(Id::unique(EDITOR_ID))),
            "Tab must indent without moving focus away from the editor"
        );

        // ArrowUp / ArrowDown must move caret vertically without losing focus to tab/status bars.
        let _ = run(
            &ctx,
            key_input_at(0.8, egui::Key::ArrowUp, egui::Modifiers::NONE, None),
            &mut app,
        );
        assert_eq!(app.tabs[0].doc.caret_line_col().0, 0);
        assert!(
            ctx.memory(|m| m.has_focus(Id::unique(EDITOR_ID))),
            "ArrowUp must keep keyboard focus locked on the editor"
        );
        let _ = run(
            &ctx,
            key_input_at(0.9, egui::Key::ArrowDown, egui::Modifiers::NONE, None),
            &mut app,
        );
        assert_eq!(app.tabs[0].doc.caret_line_col().0, 1);
        assert!(
            ctx.memory(|m| m.has_focus(Id::unique(EDITOR_ID))),
            "ArrowDown must keep keyboard focus locked on the editor"
        );
    }

    #[test]
    fn auto_close_braces_works_end_to_end_and_toggles_in_settings() {
        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        configure_tab(&mut app, "rust", "");
        assert!(
            app.settings.auto_close_braces,
            "auto-closing braces must be enabled by default"
        );

        let _ = ctx.run_ui(raw_input_at(0.0, Vec::new()), |ui| app.step(ui));

        // Typing `fn main(` auto-closes `()`, overtyping `)` steps past it, and `{` + Enter expands block.
        let _ = ctx.run_ui(
            raw_input_at(
                0.1,
                vec![
                    egui::Event::Text("fn main".to_string()),
                    egui::Event::Text("(".to_string()),
                ],
            ),
            |ui| app.step(ui),
        );
        assert_eq!(app.tabs[0].doc.text(), "fn main()");
        assert_eq!(app.tabs[0].doc.caret(), 8);

        let _ = ctx.run_ui(
            raw_input_at(
                0.2,
                vec![
                    egui::Event::Text(")".to_string()),
                    egui::Event::Text(" ".to_string()),
                    egui::Event::Text("{".to_string()),
                ],
            ),
            |ui| app.step(ui),
        );
        assert_eq!(app.tabs[0].doc.text(), "fn main() {}");
        assert_eq!(app.tabs[0].doc.caret(), 11);

        let _ = ctx.run_ui(
            key_input_at(0.3, egui::Key::Enter, egui::Modifiers::NONE, None),
            |ui| app.step(ui),
        );
        assert_eq!(app.tabs[0].doc.text(), "fn main() {\n    \n}");
        assert_eq!(app.tabs[0].doc.caret_line_col(), (1, 4));

        // Quotes and brackets inside the block auto-close and backspace empty pairs cleanly.
        let _ = ctx.run_ui(
            raw_input_at(0.4, vec![egui::Event::Text("[".to_string())]),
            |ui| app.step(ui),
        );
        assert_eq!(app.tabs[0].doc.text(), "fn main() {\n    []\n}");
        let _ = ctx.run_ui(
            key_input_at(0.5, egui::Key::Backspace, egui::Modifiers::NONE, None),
            |ui| app.step(ui),
        );
        assert_eq!(app.tabs[0].doc.text(), "fn main() {\n    \n}");

        // Toggle auto-closing braces off via Command and verify `{` inserts only `{`.
        app.apply(Some(Command::ToggleAutoCloseBraces), 0.6);
        assert!(!app.settings.auto_close_braces);
        let _ = ctx.run_ui(
            raw_input_at(0.7, vec![egui::Event::Text("{".to_string())]),
            |ui| app.step(ui),
        );
        assert_eq!(app.tabs[0].doc.text(), "fn main() {\n    {\n}");
    }

    #[cfg(unix)]
    #[test]
    fn local_lsp_folder_and_global_lsp_settings_work_end_to_end() {
        use std::os::unix::fs::PermissionsExt;

        fn write_mock_lsp(path: &Path) {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            let script = "#!/bin/sh\nbody='{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"capabilities\":{}}}'\nprintf \"Content-Length: %d\\r\\n\\r\\n%s\" \"${#body}\" \"$body\"\nwhile IFS= read -r _; do :; done\n";
            fs::write(path, script).unwrap();
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }

        let sandbox = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../target/quip-lsp-e2e-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&sandbox);
        let project = sandbox.join("workspace");
        let global_dir = sandbox.join("global-lsp");
        let override_bin = sandbox.join("override/quip-mock-pylsp");
        fs::create_dir_all(&project).unwrap();
        let py_file = project.join("main.py");
        fs::write(&py_file, "x = 1\n").unwrap();

        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        // Overlay Python feature with a dedicated mock server name so host PATH cannot interfere.
        app.host
            .load_str(
                r#"
id = "python"
name = "Python"
[language]
id = "python"
extensions = ["py"]
[lsp]
command = "quip-mock-pylsp"
"#,
                quip_extensions::FeatureOrigin::Builtin,
            )
            .unwrap();
        app.settings.global_lsp_dir = global_dir.display().to_string();

        // 1. General text editor mode (no folder open) and no global/PATH binary -> reports not found.
        app.open_path(py_file.clone());
        assert!(app.project.root.is_none());
        let _ = ctx.run_ui(raw_input_at(0.0, Vec::new()), |ui| app.step(ui));
        assert_eq!(
            app.server_label(app.active),
            "quip-mock-pylsp not found (checked global LSP, PATH)"
        );

        // 2. Even if `.lsp` exists inside `project`, when NO folder is opened in Quip it stays in
        //    general editor mode and checks Global LSP settings rather than `.lsp`.
        let local_bin = project.join(".lsp/bin/quip-mock-pylsp");
        write_mock_lsp(&local_bin);
        app.invalidate_lsp_resolution();
        let _ = ctx.run_ui(raw_input_at(0.2, Vec::new()), |ui| app.step(ui));
        assert_eq!(
            app.server_label(app.active),
            "quip-mock-pylsp not found (checked global LSP, PATH)"
        );

        // 3. Install binary into Global LSP folder -> general text editor mode finds & starts it!
        let global_bin = global_dir.join("python/bin/quip-mock-pylsp");
        write_mock_lsp(&global_bin);
        app.invalidate_lsp_resolution();
        let _ = ctx.run_ui(raw_input_at(0.4, Vec::new()), |ui| app.step(ui));
        assert!(
            app.tabs[app.active]
                .lsp_tool
                .starts_with(global_bin.to_str().unwrap()),
            "expected global LSP binary when no folder is open, got {}",
            app.tabs[app.active].lsp_tool
        );

        // 4. Per-language override in Settings takes precedence over Global LSP folder when no folder is open.
        write_mock_lsp(&override_bin);
        app.settings
            .lsp_servers
            .insert("python".to_string(), override_bin.display().to_string());
        app.invalidate_lsp_resolution();
        let _ = ctx.run_ui(raw_input_at(0.6, Vec::new()), |ui| app.step(ui));
        assert!(
            app.tabs[app.active]
                .lsp_tool
                .starts_with(override_bin.to_str().unwrap()),
            "expected per-language override when no folder is open, got {}",
            app.tabs[app.active].lsp_tool
        );

        // 5. Open the project folder -> `.lsp` in the opened project folder takes top priority!
        app.open_path(project.clone());
        assert_eq!(app.project.root.as_deref(), Some(project.as_path()));
        let _ = ctx.run_ui(raw_input_at(0.8, Vec::new()), |ui| app.step(ui));
        assert!(
            app.tabs[app.active]
                .lsp_tool
                .starts_with(local_bin.to_str().unwrap()),
            "expected project `.lsp` binary when folder is open, got {}",
            app.tabs[app.active].lsp_tool
        );

        // Wait briefly for mock LSP initialize response to settle to Ready.
        for step in 0..200 {
            let _ = ctx.run_ui(raw_input_at(1.0 + step as f64 * 0.01, Vec::new()), |ui| {
                app.step(ui)
            });
            if app.server_label(app.active) == "quip-mock-pylsp" {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.server_label(app.active), "quip-mock-pylsp");

        // 6. Open Settings -> Language Servers page and verify zero idle repaints & < 1% CPU budget.
        app.apply(Some(Command::OpenLanguageServers), 10.0);
        assert!(app.settings_panel.open);
        assert_eq!(app.settings_panel.page, SettingsPage::LanguageServers);
        let _ = ctx.run_ui(raw_input_at(10.2, Vec::new()), |ui| app.step(ui));
        let _ = ctx.run_ui(raw_input_at(10.5, Vec::new()), |ui| app.step(ui));
        let idle_out = ctx.run_ui(raw_input_at(11.0, Vec::new()), |ui| app.step(ui));
        let delay = idle_out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .unwrap_or(Duration::MAX);
        assert!(
            delay > Duration::from_secs(60),
            "Language Servers settings page scheduled an idle repaint after {:?}",
            delay
        );

        let mut lsp_page_frames = Vec::with_capacity(7);
        for i in 0..7 {
            let input = raw_input_at(12.0 + i as f64 * 0.1, Vec::new());
            let started = Instant::now();
            let _ = ctx.run_ui(input, |ui| app.step(ui));
            lsp_page_frames.push(started.elapsed().as_micros());
        }
        let page_us = median(&mut lsp_page_frames);
        let page_cpu = page_us as f64 * 8.0 / 10_000.0;
        assert!(
            page_cpu < MAX_UI_CPU_PCT,
            "UI Language Servers settings page regression: {page_us} us ({page_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
        );

        // 7. Close the project folder -> switches back from `.lsp` to the global setting.
        app.settings_panel.close();
        app.apply(Some(Command::CloseFolder), 15.0);
        let _ = ctx.run_ui(raw_input_at(15.2, Vec::new()), |ui| app.step(ui));
        assert!(
            app.tabs[app.active]
                .lsp_tool
                .starts_with(override_bin.to_str().unwrap())
        );

        app.services.clients.clear();
        let _ = fs::remove_dir_all(&sandbox);
    }

    #[cfg(unix)]
    #[test]
    fn lsp_tab_autocomplete_docs_hover_cmd_click_and_ui_perf_work_end_to_end() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../target/quip-lsp-features-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&sandbox);
        let project = sandbox.join("workspace");
        fs::create_dir_all(&project).unwrap();

        let helpers_py = project.join("helpers.py");
        fs::write(
            &helpers_py,
            "# module header\n\ndef compute_delta(days: int = 1):\n    \"\"\"Compute delta.\"\"\"\n    return days\n",
        )
        .unwrap();
        let main_py = project.join("main.py");
        fs::write(&main_py, "compute_delta\n").unwrap();

        let helpers_uri = quip_lsp::file_uri(&helpers_py.canonicalize().unwrap_or_else(|_| helpers_py.clone()));
        let mock_server = project.join(".lsp/bin/quip-smart-lsp");
        fs::create_dir_all(mock_server.parent().unwrap()).unwrap();
        let server_py = format!(
            r#"#!/usr/bin/env python3
import json, sys

DEF_URI = {helpers_uri:?}

def read_msg():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode('utf-8', 'replace').strip()
        if not s:
            break
        if s.lower().startswith('content-length:'):
            length = int(s.split(':', 1)[1].strip())
    if length is None:
        return None
    body = sys.stdin.buffer.read(length)
    return json.loads(body.decode('utf-8'))

def send(obj):
    raw = json.dumps(obj).encode('utf-8')
    hdr = f"Content-Length: {{len(raw)}}\r\n\r\n".encode('ascii')
    sys.stdout.buffer.write(hdr + raw)
    sys.stdout.buffer.flush()

ITEMS = [
    {{"label": f"sym_{{i}}(x)", "insertText": f"sym_{{i}}", "filterText": f"sym_{{i}}", "kind": 3, "detail": "helper"}}
    for i in range(498)
] + [
    {{
        "label": "print(*values, sep=' ', end='\\n')",
        "insertText": "print",
        "filterText": "print",
        "kind": 3,
        "detail": "builtin function"
    }},
    {{
        "label": "now(tz=None)",
        "insertText": "now",
        "filterText": "now",
        "kind": 2,
        "detail": "datetime method",
        "documentation": {{"kind": "markdown", "value": "Return new datetime representing current time."}}
    }}
]

while True:
    msg = read_msg()
    if msg is None:
        break
    mid = msg.get("id")
    method = msg.get("method")
    if mid is None:
        continue
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"capabilities": {{}}}}}})
    elif method == "textDocument/completion":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"isIncomplete": False, "items": ITEMS}}}})
    elif method == "completionItem/resolve":
        params = msg.get("params", {{}})
        params["documentation"] = {{"kind": "markdown", "value": "Prints the values to a stream, or to sys.stdout by default."}}
        send({{"jsonrpc": "2.0", "id": mid, "result": params}})
    elif method == "textDocument/signatureHelp":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{
            "signatures": [{{
                "label": "print(*values: object, sep: str = ' ', end: str = '\\n')",
                "documentation": "Prints the values to a stream.",
                "parameters": [{{"label": "*values: object"}}, {{"label": "sep: str = ' '"}}]
            }}],
            "activeSignature": 0,
            "activeParameter": 0
        }}}})
    elif method == "textDocument/hover":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{
            "contents": {{"kind": "markdown", "value": "```python\ndef compute_delta(days: int = 1) -> int\n```\nCompute delta."}}
        }}}})
    elif method == "textDocument/definition":
        send({{"jsonrpc": "2.0", "id": mid, "result": [{{
            "targetUri": DEF_URI,
            "targetRange": {{"start": {{"line": 2, "character": 0}}, "end": {{"line": 4, "character": 0}}}},
            "targetSelectionRange": {{"start": {{"line": 2, "character": 4}}, "end": {{"line": 2, "character": 17}}}}
        }}]}})
    else:
        send({{"jsonrpc": "2.0", "id": mid, "result": None}})
"#
        );
        fs::write(&mock_server, server_py).unwrap();
        let mut perms = fs::metadata(&mock_server).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_server, perms).unwrap();

        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();
        app.host
            .load_str(
                r#"
id = "python"
name = "Python"
[language]
id = "python"
extensions = ["py"]
[lsp]
command = "quip-smart-lsp"
"#,
                quip_extensions::FeatureOrigin::Builtin,
            )
            .unwrap();

        app.open_path(project.clone());
        app.open_path(main_py.clone());

        // Wait for mock LSP server to reach Ready.
        for step in 0..200 {
            let _ = ctx.run_ui(raw_input_at(0.1 + step as f64 * 0.01, Vec::new()), |ui| {
                app.step(ui)
            });
            if app.server_label(app.active) == "quip-smart-lsp" {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.server_label(app.active), "quip-smart-lsp");

        // 1. Move to line 2 (`compute_delta\n` -> press End + Enter) and type `p`, wait for initial
        //    500-item completion response, then type `rin` and verify instant client-side filter + docs resolve!
        app.tabs[app.active].doc.move_doc_end(false);
        let _ = ctx.run_ui(raw_input_at(3.0, vec![egui::Event::Text("p".to_string())]), |ui| {
            app.step(ui)
        });
        for step in 0..100 {
            let _ = ctx.run_ui(raw_input_at(3.1 + step as f64 * 0.01, Vec::new()), |ui| {
                app.step(ui)
            });
            if app.tabs[app.active].view.completion_open {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.tabs[app.active].view.completion_open);
        assert_eq!(app.tabs[app.active].view.entries.len(), 500);

        // Typing `rin` filters `"prin"` -> `"print"` at index 0 immediately on the same frame!
        let _ = ctx.run_ui(
            raw_input_at(4.0, vec![egui::Event::Text("rin".to_string())]),
            |ui| app.step(ui),
        );
        let sel_raw = app.tabs[app.active].view.filtered_indices[0];
        assert_eq!(app.tabs[app.active].view.entries[sel_raw].insert_text, "print");

        // Wait briefly for `completionItem/resolve` to populate documentation on `print`.
        for step in 0..100 {
            let _ = ctx.run_ui(raw_input_at(4.1 + step as f64 * 0.01, Vec::new()), |ui| {
                app.step(ui)
            });
            if app.tabs[app.active].view.entries[sel_raw]
                .documentation
                .is_some()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            app.tabs[app.active].view.entries[sel_raw]
                .documentation
                .as_deref()
                .unwrap()
                .contains("Prints the values to a stream")
        );

        // Benchmark UI frame rendering while 500-item completion popup + companion docs card are open!
        let mut comp_frames = Vec::with_capacity(7);
        for i in 0..7 {
            let input = raw_input_at(5.0 + i as f64 * 0.05, Vec::new());
            let started = Instant::now();
            let _ = ctx.run_ui(input, |ui| app.step(ui));
            comp_frames.push(started.elapsed().as_micros());
        }
        let comp_us = median(&mut comp_frames);
        let comp_cpu = comp_us as f64 * 8.0 / 10_000.0;
        assert!(
            comp_cpu < MAX_UI_CPU_PCT,
            "UI 500-item completion + docs popup regression: {comp_us} us ({comp_cpu:.2}% CPU >= {MAX_UI_CPU_PCT:.2}%)"
        );

        // 2. Press Tab -> autocompletes `prin` to `print()` with caret inside `print(|)` and opens signatureHelp!
        let _ = ctx.run_ui(
            key_input_at(6.0, egui::Key::Tab, egui::Modifiers::NONE, None),
            |ui| app.step(ui),
        );
        assert_eq!(app.tabs[app.active].doc.text(), "compute_delta\nprint()");
        assert_eq!(app.tabs[app.active].doc.caret_line_col(), (1, 6));

        for step in 0..100 {
            let _ = ctx.run_ui(raw_input_at(6.1 + step as f64 * 0.01, Vec::new()), |ui| {
                app.step(ui)
            });
            if app.tabs[app.active].view.signature_help.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            app.tabs[app.active]
                .view
                .signature_help
                .as_ref()
                .unwrap()
                .label
                .starts_with("print(*values")
        );

        // 3. Request Hover documentation on line 0 (`compute_delta`).
        app.tabs[app.active].doc.place(2, false);
        app.apply(Some(Command::ShowHover), 7.0);
        let _ = ctx.run_ui(raw_input_at(7.05, Vec::new()), |ui| app.step(ui));
        for step in 0..100 {
            let _ = ctx.run_ui(raw_input_at(7.1 + step as f64 * 0.01, Vec::new()), |ui| {
                app.step(ui)
            });
            if app.tabs[app.active].view.hover_info.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            app.tabs[app.active]
                .view
                .hover_info
                .as_ref()
                .unwrap()
                .0
                .contents
                .contains("def compute_delta")
        );

        // 4. `⌘+Click` on `compute_delta` on line 0 (x = 290, y = 45, with left sidebar open at 220px)
        //    -> sends `textDocument/definition`, opens `helpers.py`, and jumps caret to `def compute_delta` (line 2, col 4)!
        let click_pos = egui::pos2(290.0, 45.0);
        let cmd_mods = mac_mods(true, false, false);
        let out_cmd_hover = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1080.0, 720.0),
                )),
                time: Some(8.0),
                events: vec![
                    egui::Event::Key {
                        key: egui::Key::SuperLeft,
                        physical_key: Some(egui::Key::SuperLeft),
                        pressed: true,
                        repeat: false,
                        modifiers: cmd_mods,
                    },
                    egui::Event::PointerMoved(click_pos),
                ],
                focused: true,
                ..Default::default()
            },
            |ui| app.step(ui),
        );
        assert_eq!(
            out_cmd_hover.platform_output.cursor_icon,
            egui::CursorIcon::PointingHand,
            "holding ⌘ over an identifier must show PointingHand cursor"
        );

        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1080.0, 720.0),
                )),
                time: Some(8.1),
                events: vec![
                    egui::Event::PointerButton {
                        pos: click_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: cmd_mods,
                    },
                    egui::Event::PointerButton {
                        pos: click_pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: cmd_mods,
                    },
                ],
                focused: true,
                ..Default::default()
            },
            |ui| app.step(ui),
        );

        for step in 0..100 {
            let _ = ctx.run_ui(raw_input_at(8.2 + step as f64 * 0.01, Vec::new()), |ui| {
                app.step(ui)
            });
            if app.tabs[app.active].name() == "helpers.py" {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.tabs[app.active].name(), "helpers.py");
        assert_eq!(app.tabs[app.active].doc.caret_line_col(), (2, 4));

        app.services.clients.clear();
        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn tab_hover_popup_shows_selectable_full_file_path_and_copies_cleanly() {
        let dir = std::env::temp_dir().join(format!("quip-tab-hover-test-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let file_a = dir.join("alpha.rs");
        let file_b = dir.join("beta.rs");
        fs::write(&file_a, "fn alpha() {}\n").expect("write alpha");
        fs::write(&file_b, "fn beta() {}\n").expect("write beta");
        let expected_a = normalize_path(file_a.clone()).display().to_string();
        let expected_b = normalize_path(file_b.clone()).display().to_string();

        let ctx = egui::Context::default();
        let mut app = QuipApp::blank();

        let run = |ctx: &egui::Context, input: egui::RawInput, app: &mut QuipApp| {
            let mut out = ctx.run_ui(input, |ui| app.step(ui));
            out.textures_delta.clear();
            out
        };

        // 1. Welcome tab (no file path) must NOT open a popup when hovered.
        let _ = run(&ctx, raw_input_at(0.0, Vec::new()), &mut app);
        let tab0_pos = egui::pos2(36.0, 16.0);
        let _ = run(
            &ctx,
            raw_input_at(0.1, vec![egui::Event::PointerMoved(tab0_pos)]),
            &mut app,
        );
        let _ = run(&ctx, raw_input_at(0.5, Vec::new()), &mut app);
        assert_eq!(
            chrome::active_tab_popup_path(&ctx),
            None,
            "hovering a non-file tab must not show a file path popup"
        );

        // 2. Open two files + one Untitled tab.
        app.open_path(file_a.clone());
        app.open_path(file_b.clone());
        app.new_tab();
        assert_eq!(app.tabs.len(), 3);
        app.select_tab(0);
        // Select text in the editor buffer to ensure copying from the popup does not copy editor text.
        app.tabs[0].doc.select_all();

        let _ = run(
            &ctx,
            raw_input_at(1.0, vec![egui::Event::PointerMoved(egui::pos2(300.0, 300.0))]),
            &mut app,
        );

        // 3. Hover over Tab 0 (`alpha.rs`): after the hover delay, popup displays full path to `alpha.rs`.
        let _ = run(
            &ctx,
            raw_input_at(1.1, vec![egui::Event::PointerMoved(tab0_pos)]),
            &mut app,
        );
        assert_eq!(chrome::active_tab_popup_path(&ctx), None);
        let _ = run(&ctx, raw_input_at(1.4, Vec::new()), &mut app);
        assert_eq!(
            chrome::active_tab_popup_path(&ctx).as_deref(),
            Some(expected_a.as_str()),
            "hovering file tab must open popup with the file's full path"
        );

        // 4. Move pointer across the gap down into the popup (around y = 46):
        //    popup stays open and sets the text selection I-beam cursor.
        let gap_pos = egui::pos2(36.0, 34.0);
        let _ = run(
            &ctx,
            raw_input_at(1.45, vec![egui::Event::PointerMoved(gap_pos)]),
            &mut app,
        );
        assert_eq!(
            chrome::active_tab_popup_path(&ctx).as_deref(),
            Some(expected_a.as_str()),
            "moving across the gap between tab and popup must keep popup open"
        );

        let popup_pos = egui::pos2(40.0, 46.0);
        let out_popup_hover = run(
            &ctx,
            raw_input_at(1.5, vec![egui::Event::PointerMoved(popup_pos)]),
            &mut app,
        );
        assert_eq!(
            chrome::active_tab_popup_path(&ctx).as_deref(),
            Some(expected_a.as_str())
        );
        assert_eq!(
            out_popup_hover.platform_output.cursor_icon,
            egui::CursorIcon::Text,
            "hovering the path popup must show the selectable text cursor"
        );

        // 5. Drag-select across the full popup (even dragging past the right edge of the popup),
        //    release outside the popup, and press Copy (`⌘C`): must copy the full file path!
        let drag_start = egui::pos2(12.0, 46.0);
        let drag_end = egui::pos2(950.0, 46.0);
        let _ = run(
            &ctx,
            raw_input_at(
                1.6,
                vec![
                    egui::Event::PointerMoved(drag_start),
                    egui::Event::PointerButton {
                        pos: drag_start,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            ),
            &mut app,
        );
        let _ = run(
            &ctx,
            raw_input_at(1.65, vec![egui::Event::PointerMoved(drag_end)]),
            &mut app,
        );
        let _ = run(
            &ctx,
            raw_input_at(
                1.7,
                vec![egui::Event::PointerButton {
                    pos: drag_end,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            ),
            &mut app,
        );
        assert_eq!(
            chrome::active_tab_popup_path(&ctx).as_deref(),
            Some(expected_a.as_str()),
            "popup must remain open after drag-selecting even if pointer released outside popup rect"
        );

        let out_copy = run(&ctx, raw_input_at(1.75, vec![egui::Event::Copy]), &mut app);
        let copied: Vec<String> = out_copy
            .platform_output
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            copied,
            vec![expected_a.clone()],
            "copying with popup path selected must copy the full file path and not editor text"
        );

        // 6. Sliding onto Tab 1 (`beta.rs`) switches the popup immediately to `beta.rs`,
        //    and sliding onto Tab 2 (`Untitled`) closes it.
        let tab1_pos = egui::pos2(130.0, 16.0);
        let _ = run(
            &ctx,
            raw_input_at(1.8, vec![egui::Event::PointerMoved(tab1_pos)]),
            &mut app,
        );
        assert_eq!(
            chrome::active_tab_popup_path(&ctx).as_deref(),
            Some(expected_b.as_str()),
            "moving onto another file tab must switch popup to that tab's full path"
        );

        // Escape dismisses the open popup cleanly.
        let _ = run(
            &ctx,
            key_input_at(1.9, egui::Key::Escape, egui::Modifiers::NONE, None),
            &mut app,
        );
        assert_eq!(
            chrome::active_tab_popup_path(&ctx),
            None,
            "pressing Escape must dismiss the tab path popup"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unnamed_idle_backup_writes_and_discard_removes() {
        let root = std::env::temp_dir().join(format!(
            "quip-unnamed-backup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&root).unwrap();

        let mut app = QuipApp::blank();
        app.launch_file_dir = Some(root.clone());
        app.new_tab();
        let index = app.tabs.len() - 1;
        app.tabs[index].doc.insert_at_caret("persisted untitled");
        assert!(app.tabs[index].doc.is_dirty());
        app.schedule_unnamed_backup(index, 1.0);
        assert_eq!(app.tabs[index].backup_due_at, Some(1.0 + backup::IDLE_SECS));

        app.flush_due_unnamed_backups(1.0 + backup::IDLE_SECS + 0.1, false);
        let id = app.tabs[index].backup_id.clone().expect("backup id assigned");
        assert_eq!(
            backup::read_buffer(&root, &id).unwrap(),
            "persisted untitled"
        );
        assert!(app.tabs[index].doc.is_dirty(), "backup must not mark clean");

        app.close_tab_now(index);
        assert!(backup::read_buffer(&root, &id).is_err());
        assert!(backup::load_index(&root).tabs.is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn unnamed_backup_restores_dirty_and_save_as_clears() {
        let root = std::env::temp_dir().join(format!(
            "quip-unnamed-restore-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&root).unwrap();
        let id = "restored1".to_string();
        backup::write_buffer(&root, &id, "hello from disk").unwrap();
        backup::save_index(
            &root,
            &BackupIndex {
                tabs: vec![BackupEntry {
                    id: id.clone(),
                    title_hint: "Untitled 9".into(),
                    caret: 5,
                    active: true,
                }],
            },
        )
        .unwrap();

        let mut app = QuipApp::blank();
        app.launch_file_dir = Some(root.clone());
        app.restore_unnamed_backups();
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].title_hint, "Untitled 9");
        assert_eq!(app.tabs[0].doc.text(), "hello from disk");
        assert!(app.tabs[0].doc.is_dirty());
        assert_eq!(app.tabs[0].doc.caret(), 5);
        assert_eq!(app.tabs[0].backup_id.as_deref(), Some(id.as_str()));

        let saved = root.join("named.txt");
        assert!(app.write_to(0, &saved, true));
        assert!(app.tabs[0].path.is_some());
        assert!(app.tabs[0].backup_id.is_none());
        assert!(backup::read_buffer(&root, &id).is_err());

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn backup_root_follows_folder_then_home() {
        let mut app = QuipApp::blank();
        assert_eq!(app.backup_root(), backup::home_dir());
        let folder = std::env::temp_dir().join(format!(
            "quip-backup-root-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&folder).unwrap();
        app.open_folder(folder.clone());
        assert_eq!(app.backup_root(), normalize_path(folder.clone()));
        app.close_folder();
        assert_eq!(app.backup_root(), backup::home_dir());
        fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn spawn_sibling_blank_and_same_workspace() {
        let folder = std::env::temp_dir().join(format!(
            "quip-spawn-ws-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&folder).unwrap();
        let mut app = QuipApp::blank();
        app.open_folder(folder.clone());
        let same = app.spawn_sibling(SpawnWindow::SameWorkspace);
        assert_eq!(same.project.root.as_deref(), Some(normalize_path(folder.clone()).as_path()));
        let blank = app.spawn_sibling(SpawnWindow::BlankWorkspace);
        assert!(blank.project.root.is_none());
        assert_eq!(blank.backup_root(), backup::home_dir());
        fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn unsaved_close_cancel_dismisses_prompt() {
        let mut app = QuipApp::blank();
        app.new_tab();
        let index = app.tabs.len() - 1;
        app.tabs[index].doc.insert_at_caret("unsaved");
        app.request_close(index);
        assert!(matches!(app.prompt, Some(Prompt::Close(i)) if i == index));
        assert_eq!(app.tabs.len(), 2);

        app.apply_prompt(PromptAction::Cancel);
        assert!(app.prompt.is_none(), "Cancel must dismiss the unsaved modal");
        assert_eq!(app.tabs.len(), 2, "Cancel must keep the dirty tab open");
    }
}
