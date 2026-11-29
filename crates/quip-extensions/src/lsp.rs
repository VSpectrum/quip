//! Language server executable discovery.
//!
//! Quip resolves a feature's language server command without requiring it on
//! `PATH`:
//! 1. **Project local folder** (default `.lsp` inside the opened workspace
//!    folder, only when a folder is opened in Quip).
//! 2. **Global settings**: an optional per-language path override in Settings,
//!    followed by the global LSP directory (default
//!    `~/Library/Application Support/Quip/lsp`).
//! 3. **Active Python virtual environment** (when editing Python and the
//!    selected environment bundles the server, e.g. `.venv/bin/pylsp`).
//! 4. **System `PATH`** as the final fallback.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Default project-local LSP directory name (relative to an opened project folder).
pub const DEFAULT_LOCAL_LSP_DIR: &str = ".lsp";

/// Default global LSP directory used when no folder is open or no local binary exists.
pub const DEFAULT_GLOBAL_LSP_DIR: &str = "~/Library/Application Support/Quip/lsp";

/// Where a language server executable was resolved from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LspSource {
    /// Inside the opened project's local LSP folder (e.g. `<project>/.lsp`).
    LocalFolder,
    /// Explicit per-language path configured in Settings.
    SettingsOverride,
    /// Inside the global LSP directory configured in Settings.
    GlobalFolder,
    /// Bundled inside the active Python virtual environment (e.g. `.venv/bin/pylsp`).
    PythonEnv,
    /// `lsp.command` in `quip.toml` pointed directly to an executable path.
    ManifestPath,
    /// Found on the system `PATH` (final fallback).
    SystemPath,
}

impl LspSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::LocalFolder => "Local folder",
            Self::SettingsOverride => "Settings override",
            Self::GlobalFolder => "Global folder",
            Self::PythonEnv => "Python venv",
            Self::ManifestPath => "Feature manifest",
            Self::SystemPath => "PATH",
        }
    }
}

/// A resolved language server binary and where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLsp {
    pub executable: PathBuf,
    pub source: LspSource,
}

/// Inputs for [`resolve_lsp_command`].
pub struct LspResolveContext<'a> {
    /// Currently opened project folder (`None` when using Quip as a general text editor).
    pub project_folder: Option<&'a Path>,
    /// Project-local LSP directory name or path (checked only when `project_folder` is `Some`).
    pub local_lsp_dir: &'a str,
    /// Optional per-language executable or directory path configured in Settings.
    pub override_path: Option<&'a str>,
    /// Global LSP directory path configured in Settings.
    pub global_lsp_dir: &'a str,
    /// Optional server binary inside the selected Python virtual environment.
    pub bundled_venv_server: Option<&'a Path>,
    /// Optional override for `PATH` (`None` reads `std::env::var_os("PATH")`).
    pub path_env: Option<&'a OsStr>,
    /// Optional override for `HOME` (`None` reads `std::env::var_os("HOME")`).
    pub home_dir: Option<&'a Path>,
}

/// Expands leading `~` against `home_dir` (or `$HOME`), and joins relative paths onto `base_dir`
/// when provided. Returns `None` if `raw` is empty/whitespace or starts with `~` when no home
/// directory is available.
pub fn expand_user_path(raw: &str, base_dir: Option<&Path>, home_dir: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let home_owned;
    let home = match home_dir {
        Some(dir) => Some(dir),
        None => {
            home_owned = std::env::var_os("HOME").map(PathBuf::from);
            home_owned.as_deref()
        }
    };
    if trimmed == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return home.map(|dir| dir.join(rest));
    }
    let path = PathBuf::from(trimmed);
    if path.is_relative() {
        if let Some(base) = base_dir {
            return Some(base.join(path));
        }
    }
    Some(path)
}

