//! A small stdio language-server client.
//!
//! The server is a process. Quip writes JSON-RPC messages framed with
//! `Content-Length` and reads diagnostics and completions back. Server
//! requests that would otherwise stall the process (`workspace/configuration`,
//! capability registration, progress tokens) are answered on the reader thread.

use std::collections::HashMap;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;

use quip_core::{Diagnostic, DiagnosticOrigin, Severity};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    Function,
    Method,
    Constructor,
    Field,
    Variable,
    Class,
    Module,
    Property,
    Keyword,
    Constant,
    Struct,
    Enum,
    Snippet,
    Other,
}

impl CompletionKind {
    pub fn from_lsp(code: Option<u64>) -> Self {
        match code {
            Some(2) => Self::Method,
            Some(3) => Self::Function,
            Some(4) => Self::Constructor,
            Some(5) => Self::Field,
            Some(6) => Self::Variable,
            Some(7 | 8) => Self::Class,
            Some(9) => Self::Module,
            Some(10) => Self::Property,
            Some(13 | 20) => Self::Enum,
            Some(14) => Self::Keyword,
            Some(15) => Self::Snippet,
            Some(21) => Self::Constant,
            Some(22) => Self::Struct,
            _ => Self::Other,
        }
    }

    pub fn is_callable(self) -> bool {
        matches!(self, Self::Function | Self::Method)
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Function => "fn",
            Self::Method => "meth",
            Self::Constructor => "init",
            Self::Field => "field",
            Self::Variable => "var",
            Self::Class => "cls",
            Self::Module => "mod",
            Self::Property => "prop",
            Self::Keyword => "kw",
            Self::Constant => "const",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Snippet => "snip",
            Self::Other => "",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionEdit {
    pub start_line: u32,
    pub start_utf16: u32,
    pub end_line: u32,
    pub end_utf16: u32,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionEntry {
    pub label: String,
    pub filter_text: String,
    pub detail: Option<String>,
    pub documentation: Option<String>,
    pub insert_text: String,
    pub kind: CompletionKind,
    pub edit: Option<CompletionEdit>,
    /// Raw LSP `CompletionItem` retained when documentation has not been resolved yet.
    pub raw_resolve: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverInfo {
    pub contents: String,
    /// Optional `(start_line, start_utf16, end_line, end_utf16)` range returned by the server.
    pub range: Option<(u32, u32, u32, u32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureHelpInfo {
    pub label: String,
    pub documentation: Option<String>,
    pub parameters: Vec<String>,
    pub active_parameter: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocationTarget {
    pub uri: String,
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Default)]
pub struct LspOutput {
    pub diagnostics: Vec<(String, Vec<Diagnostic>)>,
    /// `Some` when a completion response arrived this poll, including an empty list.
    pub completions: Option<Vec<CompletionEntry>>,
    /// Resolved `(label, detail, documentation)` from `completionItem/resolve`.
    pub resolved_completion: Option<(String, Option<String>, Option<String>)>,
    /// `Some` when a `textDocument/hover` response arrived.
    pub hover: Option<Option<HoverInfo>>,
    /// `Some` when a `textDocument/signatureHelp` response arrived.
    pub signature_help: Option<Option<SignatureHelpInfo>>,
    /// `Some` when a `textDocument/definition` response arrived.
    pub definition: Option<Option<LocationTarget>>,
    pub log: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LspStatus {
    Starting,
    Ready,
    Failed(String),
}

/// How to start a language server and which settings to hand it.
#[derive(Clone)]
pub struct LspLaunch {
    pub command: String,
    pub args: Vec<String>,
    /// Extra environment variables for the server process.
    pub env: Vec<(String, String)>,
    /// Sent on `initialize`. `Null` omits the field.
    pub initialization_options: Value,
    /// Sent via `workspace/didChangeConfiguration` and answered from `workspace/configuration`.
    pub settings: Value,
    /// Optional wakeup callback invoked from the reader thread when LSP messages arrive.
    pub wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for LspLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LspLaunch")
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env", &self.env)
            .field("initialization_options", &self.initialization_options)
            .field("settings", &self.settings)
            .field("has_wake", &self.wake.is_some())
            .finish()
    }
}

impl LspLaunch {
    pub fn new(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            command: command.into(),
            args,
            env: Vec::new(),
            initialization_options: Value::Null,
            settings: Value::Null,
            wake: None,
        }
    }
}

enum Incoming {
    Response { id: i64, result: Value },
    Error { id: i64, message: String },
    Notification { method: String, params: Value },
    Log(String),
    Closed,
}

enum Pending {
    Initialize,
    Completion,
    CompletionResolve,
    Hover,
    SignatureHelp,
    Definition,
}

pub struct LspClient {
    command: String,
    stdin: Arc<Mutex<std::process::ChildStdin>>,
    incoming: Receiver<Incoming>,
    next_id: i64,
    pending: HashMap<i64, Pending>,
    latest_completion: Option<i64>,
    latest_resolve: Option<i64>,
    latest_hover: Option<i64>,
    latest_signature: Option<i64>,
    latest_definition: Option<i64>,
    settings: Value,
    child: Child,
    status: LspStatus,
    stderr_tail: String,
}

impl LspClient {
    pub fn spawn(launch: &LspLaunch, root: &Path) -> Result<Self, String> {
        let mut process = Command::new(&launch.command);
        process
            .args(&launch.args)
            .envs(launch.env.iter().map(|(key, value)| (key.as_str(), value.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .current_dir(root);
        let mut child = process
            .spawn()
            .map_err(|err| spawn_message(&launch.command, &err))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("{} has no stdin", launch.command))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("{} has no stdout", launch.command))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| format!("{} has no stderr", launch.command))?;
        let stdin = Arc::new(Mutex::new(stdin));
        let (tx, rx) = mpsc::channel();

        let stdin_for_reader = Arc::clone(&stdin);
        let tx_stdout = tx.clone();
        let settings = Arc::new(launch.settings.clone());
        let wake_stdout = launch.wake.clone();
        thread::Builder::new()
            .name("quip-lsp".to_string())
            .spawn(move || read_stdout(stdout, stdin_for_reader, tx_stdout, settings, wake_stdout))
            .map_err(|err| format!("could not start the language server reader: {err}"))?;

        let wake_stderr = launch.wake.clone();
        thread::Builder::new()
            .name("quip-lsp-err".to_string())
            .spawn(move || read_stderr(stderr, tx, wake_stderr))
            .map_err(|err| format!("could not start the language server log reader: {err}"))?;

        let mut client = Self {
            command: launch.command.clone(),
            stdin,
            incoming: rx,
            next_id: 1,
            pending: HashMap::new(),
            latest_completion: None,
            latest_resolve: None,
            latest_hover: None,
            latest_signature: None,
            latest_definition: None,
            settings: launch.settings.clone(),
            child,
            status: LspStatus::Starting,
            stderr_tail: String::new(),
        };
        client.send_initialize(root, &launch.initialization_options)?;
        Ok(client)
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn status(&self) -> &LspStatus {
        &self.status
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.status, LspStatus::Ready)
    }

    pub fn status_line(&self) -> String {
        let name = command_name(&self.command);
        match &self.status {
            LspStatus::Starting => format!("{name} · connecting"),
            LspStatus::Ready => name.to_string(),
            LspStatus::Failed(message) => message.clone(),
        }
    }

    pub fn poll(&mut self) -> LspOutput {
        let mut output = LspOutput::default();
        loop {
            match self.incoming.try_recv() {
                Ok(Incoming::Response { id, result }) => self.on_response(id, result, &mut output),
                Ok(Incoming::Error { id, message }) => {
                    self.pending.remove(&id);
                    if self.latest_completion == Some(id) {
                        self.latest_completion = None;
                    }
                    if self.latest_resolve == Some(id) {
                        self.latest_resolve = None;
                    }
                    if self.latest_hover == Some(id) {
                        self.latest_hover = None;
                    }
                    if self.latest_signature == Some(id) {
                        self.latest_signature = None;
                    }
                    if self.latest_definition == Some(id) {
                        self.latest_definition = None;
                    }
                    output.log.push(message);
                }
                Ok(Incoming::Notification { method, params }) => {
                    if method == "textDocument/publishDiagnostics" {
                        if let Some(uri) = params.get("uri").and_then(Value::as_str) {
                            let diagnostics = parse_publish_diagnostics(&params);
                            output.diagnostics.push((uri.to_string(), diagnostics));
                        }
                    } else if method == "window/logMessage" || method == "window/showMessage" {
                        if let Some(message) = params.get("message").and_then(Value::as_str) {
                            output.log.push(message.to_string());
                        }
                    }
                }
                Ok(Incoming::Log(line)) => {
                    self.stderr_tail = truncate_line(&line);
                    output.log.push(line);
                }
                Ok(Incoming::Closed) => {
                    if !matches!(self.status, LspStatus::Failed(_)) {
                        let name = command_name(&self.command);
                        let detail = if self.stderr_tail.is_empty() {
                            format!("{name} stopped")
                        } else {
                            format!("{name} stopped: {}", self.stderr_tail)
                        };
                        self.status = LspStatus::Failed(detail);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !matches!(self.status, LspStatus::Failed(_)) {
                        self.status =
                            LspStatus::Failed(format!("{} stopped", command_name(&self.command)));
                    }
                    break;
                }
            }
        }
        if let Some(status) = self.child.try_wait().ok().flatten() {
            if !matches!(self.status, LspStatus::Failed(_)) {
                self.status = LspStatus::Failed(format!(
                    "{} exited ({status})",
                    command_name(&self.command)
                ));
            }
        }
        output
    }

    pub fn did_open(&mut self, uri: &str, language_id: &str, version: i32, text: &str) {
        if !self.is_ready() {
            return;
        }
        let _ = self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id,
                    "version": version,
                    "text": text,
                }
            }),
        );
    }

    pub fn did_change(&mut self, uri: &str, version: i32, text: &str) {
        if !self.is_ready() {
            return;
        }
        let _ = self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [{ "text": text }]
            }),
        );
    }

    pub fn did_save(&mut self, uri: &str, text: &str) {
        if !self.is_ready() {
            return;
        }
        let _ = self.notify(
            "textDocument/didSave",
            json!({
                "textDocument": { "uri": uri },
                "text": text
            }),
        );
    }

    pub fn did_close(&mut self, uri: &str) {
        if !self.is_ready() {
            return;
        }
        let _ = self.notify(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": uri } }),
        );
    }

    pub fn request_completion(&mut self, uri: &str, line: u32, character: u32) {
        if !self.is_ready() {
            return;
        }
        let id = match self.request(
            "textDocument/completion",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }),
        ) {
            Ok(id) => id,
            Err(err) => {
                self.status = LspStatus::Failed(err);
                return;
            }
        };
        self.pending.insert(id, Pending::Completion);
        self.latest_completion = Some(id);
    }

    pub fn request_completion_resolve(&mut self, item: &Value) {
        if !self.is_ready() {
            return;
        }
        let id = match self.request("completionItem/resolve", item.clone()) {
            Ok(id) => id,
            Err(err) => {
                self.status = LspStatus::Failed(err);
                return;
            }
        };
        self.pending.insert(id, Pending::CompletionResolve);
        self.latest_resolve = Some(id);
    }

    pub fn request_hover(&mut self, uri: &str, line: u32, character: u32) {
        if !self.is_ready() {
            return;
        }
        let id = match self.request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }),
        ) {
            Ok(id) => id,
            Err(err) => {
                self.status = LspStatus::Failed(err);
                return;
            }
        };
        self.pending.insert(id, Pending::Hover);
        self.latest_hover = Some(id);
    }

    pub fn request_signature_help(&mut self, uri: &str, line: u32, character: u32) {
        if !self.is_ready() {
            return;
        }
        let id = match self.request(
            "textDocument/signatureHelp",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }),
        ) {
            Ok(id) => id,
            Err(err) => {
                self.status = LspStatus::Failed(err);
                return;
            }
        };
        self.pending.insert(id, Pending::SignatureHelp);
        self.latest_signature = Some(id);
    }

    pub fn request_definition(&mut self, uri: &str, line: u32, character: u32) {
        if !self.is_ready() {
            return;
        }
        let id = match self.request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }),
        ) {
            Ok(id) => id,
            Err(err) => {
                self.status = LspStatus::Failed(err);
                return;
            }
        };
        self.pending.insert(id, Pending::Definition);
        self.latest_definition = Some(id);
    }

    fn on_response(&mut self, id: i64, result: Value, output: &mut LspOutput) {
        let kind = self.pending.remove(&id);
        match kind {
            Some(Pending::Initialize) => {
                if self.notify("initialized", json!({})).is_err() {
                    self.status = LspStatus::Failed(format!(
                        "could not finish starting {}",
                        command_name(&self.command)
                    ));
                    return;
                }
                if !self.settings.is_null() {
                    let _ = self.notify(
                        "workspace/didChangeConfiguration",
                        json!({ "settings": self.settings.clone() }),
                    );
                }
                log::info!("language server ready: {}", self.command);
                self.status = LspStatus::Ready;
            }
            Some(Pending::Completion) => {
                if self.latest_completion == Some(id) {
                    self.latest_completion = None;
                    output.completions = Some(parse_completions_owned(result));
                }
            }
            Some(Pending::CompletionResolve) => {
                if self.latest_resolve == Some(id) {
                    self.latest_resolve = None;
                    if let Some(label) = result.get("label").and_then(Value::as_str) {
                        let detail = result
                            .get("detail")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let docs = result.get("documentation").and_then(extract_documentation);
                        output.resolved_completion = Some((label.to_string(), detail, docs));
                    }
                }
            }
            Some(Pending::Hover) => {
                if self.latest_hover == Some(id) {
                    self.latest_hover = None;
                    output.hover = Some(parse_hover(&result));
                }
            }
            Some(Pending::SignatureHelp) => {
                if self.latest_signature == Some(id) {
                    self.latest_signature = None;
                    output.signature_help = Some(parse_signature_help(&result));
                }
            }
            Some(Pending::Definition) => {
                if self.latest_definition == Some(id) {
                    self.latest_definition = None;
                    output.definition = Some(parse_definition(&result));
                }
            }
            None => {}
        }
    }

    fn send_initialize(&mut self, root: &Path, initialization_options: &Value) -> Result<(), String> {
        let root_uri = file_uri(root);
        let mut params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "quip", "version": env!("CARGO_PKG_VERSION") },
            "rootUri": root_uri,
            "capabilities": {
                "general": {
                    "positionEncodings": ["utf-16"]
                },
                "textDocument": {
                    "synchronization": {
                        "dynamicRegistration": false,
                        "didSave": true
                    },
                    "completion": {
                        "dynamicRegistration": false,
                        "completionItem": {
                            "snippetSupport": false,
                            "documentationFormat": ["plaintext", "markdown"],
                            "resolveSupport": {
                                "properties": ["documentation", "detail"]
                            }
                        }
                    },
                    "hover": {
                        "dynamicRegistration": false,
                        "contentFormat": ["plaintext", "markdown"]
                    },
                    "signatureHelp": {
                        "dynamicRegistration": false,
                        "signatureInformation": {
                            "documentationFormat": ["plaintext", "markdown"],
                            "parameterInformation": {
                                "labelOffsetSupport": true
                            }
                        }
                    },
                    "definition": {
                        "dynamicRegistration": false,
                        "linkSupport": true
                    },
                    "publishDiagnostics": {
                        "relatedInformation": false
                    }
                },
                "workspace": {
                    "configuration": true,
                    "didChangeConfiguration": {
                        "dynamicRegistration": false
                    }
                }
            }
        });
        if !initialization_options.is_null() {
            params["initializationOptions"] = initialization_options.clone();
        }
        let id = self.request("initialize", params)?;
        self.pending.insert(id, Pending::Initialize);
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<i64, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.write(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))?;
        Ok(id)
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.write(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        }))
    }

    fn write(&mut self, message: &Value) -> Result<(), String> {
        write_message(&self.stdin, message).map_err(|err| {
            let message = format!("lost contact with {}: {err}", self.command);
            self.status = LspStatus::Failed(message.clone());
            message
        })
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn file_uri(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| Path::new(".").to_path_buf())
            .join(path)
    };
    let mut uri = String::from("file://");
    for byte in absolute.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                uri.push(byte as char);
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}

