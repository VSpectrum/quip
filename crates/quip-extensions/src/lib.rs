//! Features are how Quip grows.
//!
//! A feature is a `quip.toml` file. It can contribute a language, a
//! stdio language server, and a linter. Grammars are compiled into the syntax
//! engine and referenced by id; a file that omits `grammar` keeps the grammar
//! the built-in feature already registered.
//!
//! Linters are external programs. On save, Quip runs the command and reads
//! JSON objects, one per line:
//!
//! ```json
//! {"line": 1, "column": 1, "end_line": 1, "end_column": 4, "severity": "warning", "message": "unused"}
//! ```
//!
//! `line` and `column` are 1-based Unicode scalar indexes. `{file}` in an
//! argument is replaced with the file path; if it never appears, the path is
//! appended.

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use quip_core::{Diagnostic, DiagnosticOrigin, Severity};
use serde::Deserialize;

mod lsp;
mod python;
pub use lsp::{
    expand_user_path, find_server_in_dir, format_lsp_not_found, resolve_lsp_command,
    LspResolveContext, LspSource, ResolvedLsp, DEFAULT_GLOBAL_LSP_DIR, DEFAULT_LOCAL_LSP_DIR,
};
pub use python::{discover_pythons, interpreter_from_executable, language_server_settings, PythonInterpreter};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeatureOrigin {
    Builtin,
    Directory(PathBuf),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct FeatureManifest {
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub language: Option<LanguageContribution>,
    #[serde(default)]
    pub lsp: Option<ProcessSpec>,
    #[serde(default)]
    pub linter: Option<ProcessSpec>,
}

fn default_version() -> String {
    "0.0.0".to_string()
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct LanguageContribution {
    pub id: String,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub grammar: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ProcessSpec {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub root_markers: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Feature {
    pub manifest: FeatureManifest,
    pub origin: FeatureOrigin,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("could not read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("could not parse {path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("{path}: feature id is empty")]
    EmptyId { path: PathBuf },
}

pub struct FeatureHost {
    features: Vec<Feature>,
}

impl FeatureHost {
    pub fn with_builtins() -> Self {
        let mut host = Self {
            features: Vec::new(),
        };
        host.features.push(Feature {
            manifest: builtin_rust(),
            origin: FeatureOrigin::Builtin,
        });
        host.features.push(Feature {
            manifest: builtin_python(),
            origin: FeatureOrigin::Builtin,
        });
        host
    }

    pub fn features(&self) -> &[Feature] {
        &self.features
    }

    pub fn get(&self, id: &str) -> Option<&Feature> {
        self.features.iter().find(|feature| feature.manifest.id == id)
    }

    /// Replace a feature with the same id, or append it.
    ///
    /// A missing grammar inherits the previous grammar so a user file can
    /// change the language server without dropping syntax highlighting.
    pub fn overlay(&mut self, mut manifest: FeatureManifest, origin: FeatureOrigin) {
        normalize_extensions(&mut manifest);
        if let Some(existing) = self
            .features
            .iter_mut()
            .find(|feature| feature.manifest.id == manifest.id)
        {
            let old_grammar = existing
                .manifest
                .language
                .as_ref()
                .and_then(|language| language.grammar.clone());
            if let Some(language) = manifest.language.as_mut() {
                if language.grammar.is_none() {
                    language.grammar = old_grammar;
                }
            }
            existing.manifest = manifest;
            existing.origin = origin;
        } else {
            self.features.push(Feature { manifest, origin });
        }
    }

    pub fn load_str(&mut self, toml_text: &str, origin: FeatureOrigin) -> Result<(), toml::de::Error> {
        let manifest: FeatureManifest = toml::from_str(toml_text)?;
        self.overlay(manifest, origin);
        Ok(())
    }

    /// Load every `*/quip.toml` inside `dir`. A missing directory is ignored.
    pub fn load_dir(&mut self, dir: &Path) -> Vec<String> {
        let mut notes = Vec::new();
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return notes,
            Err(err) => {
                notes.push(format!("{}: {err}", dir.display()));
                return notes;
            }
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|entry| entry.ok().map(|e| e.path())).collect();
        paths.sort();
        for path in paths {
            if !path.is_dir() {
                continue;
            }
            let manifest_path = path.join("quip.toml");
            if !manifest_path.exists() {
                continue;
            }
            match load_manifest_file(&manifest_path) {
                Ok(manifest) => self.overlay(manifest, FeatureOrigin::Directory(path)),
                Err(err) => notes.push(err.to_string()),
            }
        }
        notes
    }

    pub fn feature_for_extension(&self, extension: &str) -> Option<&Feature> {
        let extension = extension.trim_start_matches('.').to_ascii_lowercase();
        if extension.is_empty() {
            return None;
        }
        self.features.iter().rev().find(|feature| {
            feature
                .manifest
                .language
                .as_ref()
                .is_some_and(|language| {
                    language
                        .extensions
                        .iter()
                        .any(|candidate| candidate.eq_ignore_ascii_case(&extension))
                })
        })
    }
}

impl Default for FeatureHost {
    fn default() -> Self {
        Self::with_builtins()
    }
}

pub fn find_project_root(start_file: &Path, markers: &[String], folder: Option<&Path>) -> PathBuf {
    let start = start_file
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(start_file);
    if !markers.is_empty() {
        let mut dir = start.to_path_buf();
        loop {
            if markers.iter().any(|marker| dir.join(marker).exists()) {
                return dir;
            }
            if !dir.pop() {
                break;
            }
        }
    }
    if let Some(folder) = folder {
        if start_file.starts_with(folder) {
            return folder.to_path_buf();
        }
    }
    start.to_path_buf()
}

pub fn run_linter(spec: &ProcessSpec, file: &Path, text: &str) -> Result<Vec<Diagnostic>, String> {
    let mut command = Command::new(&spec.command);
    let file_string = file.display().to_string();
    let mut used_placeholder = false;
    for arg in &spec.args {
        if arg.contains("{file}") {
            used_placeholder = true;
            command.arg(arg.replace("{file}", &file_string));
        } else {
            command.arg(arg);
        }
    }
    if !used_placeholder {
        command.arg(file);
    }
    if let Some(parent) = file.parent() {
        if parent.is_dir() {
            command.current_dir(parent);
        }
    }
    let output = command.output().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            format!("{} was not found on PATH", spec.command)
        } else {
            format!("could not start {}: {err}", spec.command)
        }
    })?;
    if !output.status.success() && output.stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        if stderr.is_empty() {
            return Err(format!(
                "{} exited with {}",
                spec.command,
                output.status.code().unwrap_or(-1)
            ));
        }
        return Err(format!("{}: {stderr}", spec.command));
    }
    Ok(parse_linter_stdout(&output.stdout, text))
}