/// Searches a local or global LSP directory `dir` for `command` (belonging to `feature_id`).
///
/// Checks direct binaries (`<dir>/<cmd>`), virtualenv/cargo layouts (`<dir>/bin/<cmd>`), and
/// per-language or per-server subdirectories (`<dir>/<feature_id>/[bin/]<cmd>` and
/// `<dir>/<cmd>/[bin/]<cmd>`).
pub fn find_server_in_dir(dir: &Path, feature_id: &str, command: &str) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let bin_name = command_base_name(command);
    if bin_name.is_empty() {
        return None;
    }
    let names = candidate_executable_names(bin_name);
    let bin_subdirs: &[&str] = if cfg!(windows) {
        &["Scripts", "bin"]
    } else {
        &["bin"]
    };

    // 1. <dir>/<cmd> and <dir>/bin/<cmd>
    if let Some(found) = check_root_and_bin(dir, &names, bin_subdirs) {
        return Some(found);
    }
    // 2. <dir>/<feature_id>/<cmd> and <dir>/<feature_id>/bin/<cmd>
    if !feature_id.is_empty() {
        if let Some(found) = check_root_and_bin(&dir.join(feature_id), &names, bin_subdirs) {
            return Some(found);
        }
    }
    // 3. <dir>/<bin_name>/<cmd> and <dir>/<bin_name>/bin/<cmd>
    if bin_name != feature_id {
        if let Some(found) = check_root_and_bin(&dir.join(bin_name), &names, bin_subdirs) {
            return Some(found);
        }
    }
    None
}

/// Resolves a language server executable following Quip's lookup priority:
/// 1. Local LSP folder inside `ctx.project_folder` (when a folder is open).
/// 2. Per-language override path in Settings (`ctx.override_path`).
/// 3. Global LSP folder in Settings (`ctx.global_lsp_dir`).
/// 4. Active Python virtual environment binary (`ctx.bundled_venv_server`).
/// 5. Explicit path in `command` (if `command` contains path separators).
/// 6. System `PATH` (final check).
pub fn resolve_lsp_command(
    feature_id: &str,
    command: &str,
    ctx: &LspResolveContext<'_>,
) -> Option<ResolvedLsp> {
    // 1. Project-local LSP directory (only when a project folder is opened in Quip).
    if let Some(folder) = ctx.project_folder {
        if let Some(local_dir) = expand_user_path(ctx.local_lsp_dir, Some(folder), ctx.home_dir) {
            if let Some(executable) = find_server_in_dir(&local_dir, feature_id, command) {
                return Some(ResolvedLsp {
                    executable,
                    source: LspSource::LocalFolder,
                });
            }
        }
    }

    let global_dir = expand_user_path(ctx.global_lsp_dir, None, ctx.home_dir);

    // 2. Per-language path override in Settings (executable file or directory).
    if let Some(raw_override) = ctx.override_path.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(candidate) = expand_user_path(raw_override, ctx.project_folder, ctx.home_dir) {
            if let Some(executable) = resolve_target(&candidate, feature_id, command) {
                return Some(ResolvedLsp {
                    executable,
                    source: LspSource::SettingsOverride,
                });
            }
        }
        // If no project folder is open (or a relative override wasn't inside the project folder),
        // also allow resolving a relative override against the global LSP directory.
        if let Some(global_base) = global_dir.as_deref() {
            if let Some(candidate) = expand_user_path(raw_override, Some(global_base), ctx.home_dir) {
                if let Some(executable) = resolve_target(&candidate, feature_id, command) {
                    return Some(ResolvedLsp {
                        executable,
                        source: LspSource::SettingsOverride,
                    });
                }
            }
        }
    }

    // 3. Global LSP directory in Settings.
    if let Some(global_dir) = global_dir.as_deref() {
        if let Some(executable) = find_server_in_dir(global_dir, feature_id, command) {
            return Some(ResolvedLsp {
                executable,
                source: LspSource::GlobalFolder,
            });
        }
    }

    // 4. Active Python virtual environment's bundled server (e.g. `.venv/bin/pylsp`).
    if let Some(bundled) = ctx.bundled_venv_server {
        if bundled.is_file() {
            return Some(ResolvedLsp {
                executable: bundled.to_path_buf(),
                source: LspSource::PythonEnv,
            });
        }
    }

    // 5. Explicit path written directly in a `quip.toml` manifest's `lsp.command`.
    if command.contains('/') || command.contains('\\') || command.starts_with('~') {
        if let Some(manifest_path) = expand_user_path(command, ctx.project_folder, ctx.home_dir) {
            if manifest_path.is_file() {
                return Some(ResolvedLsp {
                    executable: manifest_path,
                    source: LspSource::ManifestPath,
                });
            }
        }
        return None;
    }

    // 6. Final check: system `PATH`.
    let owned_path;
    let path_os = match ctx.path_env {
        Some(path) => path,
        None => {
            owned_path = std::env::var_os("PATH").unwrap_or_default();
            owned_path.as_os_str()
        }
    };
    let names = candidate_executable_names(command.trim());
    for dir in std::env::split_paths(path_os) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for name in &names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(ResolvedLsp {
                    executable: candidate,
                    source: LspSource::SystemPath,
                });
            }
        }
    }

    None
}

