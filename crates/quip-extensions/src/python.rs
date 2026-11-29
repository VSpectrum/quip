//! Python interpreters for language servers.
//!
//! Quip looks beside a project for virtual environments (`.venv`, `venv`,
//! `.env`, `env`, and folders of them such as `.venvs` and `.envs`) and for
//! `python3` on `PATH`. The editor keeps the one you pick and hands that
//! executable to the language server.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

const DIRECT_ENVS: &[&str] = &[".venv", "venv", ".env", "env", ".virtualenv", "virtualenv"];
const ENV_COLLECTIONS: &[&str] = &[".venvs", "venvs", ".envs", "envs"];
const WALK_LIMIT: usize = 8;
const COLLECTION_LIMIT: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonInterpreter {
    /// Short name shown in the status bar, such as `.venv` or `services/api/.venv`.
    pub label: String,
    /// The `python` executable completions should resolve against.
    pub python: PathBuf,
    /// Virtual environment root, when this interpreter lives in one.
    pub environment: Option<PathBuf>,
}

impl PythonInterpreter {
    /// Environment variables that point a language server at this interpreter.
    pub fn process_env(&self) -> Vec<(String, String)> {
        let Some(root) = &self.environment else {
            return Vec::new();
        };
        let bin = root.join(if cfg!(windows) { "Scripts" } else { "bin" });
        let mut paths = vec![bin];
        if let Ok(existing) = std::env::var("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let mut env = vec![("VIRTUAL_ENV".to_string(), root.display().to_string())];
        if let Ok(path) = std::env::join_paths(&paths) {
            env.push(("PATH".to_string(), path.to_string_lossy().into_owned()));
        }
        env
    }

    /// Returns the path to `command` inside this virtual environment, when installed there.
    pub fn bundled_server(&self, command: &str) -> Option<PathBuf> {
        let root = self.environment.as_ref()?;
        let bin_name = Path::new(command)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(command);
        let bundled = root
            .join(if cfg!(windows) { "Scripts" } else { "bin" })
            .join(bin_name);
        bundled.is_file().then_some(bundled)
    }

    /// Prefer the copy of `command` installed inside the virtual environment.
    pub fn server_command(&self, command: &str, args: &[String]) -> (String, Vec<String>) {
        if let Some(bundled) = self.bundled_server(command) {
            return (bundled.to_string_lossy().into_owned(), args.to_vec());
        }
        (command.to_string(), args.to_vec())
    }
}

/// Build an interpreter from a python executable the user pointed at.
pub fn interpreter_from_executable(path: &Path) -> PythonInterpreter {
    let environment = path.parent().and_then(|bin| {
        let name = bin.file_name()?.to_str()?;
        if name != "bin" && name != "Scripts" {
            return None;
        }
        let root = bin.parent()?;
        root.join("pyvenv.cfg").is_file().then(|| root.to_path_buf())
    });
    let label = environment
        .as_ref()
        .and_then(|root| root.file_name().map(|name| name.to_string_lossy().into_owned()))
        .or_else(|| path.file_name().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "python".to_string());
    PythonInterpreter {
        label,
        python: path.to_path_buf(),
        environment,
    }
}

/// Settings a Python language server can read from `initialize` or
/// `workspace/configuration`. `pylsp` uses the Jedi environment; Pyright-style
/// servers use `python.pythonPath`.
pub fn language_server_settings(interpreter: &PythonInterpreter) -> Value {
    let python = interpreter.python.display().to_string();
    let mut python_section = json!({
        "pythonPath": python,
        "defaultInterpreterPath": python,
    });
    if let Some(root) = &interpreter.environment {
        if let (Some(parent), Some(name)) = (root.parent(), root.file_name()) {
            python_section["venvPath"] = json!(parent.display().to_string());
            python_section["venv"] = json!(name.to_string_lossy());
        }
    }
    json!({
        "pylsp": {
            "plugins": {
                "jedi": { "environment": python },
                "jedi_completion": {
                    "enabled": true,
                    "include_params": false,
                    "resolve_at_most": 5
                },
                "jedi_definition": {
                    "enabled": true,
                    "follow_imports": true,
                    "follow_builtin_imports": true,
                    "follow_builtin_definitions": true
                },
                "jedi_hover": { "enabled": true },
                "jedi_signature_help": { "enabled": true },
                "preload": { "enabled": true }
            }
        },
        "python": python_section,
    })
}

/// Search `starts` and a few parent directories for virtual environments, then
/// add `python3` and `python` from `path_env`.
///
/// `path_env` is the `PATH` string to search. `None` uses the process `PATH`
/// and a few well-known macOS locations.
pub fn discover_pythons(starts: &[PathBuf], label_root: &Path, path_env: Option<&str>) -> Vec<PythonInterpreter> {
    let mut found = Vec::new();
    let mut seen_python = HashSet::new();
    let mut seen_dir = HashSet::new();
    for dir in walk_starts(starts) {
        if !seen_dir.insert(dir.clone()) {
            continue;
        }
        scan_directory(&dir, label_root, &mut found, &mut seen_python);
    }
    for python in system_pythons(path_env) {
        push_unique(
            &mut found,
            &mut seen_python,
            PythonInterpreter {
                label: python
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "python".to_string()),
                python,
                environment: None,
            },
        );
    }
    found.sort_by(|left, right| {
        rank(left)
            .cmp(&rank(right))
            .then(left.label.cmp(&right.label))
            .then(left.python.cmp(&right.python))
    });
    found
}

fn walk_starts(starts: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for start in starts {
        let mut dir = if start.is_dir() {
            start.clone()
        } else {
            start.parent().map(Path::to_path_buf).unwrap_or_else(|| start.clone())
        };
        for _ in 0..WALK_LIMIT {
            dirs.push(dir.clone());
            if !dir.pop() {
                break;
            }
        }
    }
    dirs
}