pub fn parse_linter_stdout(stdout: &[u8], text: &str) -> Vec<Diagnostic> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut diagnostics = Vec::new();
    for line in String::from_utf8_lossy(stdout).lines() {
        let line = line.trim();
        if line.is_empty() || !line.starts_with('{') {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<LintLine>(line) else {
            continue;
        };
        let start_line = parsed.line.saturating_sub(1);
        let end_line = parsed.end_line.unwrap_or(parsed.line).saturating_sub(1);
        let start_col = parsed.column.saturating_sub(1);
        let end_col = parsed
            .end_column
            .unwrap_or(parsed.column.saturating_add(1))
            .saturating_sub(1);
        diagnostics.push(Diagnostic {
            start_line,
            start_utf16: column_to_utf16(&lines, start_line, start_col),
            end_line,
            end_utf16: column_to_utf16(&lines, end_line, end_col),
            message: parsed.message,
            severity: parse_severity(parsed.severity.as_deref()),
            source: "linter".to_string(),
            origin: DiagnosticOrigin::Linter,
        });
    }
    diagnostics
}

#[derive(Debug, Deserialize)]
struct LintLine {
    line: u32,
    column: u32,
    end_line: Option<u32>,
    end_column: Option<u32>,
    severity: Option<String>,
    message: String,
}

fn column_to_utf16(lines: &[&str], line: u32, char_col: u32) -> u32 {
    let Some(text) = lines.get(line as usize) else {
        return char_col;
    };
    quip_core::char_to_utf16(text, char_col as usize)
}

fn parse_severity(value: Option<&str>) -> Severity {
    match value.unwrap_or("error").to_ascii_lowercase().as_str() {
        "warning" | "warn" => Severity::Warning,
        "info" | "information" | "note" => Severity::Info,
        "hint" => Severity::Hint,
        _ => Severity::Error,
    }
}