/// Formats a concise status message when a language server could not be found anywhere.
pub fn format_lsp_not_found(command: &str, project_folder_open: bool, local_lsp_dir: &str) -> String {
    let name = command_base_name(command);
    let local = local_lsp_dir.trim();
    if project_folder_open && !local.is_empty() {
        format!("{name} not found (checked {local}, global LSP, PATH)")
    } else {
        format!("{name} not found (checked global LSP, PATH)")
    }
}

fn resolve_target(target: &Path, feature_id: &str, command: &str) -> Option<PathBuf> {
    if target.is_file() {
        return Some(target.to_path_buf());
    }
    find_server_in_dir(target, feature_id, command)
}

fn check_root_and_bin(root: &Path, names: &[String], bin_subdirs: &[&str]) -> Option<PathBuf> {
    if !root.is_dir() {
        return None;
    }
    for name in names {
        let direct = root.join(name);
        if direct.is_file() {
            return Some(direct);
        }
    }
    for subdir in bin_subdirs {
        let bin_dir = root.join(subdir);
        if !bin_dir.is_dir() {
            continue;
        }
        for name in names {
            let nested = bin_dir.join(name);
            if nested.is_file() {
                return Some(nested);
            }
        }
    }
    None
}

fn command_base_name(command: &str) -> &str {
    let trimmed = command.trim();
    Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(trimmed)
}