pub fn uri_to_path(uri: &str) -> Option<std::path::PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
            let value = u8::from_str_radix(hex, 16).ok()?;
            decoded.push(value);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let text = String::from_utf8(decoded).ok()?;
    Some(std::path::PathBuf::from(text))
}

pub fn encode_message(body: &[u8]) -> Vec<u8> {
    let mut message = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    message.extend_from_slice(body);
    message
}

pub fn read_message(reader: &mut impl BufRead) -> std::io::Result<Vec<u8>> {
    let mut length = None;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "language server closed the stream",
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed
            .split_once(':')
            .filter(|(name, _)| name.eq_ignore_ascii_case("Content-Length"))
            .map(|(_, value)| value.trim())
        {
            length = Some(value.parse::<usize>().map_err(|err| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, err)
            })?);
        }
    }
    let length = length.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "language server header had no Content-Length",
        )
    })?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(body)
}

pub fn parse_completions(result: &Value) -> Vec<CompletionEntry> {
    parse_completions_owned(result.clone())
}

pub fn parse_completions_owned(result: Value) -> Vec<CompletionEntry> {
    let items = match result {
        Value::Array(items) => items,
        Value::Object(mut map) => match map.remove("items") {
            Some(Value::Array(items)) => items,
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let Some(label_str) = item.get("label").and_then(Value::as_str) else {
            continue;
        };
        let label = label_str.to_string();
        let insert_raw = item
            .get("insertText")
            .and_then(Value::as_str)
            .unwrap_or_else(|| label.split('(').next().unwrap_or(&label));
        let insert_text = plain_insert(insert_raw, &label);
        let filter_text = item
            .get("filterText")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                label
                    .split('(')
                    .next()
                    .unwrap_or(&label)
                    .trim()
                    .to_string()
            });
        let detail = item
            .get("detail")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let documentation = item.get("documentation").and_then(extract_documentation);
        let kind = CompletionKind::from_lsp(item.get("kind").and_then(Value::as_u64));
        let edit = item.get("textEdit").and_then(parse_text_edit);
        let raw_resolve = if documentation.is_none() {
            Some(item)
        } else {
            None
        };
        entries.push(CompletionEntry {
            label,
            filter_text,
            detail,
            documentation,
            insert_text,
            kind,
            edit,
            raw_resolve,
        });
    }
    entries
}