fn scan_directory(dir: &Path, label_root: &Path, found: &mut Vec<PythonInterpreter>, seen: &mut HashSet<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    for name in DIRECT_ENVS {
        consider(&dir.join(name), label_root, found, seen);
    }
    for name in ENV_COLLECTIONS {
        let collection = dir.join(name);
        if !collection.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&collection) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok).take(COLLECTION_LIMIT) {
            let path = entry.path();
            if path.is_dir() {
                consider(&path, label_root, found, seen);
            }
        }
    }
}

fn consider(dir: &Path, label_root: &Path, found: &mut Vec<PythonInterpreter>, seen: &mut HashSet<PathBuf>) {
    let Some(python) = python_binary(dir) else {
        return;
    };
    push_unique(
        found,
        seen,
        PythonInterpreter {
            label: label_for(dir, label_root),
            python,
            environment: Some(dir.to_path_buf()),
        },
    );
}

fn python_binary(dir: &Path) -> Option<PathBuf> {
    if !dir.join("pyvenv.cfg").is_file() {
        return None;
    }
    for relative in ["bin/python3", "bin/python", "Scripts/python.exe", "Scripts/python3.exe"] {
        let path = dir.join(relative);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn label_for(env_dir: &Path, label_root: &Path) -> String {
    if let Ok(relative) = env_dir.strip_prefix(label_root) {
        if !relative.as_os_str().is_empty() {
            return relative.display().to_string();
        }
    }
    match (env_dir.file_name(), env_dir.parent().and_then(Path::file_name)) {
        (Some(name), Some(parent)) => format!("{}/{}", parent.to_string_lossy(), name.to_string_lossy()),
        (Some(name), None) => name.to_string_lossy().into_owned(),
        _ => env_dir.display().to_string(),
    }
}

fn system_pythons(path_env: Option<&str>) -> Vec<PathBuf> {
    let owned;
    let path_env = if let Some(path_env) = path_env {
        path_env
    } else {
        owned = std::env::var("PATH").unwrap_or_default();
        owned.as_str()
    };
    let mut found = Vec::new();
    for dir in std::env::split_paths(path_env) {
        for name in ["python3", "python"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                found.push(candidate);
            }
        }
    }
    if path_env_is_process(path_env) {
        for extra in ["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"] {
            let candidate = PathBuf::from(extra);
            if candidate.is_file() {
                found.push(candidate);
            }
        }
    }
    found
}

fn path_env_is_process(path_env: &str) -> bool {
    std::env::var("PATH").ok().as_deref() == Some(path_env)
}

fn push_unique(found: &mut Vec<PythonInterpreter>, seen: &mut HashSet<PathBuf>, item: PythonInterpreter) {
    let identity = item.python.canonicalize().unwrap_or_else(|_| item.python.clone());
    if seen.insert(identity) {
        found.push(item);
    }
}

fn rank(item: &PythonInterpreter) -> u8 {
    if item.environment.is_none() {
        return if item.label.starts_with("python3") { 6 } else { 7 };
    }
    match item.label.rsplit(['/', '\\']).next().unwrap_or(item.label.as_str()) {
        ".venv" => 0,
        "venv" => 1,
        ".env" => 2,
        "env" => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, "").unwrap();
    }

    #[test]
    fn discovery_finds_venvs_and_ignores_dotenv_files() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/quip-python-test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        touch(&root.join(".venv/pyvenv.cfg"));
        touch(&root.join(".venv/bin/python3"));
        touch(&root.join(".venv/bin/pylsp"));
        fs::write(root.join(".env"), "TOKEN=1\n").unwrap();
        fs::create_dir_all(root.join("env")).unwrap();
        touch(&root.join(".venvs/tools/pyvenv.cfg"));
        touch(&root.join(".venvs/tools/bin/python"));
        touch(&root.join(".envs/older/pyvenv.cfg"));
        touch(&root.join(".envs/older/bin/python3"));
        let bin = root.join("path-bin");
        fs::create_dir_all(&bin).unwrap();
        touch(&bin.join("python3"));

        let found = discover_pythons(&[root.clone()], &root, Some(bin.to_str().unwrap()));
        let labels: Vec<_> = found.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, vec![".venv", ".envs/older", ".venvs/tools", "python3"]);
        assert!(found.iter().all(|item| item.label != ".env"));
        assert!(found.iter().all(|item| item.label != "env"));

        let venv = found.iter().find(|item| item.label == ".venv").unwrap();
        let (command, _) = venv.server_command("pylsp", &[]);
        assert!(command.ends_with(".venv/bin/pylsp"));
        let env = venv.process_env();
        assert_eq!(env[0].0, "VIRTUAL_ENV");
        assert!(env[0].1.ends_with(".venv"));
        assert_eq!(env[1].0, "PATH");
        assert!(env[1].1.contains(".venv/bin"));

        let settings = language_server_settings(venv);
        assert_eq!(
            settings["pylsp"]["plugins"]["jedi"]["environment"],
            venv.python.display().to_string()
        );
        assert_eq!(settings["python"]["venv"], ".venv");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_picked_binary_inside_a_venv_keeps_the_environment() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/quip-python-pick");
        let _ = fs::remove_dir_all(&root);
        let python = root.join(".venv/bin/python");
        touch(&python);
        touch(&root.join(".venv/pyvenv.cfg"));
        let picked = interpreter_from_executable(&python);
        assert_eq!(picked.label, ".venv");
        assert_eq!(picked.environment.unwrap(), root.join(".venv"));
        let loose = interpreter_from_executable(Path::new("/usr/bin/python3"));
        assert_eq!(loose.label, "python3");
        assert!(loose.environment.is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