fn candidate_executable_names(bin_name: &str) -> Vec<String> {
    if cfg!(windows) {
        let lower = bin_name.to_ascii_lowercase();
        if lower.ends_with(".exe") || lower.ends_with(".cmd") || lower.ends_with(".bat") {
            vec![bin_name.to_string()]
        } else {
            vec![
                format!("{bin_name}.exe"),
                format!("{bin_name}.cmd"),
                bin_name.to_string(),
            ]
        }
    } else {
        vec![bin_name.to_string()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, "#!/bin/sh\n").unwrap();
    }

    #[test]
    fn resolves_local_before_global_before_venv_before_path() {
        let sandbox =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/quip-lsp-resolve-test");
        let _ = fs::remove_dir_all(&sandbox);

        let home = sandbox.join("home");
        let project = sandbox.join("project");
        let global_dir = home.join("Library/Application Support/Quip/lsp");
        let override_bin = sandbox.join("custom/pylsp-override");
        let venv_bin = project.join(".venv/bin/pylsp");
        let path_dir = sandbox.join("system-bin");

        fs::create_dir_all(&project).unwrap();
        touch(&path_dir.join("pylsp"));
        touch(&venv_bin);
        touch(&global_dir.join("python/bin/pylsp"));
        touch(&override_bin);
        touch(&project.join(".lsp/bin/pylsp"));

        let path_env = OsString::from(path_dir.as_os_str());

        // 1. With project folder open and `.lsp/bin/pylsp` present -> LocalFolder wins.
        let ctx_all = LspResolveContext {
            project_folder: Some(&project),
            local_lsp_dir: DEFAULT_LOCAL_LSP_DIR,
            override_path: Some(override_bin.to_str().unwrap()),
            global_lsp_dir: DEFAULT_GLOBAL_LSP_DIR,
            bundled_venv_server: Some(&venv_bin),
            path_env: Some(&path_env),
            home_dir: Some(&home),
        };
        let resolved = resolve_lsp_command("python", "pylsp", &ctx_all).unwrap();
        assert_eq!(resolved.source, LspSource::LocalFolder);
        assert_eq!(resolved.executable, project.join(".lsp/bin/pylsp"));

        // 2. Without a project folder open (general text editor mode), `.lsp` is NOT used ->
        //    SettingsOverride wins, or GlobalFolder when no override is set.
        let ctx_no_folder_override = LspResolveContext {
            project_folder: None,
            ..ctx_all
        };
        let resolved = resolve_lsp_command("python", "pylsp", &ctx_no_folder_override).unwrap();
        assert_eq!(resolved.source, LspSource::SettingsOverride);
        assert_eq!(resolved.executable, override_bin);

        let ctx_no_folder_global = LspResolveContext {
            project_folder: None,
            override_path: None,
            ..ctx_all
        };
        let resolved = resolve_lsp_command("python", "pylsp", &ctx_no_folder_global).unwrap();
        assert_eq!(resolved.source, LspSource::GlobalFolder);
        assert_eq!(
            resolved.executable,
            global_dir.join("python/bin/pylsp")
        );

        // 3. When project folder IS open, if `.lsp` has no server, falls back to GlobalFolder ->
        //    then PythonEnv -> then SystemPath last.
        fs::remove_dir_all(project.join(".lsp")).unwrap();
        let ctx_open_global = LspResolveContext {
            override_path: None,
            ..ctx_all
        };
        let resolved = resolve_lsp_command("python", "pylsp", &ctx_open_global).unwrap();
        assert_eq!(resolved.source, LspSource::GlobalFolder);

        fs::remove_dir_all(&global_dir).unwrap();
        let resolved = resolve_lsp_command("python", "pylsp", &ctx_open_global).unwrap();
        assert_eq!(resolved.source, LspSource::PythonEnv);
        assert_eq!(resolved.executable, venv_bin);

        fs::remove_file(&venv_bin).unwrap();
        let resolved = resolve_lsp_command("python", "pylsp", &ctx_open_global).unwrap();
        assert_eq!(resolved.source, LspSource::SystemPath);
        assert_eq!(resolved.executable, path_dir.join("pylsp"));

        // 4. When removed from PATH too, returns None and formats clear status message.
        fs::remove_file(path_dir.join("pylsp")).unwrap();
        assert_eq!(resolve_lsp_command("python", "pylsp", &ctx_open_global), None);
        assert_eq!(
            format_lsp_not_found("pylsp", true, ".lsp"),
            "pylsp not found (checked .lsp, global LSP, PATH)"
        );
        assert_eq!(
            format_lsp_not_found("pylsp", false, ".lsp"),
            "pylsp not found (checked global LSP, PATH)"
        );

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn finds_direct_bin_and_nested_layouts_and_expands_tilde() {
        let sandbox =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/quip-lsp-layout-test");
        let _ = fs::remove_dir_all(&sandbox);
        let home = sandbox.join("home");
        touch(&home.join("my-lsp/rust-analyzer"));
        touch(&sandbox.join("dir-override/bin/pylsp"));

        let empty_path = OsString::new();
        let ctx = LspResolveContext {
            project_folder: None,
            local_lsp_dir: ".lsp",
            override_path: None,
            global_lsp_dir: "~/my-lsp",
            bundled_venv_server: None,
            path_env: Some(&empty_path),
            home_dir: Some(&home),
        };
        let rust = resolve_lsp_command("rust", "rust-analyzer", &ctx).unwrap();
        assert_eq!(rust.source, LspSource::GlobalFolder);
        assert_eq!(rust.executable, home.join("my-lsp/rust-analyzer"));

        // Pointing per-language override at a directory resolves `<dir>/bin/pylsp`.
        let dir_override = sandbox.join("dir-override");
        let ctx_dir_override = LspResolveContext {
            override_path: Some(dir_override.to_str().unwrap()),
            ..ctx
        };
        let py = resolve_lsp_command("python", "pylsp", &ctx_dir_override).unwrap();
        assert_eq!(py.source, LspSource::SettingsOverride);
        assert_eq!(py.executable, sandbox.join("dir-override/bin/pylsp"));

        let _ = fs::remove_dir_all(&sandbox);
    }
}