/// Filters and ranks `entries` against `prefix` in-place into `out_indices` with zero per-item
/// heap allocations. Exact & case-sensitive prefix matches (`"prin"` -> `"print"`) always rank
/// ahead of underscore-prefixed symbols and fuzzy subsequence matches.
pub fn filter_completion_indices(
    entries: &[CompletionEntry],
    prefix: &str,
    out_indices: &mut Vec<usize>,
) {
    out_indices.clear();
    if prefix.is_empty() {
        out_indices.extend(0..entries.len());
        return;
    }
    let prefix_lower = prefix.to_ascii_lowercase();
    let mut scored: Vec<((u8, usize, usize), usize)> = Vec::with_capacity(entries.len().min(128));
    for (index, entry) in entries.iter().enumerate() {
        let key = if entry.filter_text.is_empty() {
            entry.label.as_str()
        } else {
            entry.filter_text.as_str()
        };
        if let Some(rank) = score_completion_key(key, prefix, &prefix_lower) {
            scored.push((rank, index));
        }
    }
    scored.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    out_indices.extend(scored.into_iter().map(|(_, index)| index));
}

fn score_completion_key(key: &str, prefix: &str, prefix_lower: &str) -> Option<(u8, usize, usize)> {
    let leading_underscores = key.bytes().take_while(|&b| b == b'_').count();
    if key == prefix {
        return Some((0, 0, key.len()));
    }
    if key.eq_ignore_ascii_case(prefix) {
        return Some((1, 0, key.len()));
    }
    if key.starts_with(prefix) {
        return Some((2, leading_underscores, key.len()));
    }
    if key.len() >= prefix.len()
        && key.is_char_boundary(prefix.len())
        && key[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        return Some((3, leading_underscores, key.len()));
    }
    if prefix.is_ascii() && key.is_ascii() {
        let kb = key.as_bytes();
        let pb = prefix_lower.as_bytes();
        if pb.len() > kb.len() {
            return None;
        }
        // Check contiguous case-insensitive substring first.
        for start in 0..=(kb.len() - pb.len()) {
            if kb[start..start + pb.len()].eq_ignore_ascii_case(pb) {
                return Some((4, leading_underscores * 16 + start, key.len()));
            }
        }
        // Subsequence match.
        let mut p_idx = 0usize;
        let mut first_pos = 0usize;
        for (k_idx, &b) in kb.iter().enumerate() {
            if b.to_ascii_lowercase() == pb[p_idx] {
                if p_idx == 0 {
                    first_pos = k_idx;
                }
                p_idx += 1;
                if p_idx == pb.len() {
                    let span = k_idx.saturating_sub(first_pos);
                    return Some((5, leading_underscores * 32 + first_pos + span, key.len()));
                }
            }
        }
        return None;
    }

    let key_lower = key.to_lowercase();
    if let Some(pos) = key_lower.find(prefix_lower) {
        return Some((4, leading_underscores * 16 + pos, key.len()));
    }
    let mut needle = prefix_lower.chars();
    let mut current = needle.next()?;
    let mut gaps = 0usize;
    for ch in key_lower.chars() {
        if ch == current {
            match needle.next() {
                Some(next) => current = next,
                None => return Some((5, leading_underscores * 32 + gaps, key.len())),
            }
        } else {
            gaps += 1;
        }
    }
    None
}