fn load_manifest_file(path: &Path) -> Result<FeatureManifest, LoadError> {
    let text = fs::read_to_string(path).map_err(|source| LoadError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let manifest: FeatureManifest = toml::from_str(&text).map_err(|source| LoadError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    if manifest.id.trim().is_empty() {
        return Err(LoadError::EmptyId {
            path: path.to_path_buf(),
        });
    }
    Ok(manifest)
}

fn normalize_extensions(manifest: &mut FeatureManifest) {
    if let Some(language) = manifest.language.as_mut() {
        for extension in &mut language.extensions {
            if let Some(stripped) = extension.strip_prefix('.') {
                *extension = stripped.to_string();
            }
            extension.make_ascii_lowercase();
        }
    }
}

fn builtin_python() -> FeatureManifest {
    FeatureManifest {
        id: "python".to_string(),
        name: "Python".to_string(),
        version: "0.1.0".to_string(),
        description: "Tree-sitter grammar plus a language server. Completions use the Python interpreter you select.".to_string(),
        language: Some(LanguageContribution {
            id: "python".to_string(),
            extensions: vec!["py".to_string(), "pyi".to_string()],
            grammar: Some("python".to_string()),
        }),
        lsp: Some(ProcessSpec {
            command: "pylsp".to_string(),
            args: Vec::new(),
            root_markers: vec![
                "pyproject.toml".to_string(),
                "setup.py".to_string(),
                "setup.cfg".to_string(),
                "requirements.txt".to_string(),
                "Pipfile".to_string(),
                "poetry.lock".to_string(),
            ],
        }),
        linter: None,
    }
}

fn builtin_rust() -> FeatureManifest {
    FeatureManifest {
        id: "rust".to_string(),
        name: "Rust".to_string(),
        version: "0.1.0".to_string(),
        description: "Tree-sitter grammar plus rust-analyzer, when it is on PATH.".to_string(),
        language: Some(LanguageContribution {
            id: "rust".to_string(),
            extensions: vec!["rs".to_string()],
            grammar: Some("rust".to_string()),
        }),
        lsp: Some(ProcessSpec {
            command: "rust-analyzer".to_string(),
            args: Vec::new(),
            root_markers: vec!["Cargo.toml".to_string(), "rust-toolchain.toml".to_string()],
        }),
        linter: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_feature_overrides_the_server_and_keeps_the_grammar() {
        let mut host = FeatureHost::with_builtins();
        host.load_str(
            r#"
id = "rust"
name = "Rust"
description = "custom"

[language]
id = "rust"
extensions = ["rs"]

[lsp]
command = "my-analyzer"
"#,
            FeatureOrigin::Builtin,
        )
        .unwrap();
        let rust = host.get("rust").unwrap();
        assert_eq!(rust.manifest.lsp.as_ref().unwrap().command, "my-analyzer");
        assert_eq!(
            rust.manifest.language.as_ref().unwrap().grammar.as_deref(),
            Some("rust")
        );
    }

    #[test]
    fn extension_lookup_is_case_insensitive() {
        let host = FeatureHost::with_builtins();
        assert_eq!(
            host.feature_for_extension("RS").map(|f| f.manifest.id.as_str()),
            Some("rust")
        );
        assert_eq!(
            host.feature_for_extension("py").map(|feature| feature.manifest.id.as_str()),
            Some("python")
        );
        assert_eq!(
            host.get("python")
                .and_then(|feature| feature.manifest.language.as_ref())
                .and_then(|language| language.grammar.as_deref()),
            Some("python")
        );
    }

    #[test]
    fn project_root_walks_to_the_marker() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/quip-root-test");
        let nested = base.join("crate/src");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&nested).unwrap();
        fs::write(base.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let file = nested.join("main.rs");
        let root = find_project_root(&file, &["Cargo.toml".to_string()], None);
        assert_eq!(root, base);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn linter_json_lines_become_diagnostics() {
        let text = "fn main() {}\nlet x = 1;\n";
        let stdout = br#"{"line":2,"column":5,"end_line":2,"end_column":6,"severity":"warning","message":"unused"}
not json
"#;
        let diagnostics = parse_linter_stdout(stdout, text);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].start_line, 1);
        assert_eq!(diagnostics[0].start_utf16, 4);
        assert_eq!(diagnostics[0].severity, Severity::Warning);
        assert_eq!(diagnostics[0].message, "unused");
    }
}