pub fn extract_documentation(value: &Value) -> Option<String> {
    let raw = match value {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            if let Some(v) = map.get("value").and_then(Value::as_str) {
                v.to_string()
            } else {
                return None;
            }
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(extract_documentation).collect();
            if parts.is_empty() {
                return None;
            }
            parts.join("\n\n")
        }
        _ => return None,
    };
    let cleaned = clean_markdown(&raw);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn clean_markdown(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            continue;
        }
        if trimmed == "---" {
            if !lines.last().is_some_and(|prev: &String| prev.is_empty()) {
                lines.push(String::new());
            }
            continue;
        }
        let unescaped = line
            .replace("\\_", "_")
            .replace("\\*", "*")
            .replace("&nbsp;", " ");
        lines.push(unescaped);
    }
    lines.join("\n").trim().to_string()
}

pub fn parse_hover(result: &Value) -> Option<HoverInfo> {
    if result.is_null() {
        return None;
    }
    let contents = result.get("contents").and_then(extract_documentation)?;
    let range = result.get("range").and_then(|r| {
        let start = r.get("start")?;
        let end = r.get("end")?;
        Some((
            start.get("line")?.as_u64()? as u32,
            start.get("character")?.as_u64()? as u32,
            end.get("line")?.as_u64()? as u32,
            end.get("character")?.as_u64()? as u32,
        ))
    });
    Some(HoverInfo { contents, range })
}

pub fn parse_signature_help(result: &Value) -> Option<SignatureHelpInfo> {
    if result.is_null() {
        return None;
    }
    let signatures = result.get("signatures")?.as_array()?;
    if signatures.is_empty() {
        return None;
    }
    let active_sig = result
        .get("activeSignature")
        .and_then(Value::as_u64)
        .map(|i| i as usize)
        .unwrap_or(0)
        .min(signatures.len() - 1);
    let sig = &signatures[active_sig];
    let label = sig.get("label")?.as_str()?.trim().to_string();
    if label.is_empty() {
        return None;
    }
    let documentation = sig.get("documentation").and_then(extract_documentation);
    let parameters = sig
        .get("parameters")
        .and_then(Value::as_array)
        .map(|params| {
            params
                .iter()
                .filter_map(|p| {
                    if let Some(s) = p.get("label").and_then(Value::as_str) {
                        Some(s.to_string())
                    } else if let Some(arr) = p.get("label").and_then(Value::as_array) {
                        let start = arr.first()?.as_u64()? as usize;
                        let end = arr.get(1)?.as_u64()? as usize;
                        label.get(start..end).map(str::to_string)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let active_parameter = sig
        .get("activeParameter")
        .or_else(|| result.get("activeParameter"))
        .and_then(Value::as_u64)
        .map(|i| i as usize);
    Some(SignatureHelpInfo {
        label,
        documentation,
        parameters,
        active_parameter,
    })
}

pub fn parse_definition(result: &Value) -> Option<LocationTarget> {
    if result.is_null() {
        return None;
    }
    if result.is_object() {
        return parse_single_location(result);
    }
    let items = result.as_array()?;
    items.iter().find_map(parse_single_location)
}

fn parse_single_location(item: &Value) -> Option<LocationTarget> {
    if let Some(uri) = item.get("uri").and_then(Value::as_str) {
        let start = item.get("range")?.get("start")?;
        return Some(LocationTarget {
            uri: uri.to_string(),
            line: start.get("line")?.as_u64()? as u32,
            character: start.get("character")?.as_u64()? as u32,
        });
    }
    if let Some(target_uri) = item.get("targetUri").and_then(Value::as_str) {
        let range = item
            .get("targetSelectionRange")
            .or_else(|| item.get("targetRange"))?;
        let start = range.get("start")?;
        return Some(LocationTarget {
            uri: target_uri.to_string(),
            line: start.get("line")?.as_u64()? as u32,
            character: start.get("character")?.as_u64()? as u32,
        });
    }
    None
}

pub fn parse_publish_diagnostics(params: &Value) -> Vec<Diagnostic> {
    let Some(items) = params.get("diagnostics").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let message = item.get("message")?.as_str()?.to_string();
            let range = item.get("range")?;
            let start = range.get("start")?;
            let end = range.get("end")?;
            Some(Diagnostic {
                start_line: start.get("line")?.as_u64()? as u32,
                start_utf16: start.get("character")?.as_u64()? as u32,
                end_line: end.get("line")?.as_u64()? as u32,
                end_utf16: end.get("character")?.as_u64()? as u32,
                message,
                severity: match item.get("severity").and_then(Value::as_u64) {
                    Some(1) => Severity::Error,
                    Some(2) => Severity::Warning,
                    Some(3) => Severity::Info,
                    Some(4) => Severity::Hint,
                    _ => Severity::Error,
                },
                source: item
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or("language server")
                    .to_string(),
                origin: DiagnosticOrigin::LanguageServer,
            })
        })
        .collect()
}

fn parse_text_edit(value: &Value) -> Option<CompletionEdit> {
    let new_text = value.get("newText")?.as_str()?.to_string();
    let range = value.get("range").or_else(|| value.get("insert"))?;
    let start = range.get("start")?;
    let end = range.get("end")?;
    Some(CompletionEdit {
        start_line: start.get("line")?.as_u64()? as u32,
        start_utf16: start.get("character")?.as_u64()? as u32,
        end_line: end.get("line")?.as_u64()? as u32,
        end_utf16: end.get("character")?.as_u64()? as u32,
        new_text: plain_insert(&new_text, &new_text),
    })
}

fn plain_insert(text: &str, fallback: &str) -> String {
    if !text.contains('$') {
        return text.to_string();
    }
    if !fallback.contains('$') {
        return fallback.to_string();
    }
    text.replace("$0", "").replace("$1", "")
}

fn read_stdout(
    stdout: std::process::ChildStdout,
    stdin: Arc<Mutex<std::process::ChildStdin>>,
    tx: mpsc::Sender<Incoming>,
    settings: Arc<Value>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let mut reader = BufReader::new(stdout);
    loop {
        let body = match read_message(&mut reader) {
            Ok(body) => body,
            Err(_) => {
                let _ = tx.send(Incoming::Closed);
                if let Some(wake) = &wake {
                    wake();
                }
                break;
            }
        };
        let value: Value = match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(err) => {
                let _ = tx.send(Incoming::Log(format!("ignored a malformed message: {err}")));
                continue;
            }
        };
        if let Some(method) = value.get("method").and_then(Value::as_str) {
            if let Some(id) = value.get("id") {
                if !id.is_null() {
                    let result = server_request_result(method, value.get("params"), &settings);
                    let response = match result {
                        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                        Err(message) => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": message }
                        }),
                    };
                    if write_message(&stdin, &response).is_err() {
                        let _ = tx.send(Incoming::Closed);
                        if let Some(wake) = &wake {
                            wake();
                        }
                        break;
                    }
                    continue;
                }
            }
            let should_wake =
                method == "textDocument/publishDiagnostics" || method == "window/showMessage";
            let _ = tx.send(Incoming::Notification {
                method: method.to_string(),
                params: value.get("params").cloned().unwrap_or(Value::Null),
            });
            if should_wake {
                if let Some(wake) = &wake {
                    wake();
                }
            }
        } else if let Some(id) = value.get("id").and_then(Value::as_i64) {
            if let Some(error) = value.get("error") {
                let _ = tx.send(Incoming::Error {
                    id,
                    message: error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("language server error")
                        .to_string(),
                });
            } else {
                let _ = tx.send(Incoming::Response {
                    id,
                    result: value.get("result").cloned().unwrap_or(Value::Null),
                });
            }
            if let Some(wake) = &wake {
                wake();
            }
        }
    }
}

fn server_request_result(method: &str, params: Option<&Value>, settings: &Value) -> Result<Value, String> {
    match method {
        "workspace/configuration" => {
            let items = params
                .and_then(|params| params.get("items"))
                .and_then(Value::as_array);
            let Some(items) = items else {
                return Ok(Value::Array(Vec::new()));
            };
            let values = items
                .iter()
                .map(|item| {
                    let section = item.get("section").and_then(Value::as_str).unwrap_or("");
                    lookup_section(settings, section).cloned().unwrap_or(Value::Null)
                })
                .collect();
            Ok(Value::Array(values))
        }
        "client/registerCapability"
        | "client/unregisterCapability"
        | "window/workDoneProgress/create"
        | "workspace/semanticTokens/refresh"
        | "workspace/codeLens/refresh"
        | "workspace/inlayHint/refresh" => Ok(Value::Null),
        "window/showMessageRequest" => Ok(Value::Null),
        "workspace/applyEdit" => Ok(json!({ "applied": false })),
        "workspace/workspaceFolders" => Ok(Value::Null),
        other => Err(format!("method not found: {other}")),
    }
}

fn read_stderr(
    stderr: std::process::ChildStderr,
    tx: mpsc::Sender<Incoming>,
    _wake: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let reader = BufReader::new(stderr);
    for line in reader.lines() {
        match line {
            Ok(line) => {
                if tx.send(Incoming::Log(line)).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn write_message(stdin: &Mutex<impl Write>, message: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(message)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let bytes = encode_message(&body);
    let mut stdin = stdin
        .lock()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::Other, "language server stdin lock"))?;
    stdin.write_all(&bytes)?;
    stdin.flush()
}

fn lookup_section<'a>(settings: &'a Value, section: &str) -> Option<&'a Value> {
    if section.is_empty() {
        return Some(settings);
    }
    let mut current = settings;
    for part in section.split('.') {
        current = current.get(part)?;
    }
    Some(current)
}

fn command_name(command: &str) -> &str {
    Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(command)
}

fn spawn_message(command: &str, err: &std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::NotFound {
        if command.contains('/') || command.contains('\\') {
            format!("{command} was not found")
        } else {
            format!("{command} was not found on PATH")
        }
    } else {
        format!("could not start {}: {err}", command_name(command))
    }
}

fn truncate_line(line: &str) -> String {
    let mut truncated: String = line.chars().take(180).collect();
    if line.chars().count() > 180 {
        truncated.push('…');
    }
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frames_round_trip() {
        let body = br#"{"jsonrpc":"2.0","method":"initialized"}"#;
        let bytes = encode_message(body);
        let mut cursor = Cursor::new(bytes);
        let decoded = read_message(&mut cursor).unwrap();
        assert_eq!(decoded, body);
    }

    #[test]
    fn file_uris_escape_spaces() {
        let uri = file_uri(Path::new("/Users/ada lovelace/main.rs"));
        assert_eq!(uri, "file:///Users/ada%20lovelace/main.rs");
        assert_eq!(
            uri_to_path(&uri).unwrap(),
            Path::new("/Users/ada lovelace/main.rs")
        );
    }

    #[test]
    fn completions_accept_a_list_or_a_completion_list() {
        let list = json!([
            {
                "label": "len",
                "insertText": "len()",
                "detail": "fn()",
                "textEdit": {
                    "range": {
                        "start": { "line": 1, "character": 2 },
                        "end": { "line": 1, "character": 4 }
                    },
                    "newText": "len()"
                }
            }
        ]);
        let entries = parse_completions(&list);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, "len");
        assert_eq!(entries[0].insert_text, "len()");
        assert_eq!(entries[0].edit.as_ref().unwrap().new_text, "len()");

        let wrapped = json!({ "isIncomplete": false, "items": list });
        assert_eq!(parse_completions(&wrapped).len(), 1);
    }

    #[test]
    fn configuration_requests_get_one_null_per_item() {
        let params = json!({ "items": [{ "section": "rust-analyzer" }, { "section": "editor" }] });
        let result = server_request_result("workspace/configuration", Some(&params), &Value::Null).unwrap();
        assert_eq!(result, json!([null, null]));
    }

    #[test]
    fn configuration_returns_the_requested_section() {
        let settings = json!({
            "pylsp": { "plugins": { "jedi": { "environment": "/venv/bin/python" } } }
        });
        let params = json!({
            "items": [
                { "section": "pylsp.plugins.jedi" },
                { "section": "python" }
            ]
        });
        let result = server_request_result("workspace/configuration", Some(&params), &settings).unwrap();
        assert_eq!(result[0]["environment"], "/venv/bin/python");
        assert!(result[1].is_null());
    }

    #[test]
    fn filter_completions_ranks_print_first_for_prin_and_parses_docs_hover_and_definition() {
        let list = json!([
            {
                "label": "_private_print_helper(x)",
                "insertText": "_private_print_helper",
                "kind": 3
            },
            {
                "label": "PendingDeprecationWarning",
                "insertText": "PendingDeprecationWarning",
                "kind": 7
            },
            {
                "label": "print(*values, sep=' ', end='\\n')",
                "insertText": "print",
                "kind": 3,
                "detail": "builtin function",
                "documentation": {
                    "kind": "markdown",
                    "value": "```python\nprint(*values, sep=' ', end='\\n')\n```\n---\nPrints the values to a stream."
                }
            }
        ]);
        let entries = parse_completions(&list);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[2].kind, CompletionKind::Function);
        assert!(entries[2].kind.is_callable());
        assert_eq!(entries[2].filter_text, "print");
        assert!(entries[2]
            .documentation
            .as_deref()
            .unwrap()
            .contains("Prints the values to a stream."));

        let mut indices = Vec::new();
        filter_completion_indices(&entries, "prin", &mut indices);
        assert_eq!(entries[indices[0]].insert_text, "print");

        let hover = parse_hover(&json!({
            "contents": { "kind": "markdown", "value": "```python\ndef now(tz=None) -> datetime\n```\nReturns new datetime." },
            "range": { "start": { "line": 3, "character": 9 }, "end": { "line": 3, "character": 12 } }
        }))
        .unwrap();
        assert!(hover.contents.contains("def now(tz=None) -> datetime"));
        assert_eq!(hover.range, Some((3, 9, 3, 12)));

        let sig = parse_signature_help(&json!({
            "signatures": [{
                "label": "timedelta(days: float = 0, seconds: float = 0)",
                "documentation": "Difference between two datetime values.",
                "parameters": [
                    { "label": [10, 25] },
                    { "label": "seconds: float = 0" }
                ]
            }],
            "activeSignature": 0,
            "activeParameter": 1
        }))
        .unwrap();
        assert_eq!(sig.parameters[0], "days: float = 0");
        assert_eq!(sig.active_parameter, Some(1));

        let loc = parse_definition(&json!([
            {
                "targetUri": "file:///usr/lib/python3/datetime.py",
                "targetRange": { "start": { "line": 500, "character": 0 }, "end": { "line": 550, "character": 0 } },
                "targetSelectionRange": { "start": { "line": 501, "character": 6 }, "end": { "line": 501, "character": 15 } }
            }
        ]))
        .unwrap();
        assert_eq!(loc.uri, "file:///usr/lib/python3/datetime.py");
        assert_eq!((loc.line, loc.character), (501, 6));
    }
}
