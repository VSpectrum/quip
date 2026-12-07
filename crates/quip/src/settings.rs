//! User settings, their `settings.toml` file, and the Settings overlay (`⌘,`).
//!
//! Settings live in `~/Library/Application Support/Quip/settings.toml`, or in the file named by
//! the `QUIP_SETTINGS` environment variable.
//!
//! The overlay has four pages:
//! - **General**: word wrap, auto-closing braces/brackets/quotes, notebook dashed line separators
//!   + subtle rule color picker, and file tree preferences.
//! - **Appearance**: built-in Day & Night color profile presets, Day/Night quick toggle, and
//!   user-saved custom color profiles (`[[profiles]]`).
//! - **Language Servers**: local project LSP folder (`.lsp` by default), global LSP folder, and
//!   optional per-language server binary/folder overrides (`[lsp]`).
//! - **Keyboard Shortcuts**: searchable shortcut recorder with conflict warnings and defaults reset.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use egui::{
    Align, Align2, Color32, CornerRadius, Frame, Id, Layout, Margin, Pos2, Rect, RichText,
    ScrollArea, Sense, Shape, Stroke, TextEdit, Theme, Ui, Vec2,
};
use serde::{Deserialize, Serialize};

use crate::input::Command;
use crate::keymap::{self, Capture, Chord, Keymap, ACTIONS};
use crate::theme::{
    format_hex_color, parse_hex_color, BuiltinProfile, EditorColors, SavedColorProfile,
    BUILTIN_PROFILES,
};
use crate::SETTINGS_FILTER_ID;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Wrap long lines to the editor viewport width.
    pub word_wrap: bool,
    /// Automatically insert matching closing braces, brackets, parentheses, and quotes.
    pub auto_close_braces: bool,
    /// Draw subtle dashed horizontal notebook separators at logical newline boundaries.
    pub line_separators: bool,
    /// Custom color override for dashed line separators (`None` uses the active profile's default).
    pub line_separator_color: Option<Color32>,
    /// Active color profile ID (`"auto"`, built-in preset ID, or saved custom profile name).
    pub color_profile: String,
    /// Preferred Day profile used when toggling Day / Night.
    pub preferred_day_profile: String,
    /// Preferred Night profile used when toggling Day / Night.
    pub preferred_night_profile: String,
    /// User-saved custom color profiles.
    pub custom_profiles: Vec<SavedColorProfile>,
    /// Show the file tree when a folder is opened.
    pub tree_on_open_folder: bool,
    /// Expand the file tree to the active file when tabs change.
    pub reveal_active_file: bool,
    /// List dot-files in the file tree and in `Go to File`.
    pub show_hidden_files: bool,
    /// Project-local LSP directory (resolved relative to the opened project folder).
    pub local_lsp_dir: String,
    /// Global LSP directory used when no folder is open or when a server is absent locally.
    pub global_lsp_dir: String,
    /// Optional per-language LSP executable or directory overrides keyed by feature id.
    pub lsp_servers: BTreeMap<String, String>,
    pub keymap: Keymap,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            word_wrap: false,
            auto_close_braces: true,
            line_separators: false,
            line_separator_color: None,
            color_profile: BuiltinProfile::Auto.id().to_string(),
            preferred_day_profile: BuiltinProfile::ClassicDay.id().to_string(),
            preferred_night_profile: BuiltinProfile::TwilightNight.id().to_string(),
            custom_profiles: Vec::new(),
            tree_on_open_folder: true,
            reveal_active_file: true,
            show_hidden_files: false,
            local_lsp_dir: quip_extensions::DEFAULT_LOCAL_LSP_DIR.to_string(),
            global_lsp_dir: quip_extensions::DEFAULT_GLOBAL_LSP_DIR.to_string(),
            lsp_servers: BTreeMap::new(),
            keymap: Keymap::default(),
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct SettingsFile {
    #[serde(default)]
    general: GeneralFile,
    #[serde(default)]
    appearance: AppearanceFile,
    #[serde(default)]
    lsp: LspFile,
    #[serde(default)]
    profiles: Vec<SavedColorProfile>,
    #[serde(default)]
    shortcuts: BTreeMap<String, Vec<String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct GeneralFile {
    word_wrap: bool,
    auto_close_braces: bool,
    line_separators: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_separator_color: Option<String>,
    show_file_tree_on_open_folder: bool,
    reveal_active_file: bool,
    show_hidden_files: bool,
}

impl Default for GeneralFile {
    fn default() -> Self {
        let d = Settings::default();
        Self {
            word_wrap: d.word_wrap,
            auto_close_braces: d.auto_close_braces,
            line_separators: d.line_separators,
            line_separator_color: None,
            show_file_tree_on_open_folder: d.tree_on_open_folder,
            reveal_active_file: d.reveal_active_file,
            show_hidden_files: d.show_hidden_files,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct AppearanceFile {
    color_profile: String,
    preferred_day_profile: String,
    preferred_night_profile: String,
}

impl Default for AppearanceFile {
    fn default() -> Self {
        let d = Settings::default();
        Self {
            color_profile: d.color_profile,
            preferred_day_profile: d.preferred_day_profile,
            preferred_night_profile: d.preferred_night_profile,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct LspFile {
    local_dir: String,
    global_dir: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    servers: BTreeMap<String, String>,
}

impl Default for LspFile {
    fn default() -> Self {
        let d = Settings::default();
        Self {
            local_dir: d.local_lsp_dir,
            global_dir: d.global_lsp_dir,
            servers: BTreeMap::new(),
        }
    }
}

/// Where settings are read from and written to.
pub fn settings_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("QUIP_SETTINGS") {
        return Some(PathBuf::from(path));
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support/Quip/settings.toml"))
}

impl Settings {
    /// Resolves the active [`EditorColors`] for `system_theme`.
    pub fn resolve_colors(&self, system_theme: Theme) -> EditorColors {
        if let Some(builtin) = BuiltinProfile::from_id(&self.color_profile) {
            return builtin.colors(system_theme);
        }
        if let Some(saved) = self
            .custom_profiles
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(self.color_profile.trim()))
        {
            return saved.to_colors();
        }
        BuiltinProfile::Auto.colors(system_theme)
    }

    /// Returns the human-readable name of the active color profile.
    pub fn active_profile_label(&self) -> String {
        if let Some(builtin) = BuiltinProfile::from_id(&self.color_profile) {
            return builtin.label().to_string();
        }
        if let Some(saved) = self
            .custom_profiles
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(self.color_profile.trim()))
        {
            return saved.name.clone();
        }
        BuiltinProfile::Auto.label().to_string()
    }

    /// Returns the effective dashed notebook separator color.
    pub fn effective_separator_color(&self, colors: &EditorColors) -> Color32 {
        self.line_separator_color.unwrap_or(colors.line_separator)
    }

    /// Activates a profile by ID or saved name and updates the preferred Day or Night slot.
    pub fn select_profile(&mut self, profile_id: impl Into<String>, system_theme: Theme) {
        let id = profile_id.into();
        self.color_profile = id.clone();
        if !id.eq_ignore_ascii_case(BuiltinProfile::Auto.id()) {
            let dark = self.resolve_colors(system_theme).dark;
            if dark {
                self.preferred_night_profile = id;
            } else {
                self.preferred_day_profile = id;
            }
        }
    }

    /// Toggles between the preferred Day and Night profiles, returning the activated profile's label.
    pub fn toggle_day_night(&mut self, system_theme: Theme) -> String {
        let currently_dark = self.resolve_colors(system_theme).dark;
        let next = if currently_dark {
            let day = self.preferred_day_profile.clone();
            if self.profile_exists(&day) {
                day
            } else {
                BuiltinProfile::ClassicDay.id().to_string()
            }
        } else {
            let night = self.preferred_night_profile.clone();
            if self.profile_exists(&night) {
                night
            } else {
                BuiltinProfile::TwilightNight.id().to_string()
            }
        };
        self.color_profile = next;
        self.active_profile_label()
    }

    fn profile_exists(&self, id: &str) -> bool {
        BuiltinProfile::from_id(id).is_some()
            || self
                .custom_profiles
                .iter()
                .any(|p| p.name.eq_ignore_ascii_case(id.trim()))
    }

    /// Parses a settings file. Returns the settings and a message for each value it skipped.
    pub fn from_toml(text: &str) -> (Self, Vec<String>) {
        let file: SettingsFile = match toml::from_str(text) {
            Ok(file) => file,
            Err(err) => return (Self::default(), vec![format!("settings.toml: {}", err.message())]),
        };
        let mut warnings = Vec::new();
        let line_separator_color = match file.general.line_separator_color.as_deref() {
            Some(hex) => match parse_hex_color(hex) {
                Some(color) => Some(color),
                None => {
                    warnings.push(format!("settings.toml: invalid line_separator_color `{hex}`"));
                    None
                }
            },
            None => None,
        };
        let lsp_servers = file
            .lsp
            .servers
            .into_iter()
            .filter_map(|(id, path)| {
                let id = id.trim().to_string();
                let path = path.trim().to_string();
                (!id.is_empty() && !path.is_empty()).then_some((id, path))
            })
            .collect();
        let mut settings = Self {
            word_wrap: file.general.word_wrap,
            auto_close_braces: file.general.auto_close_braces,
            line_separators: file.general.line_separators,
            line_separator_color,
            color_profile: file.appearance.color_profile,
            preferred_day_profile: file.appearance.preferred_day_profile,
            preferred_night_profile: file.appearance.preferred_night_profile,
            custom_profiles: file.profiles,
            tree_on_open_folder: file.general.show_file_tree_on_open_folder,
            reveal_active_file: file.general.reveal_active_file,
            show_hidden_files: file.general.show_hidden_files,
            local_lsp_dir: file.lsp.local_dir,
            global_lsp_dir: file.lsp.global_dir,
            lsp_servers,
            keymap: Keymap::default(),
        };
        warnings.extend(
            settings
                .keymap
                .apply_overrides(&file.shortcuts)
                .into_iter()
                .map(|warning| format!("settings.toml: {warning}")),
        );
        (settings, warnings)
    }

    pub fn to_toml(&self) -> String {
        let servers = self
            .lsp_servers
            .iter()
            .filter_map(|(id, path)| {
                let id = id.trim();
                let path = path.trim();
                (!id.is_empty() && !path.is_empty()).then(|| (id.to_string(), path.to_string()))
            })
            .collect();
        let file = SettingsFile {
            general: GeneralFile {
                word_wrap: self.word_wrap,
                auto_close_braces: self.auto_close_braces,
                line_separators: self.line_separators,
                line_separator_color: self.line_separator_color.map(format_hex_color),
                show_file_tree_on_open_folder: self.tree_on_open_folder,
                reveal_active_file: self.reveal_active_file,
                show_hidden_files: self.show_hidden_files,
            },
            appearance: AppearanceFile {
                color_profile: self.color_profile.clone(),
                preferred_day_profile: self.preferred_day_profile.clone(),
                preferred_night_profile: self.preferred_night_profile.clone(),
            },
            lsp: LspFile {
                local_dir: self.local_lsp_dir.clone(),
                global_dir: self.global_lsp_dir.clone(),
                servers,
            },
            profiles: self.custom_profiles.clone(),
            shortcuts: self.keymap.overrides(),
        };
        let body = toml::to_string_pretty(&file).unwrap_or_default();
        format!(
            "# Quip settings. Edited by Settings (⌘,); hand edits are kept.\n\
             # [shortcuts] lists only bindings that differ from the defaults. An empty list unbinds.\n\n{body}"
        )
    }

    /// Loads settings from `path`. A missing file gives the defaults with no warnings.
    pub fn load(path: &Path) -> (Self, Vec<String>) {
        match fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (Self::default(), Vec::new()),
            Err(err) => (
                Self::default(),
                vec![format!("Could not read {}: {err}", path.display())],
            ),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("Could not create {}: {err}", parent.display()))?;
        }
        fs::write(path, self.to_toml())
            .map_err(|err| format!("Could not save {}: {err}", path.display()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPage {
    General,
    Appearance,
    LanguageServers,
    Shortcuts,
}

/// File/folder picker request initiated from the Language Servers settings page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LspBrowseRequest {
    LocalFolder,
    GlobalFolder,
    ServerExecutable { feature_id: String },
}

/// Live context passed into [`show`] for resolving language server status previews.
pub struct LspSettingsContext<'a> {
    pub host: &'a quip_extensions::FeatureHost,
    pub project_folder: Option<&'a Path>,
    pub python_interpreter: Option<&'a quip_extensions::PythonInterpreter>,
}

/// Result of rendering the Settings overlay for one frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct SettingsOutput {
    pub changed: bool,
    pub lsp_changed: bool,
}

#[derive(Clone, Debug)]
struct LspPreviewRow {
    feature_id: String,
    /// `(short_label, full_executable_path)` when resolved, or `None` when missing.
    summary: Option<(String, String)>,
}

/// The Settings overlay's view state.
#[derive(Clone, Debug)]
pub struct SettingsPanel {
    pub open: bool,
    pub page: SettingsPage,
    pub filter: String,
    pub new_profile_name: String,
    /// The command and chord slot being recorded. `None` slot appends a new chord.
    pub recording: Option<(Command, Option<usize>)>,
    pub pending_browse: Option<LspBrowseRequest>,
    message: Option<(String, bool)>,
    focus_filter: bool,
    lsp_preview_dirty: bool,
    lsp_previews: Vec<LspPreviewRow>,
}

impl Default for SettingsPanel {
    fn default() -> Self {
        Self {
            open: false,
            page: SettingsPage::General,
            filter: String::new(),
            new_profile_name: String::new(),
            recording: None,
            pending_browse: None,
            message: None,
            focus_filter: false,
            lsp_preview_dirty: true,
            lsp_previews: Vec::new(),
        }
    }
}

impl SettingsPanel {
    pub fn show_page(&mut self, page: SettingsPage) {
        self.open = true;
        self.page = page;
        self.recording = None;
        self.message = None;
        self.focus_filter = page == SettingsPage::Shortcuts;
        self.lsp_preview_dirty = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.recording = None;
        self.message = None;
    }

    pub fn invalidate_lsp_preview(&mut self) {
        self.lsp_preview_dirty = true;
    }

    /// Applies a recorded key. Returns `true` if the keymap changed.
    pub fn apply_capture(&mut self, settings: &mut Settings, capture: Capture) -> bool {
        let Some((command, slot)) = self.recording.take() else {
            return false;
        };
        let chord = match capture {
            Capture::Cancel => {
                self.message = None;
                return false;
            }
            Capture::Chord(chord) => chord,
        };
        if let Err(err) = chord.validate() {
            self.message = Some((err, true));
            return false;
        }
        let previous = settings.keymap.assign(command, slot, chord);
        let label = keymap::action(command).label;
        let mut message = format!("{} is now {label}", chord.label());
        if let Some(previous) = previous {
            message.push_str(&format!(", removed from {}", keymap::action(previous).label));
        }
        if let Some(builtin) = keymap::builtin_conflict(&chord) {
            message.push_str(&format!(". It replaces the built-in {builtin} key"));
        }
        self.message = Some((message, false));
        true
    }
}

/// Draws the Settings overlay.
pub fn show(
    ui: &mut Ui,
    panel: &mut SettingsPanel,
    settings: &mut Settings,
    path: Option<&Path>,
    lsp_ctx: &LspSettingsContext<'_>,
    colors: &EditorColors,
) -> SettingsOutput {
    if !panel.open {
        return SettingsOutput::default();
    }
    let mut output = SettingsOutput::default();
    let mut close = false;
    let size = Vec2::new(720.0, 500.0);
    egui::Area::new(Id::unique("quip-settings-panel"))
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            Frame::NONE
                .fill(colors.editor_bg)
                .stroke(Stroke::new(1.0, colors.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(0))
                .show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.set_max_size(size);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        nav(ui, panel, colors, size.y);
                        let (rule, _) =
                            ui.allocate_exact_size(Vec2::new(1.0, size.y), Sense::hover());
                        ui.painter().rect_filled(rule, 0.0, colors.border);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                            Frame::NONE
                                .inner_margin(Margin::symmetric(18, 14))
                                .show(ui, |ui| {
                                    ui.set_width(size.x - 160.0 - 1.0 - 36.0);
                                    ui.set_max_height(size.y - 28.0);
                                    ui.horizontal(|ui| {
                                        let title = match panel.page {
                                            SettingsPage::General => "General",
                                            SettingsPage::Appearance => "Appearance & Color Profiles",
                                            SettingsPage::LanguageServers => "Language Servers",
                                            SettingsPage::Shortcuts => "Keyboard Shortcuts",
                                        };
                                        ui.label(RichText::new(title).size(16.0).color(colors.text));
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            let response = ui.add(
                                                egui::Button::new(
                                                    RichText::new("×").size(16.0).color(colors.muted),
                                                )
                                                .frame(false),
                                            );
                                            if response.on_hover_text("Close (Esc)").clicked() {
                                                close = true;
                                            }
                                        });
                                    });
                                    ui.add_space(8.0);
                                    match panel.page {
                                        SettingsPage::General => {
                                            output.changed |= general_page(ui, settings, path, colors);
                                        }
                                        SettingsPage::Appearance => {
                                            output.changed |=
                                                appearance_page(ui, panel, settings, colors);
                                        }
                                        SettingsPage::LanguageServers => {
                                            let lsp_changed = language_servers_page(
                                                ui, panel, settings, lsp_ctx, colors,
                                            );
                                            output.changed |= lsp_changed;
                                            output.lsp_changed |= lsp_changed;
                                        }
                                        SettingsPage::Shortcuts => {
                                            output.changed |=
                                                shortcuts_page(ui, panel, settings, colors);
                                        }
                                    }
                                });
                        });
                    });
                });
        });
    if close {
        panel.close();
    }
    output
}

fn nav(ui: &mut Ui, panel: &mut SettingsPanel, colors: &EditorColors, height: f32) {
    Frame::NONE
        .fill(colors.chrome)
        .corner_radius(CornerRadius {
            nw: 8,
            sw: 8,
            ne: 0,
            se: 0,
        })
        .inner_margin(Margin::symmetric(8, 14))
        .show(ui, |ui| {
            ui.set_width(144.0);
            ui.set_height(height - 28.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new("Settings").size(11.5).color(colors.muted));
                ui.add_space(6.0);
                for (page, label) in [
                    (SettingsPage::General, "General"),
                    (SettingsPage::Appearance, "Appearance"),
                    (SettingsPage::LanguageServers, "Language Servers"),
                    (SettingsPage::Shortcuts, "Keyboard Shortcuts"),
                ] {
                    let selected = panel.page == page;
                    let (rect, response) =
                        ui.allocate_exact_size(Vec2::new(144.0, 26.0), Sense::click());
                    if selected || response.hovered() {
                        ui.painter().rect_filled(
                            rect,
                            4.0,
                            if selected {
                                colors.selection
                            } else {
                                colors.hover
                            },
                        );
                    }
                    ui.painter().text(
                        rect.left_center() + Vec2::new(8.0, 0.0),
                        Align2::LEFT_CENTER,
                        label,
                        egui::FontId::proportional(13.0),
                        colors.text,
                    );
                    if response.clicked() && !selected {
                        panel.show_page(page);
                    }
                }
            });
        });
}

fn general_page(
    ui: &mut Ui,
    settings: &mut Settings,
    path: Option<&Path>,
    colors: &EditorColors,
) -> bool {
    let mut changed = false;
    ScrollArea::vertical()
        .id_salt("quip-settings-general-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            section(ui, "Editor", colors);
            changed |= ui
                .checkbox(&mut settings.word_wrap, "Word wrap")
                .on_hover_text("Wrap long lines at the right edge of the editor")
                .changed();
            changed |= ui
                .checkbox(
                    &mut settings.auto_close_braces,
                    "Auto-close braces, brackets, and quotes",
                )
                .on_hover_text(
                    "Automatically insert matching closing {}, [], (), \"\", '', and `` pairs, overtype closers, and wrap selections",
                )
                .changed();
            changed |= ui
                .checkbox(
                    &mut settings.line_separators,
                    "Notebook dashed line separators",
                )
                .on_hover_text(
                    "Draws a subtle dashed horizontal separator at each newline (never between soft-wrapped rows)",
                )
                .changed();

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Separator color:").size(12.5).color(colors.text));
                let mut sep_color = settings.effective_separator_color(colors);
                if ui.color_edit_button_srgba(&mut sep_color).changed() {
                    settings.line_separator_color = Some(sep_color);
                    changed = true;
                }
                for (name, preset) in [
                    ("Soft Mist", Color32::from_rgb(0xE8, 0xEB, 0xF0)),
                    ("Warm Paper", Color32::from_rgb(0xE5, 0xDE, 0xCE)),
                    ("Faint Sky", Color32::from_rgb(0xDB, 0xE6, 0xF2)),
                    ("Muted Slate", Color32::from_rgb(0x28, 0x30, 0x3D)),
                ] {
                    if swatch_pill(ui, name, preset, colors) {
                        settings.line_separator_color = Some(preset);
                        changed = true;
                    }
                }
                if settings.line_separator_color.is_some()
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new("Theme Default").size(11.5).color(colors.muted),
                            )
                            .frame(false),
                        )
                        .clicked()
                {
                    settings.line_separator_color = None;
                    changed = true;
                }
            });

            ui.add_space(4.0);
            notebook_preview(ui, settings.effective_separator_color(colors), colors);

            ui.add_space(14.0);
            section(ui, "File Tree", colors);
            changed |= ui
                .checkbox(
                    &mut settings.tree_on_open_folder,
                    "Show the file tree when a folder is opened",
                )
                .changed();
            changed |= ui
                .checkbox(
                    &mut settings.reveal_active_file,
                    "Reveal the active file in the file tree",
                )
                .changed();
            changed |= ui
                .checkbox(&mut settings.show_hidden_files, "Show hidden files (dot-files)")
                .changed();
            ui.add_space(2.0);
            ui.label(
                RichText::new(
                    "Open a folder with ⌘⇧O, or run `quip <folder>`. ⌘B shows and hides the tree.",
                )
                .size(11.5)
                .color(colors.muted),
            );

            ui.add_space(14.0);
            section(ui, "Settings File", colors);
            let location = path
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "Not saved (no home folder)".to_string());
            ui.add(
                egui::Label::new(
                    RichText::new(location)
                        .size(11.5)
                        .monospace()
                        .color(colors.muted),
                )
                .selectable(true),
            );
        });
    changed
}

fn swatch_pill(ui: &mut Ui, label: &str, swatch: Color32, colors: &EditorColors) -> bool {
    let width = label.chars().count() as f32 * 6.2 + 24.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 20.0), Sense::click());
    let bg = if response.hovered() {
        colors.hover
    } else {
        colors.chrome
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(4),
        bg,
        Stroke::new(1.0, colors.border),
        egui::StrokeKind::Inside,
    );
    let dot_center = Pos2::new(rect.left() + 9.0, rect.center().y);
    ui.painter().circle(
        dot_center,
        4.2,
        swatch,
        Stroke::new(1.0, colors.border),
    );
    ui.painter().text(
        Pos2::new(rect.left() + 17.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(11.0),
        colors.text,
    );
    response.clicked()
}

fn notebook_preview(ui: &mut Ui, sep_color: Color32, colors: &EditorColors) {
    let w = ui.available_width();
    let h = 58.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    ui.painter().rect(
        rect,
        CornerRadius::same(5),
        colors.editor_bg,
        Stroke::new(1.0, colors.border),
        egui::StrokeKind::Inside,
    );
    let font = egui::FontId::monospace(11.5);
    ui.painter().text(
        Pos2::new(rect.left() + 10.0, rect.top() + 10.0),
        Align2::LEFT_CENTER,
        "1   let message = \"soft-wrapped continuation stays unseparated",
        font.clone(),
        colors.text,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 36.0, rect.top() + 25.0),
        Align2::LEFT_CENTER,
        "until an actual newline\";",
        font.clone(),
        colors.string,
    );
    let mut dashes = Vec::new();
    Shape::dashed_line_many(
        &[
            Pos2::new(rect.left() + 32.0, rect.top() + 36.0),
            Pos2::new(rect.right() - 8.0, rect.top() + 36.0),
        ],
        Stroke::new(1.0, sep_color),
        4.5,
        4.5,
        &mut dashes,
    );
    ui.painter().extend(dashes);
    ui.painter().text(
        Pos2::new(rect.left() + 10.0, rect.top() + 47.0),
        Align2::LEFT_CENTER,
        "2   println!(\"{message}\");",
        font,
        colors.text,
    );
}

fn appearance_page(
    ui: &mut Ui,
    panel: &mut SettingsPanel,
    settings: &mut Settings,
    colors: &EditorColors,
) -> bool {
    let mut changed = false;
    let sys_theme = ui.ctx().theme();

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Active: {}", settings.active_profile_label()))
                .size(12.5)
                .strong()
                .color(colors.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Toggle Day / Night").clicked() {
                let label = settings.toggle_day_night(sys_theme);
                panel.message = Some((format!("Switched to {label}"), false));
                changed = true;
            }
        });
    });
    if let Some((msg, err)) = &panel.message {
        ui.label(
            RichText::new(msg)
                .size(11.5)
                .color(if *err { colors.error } else { colors.muted }),
        );
    }
    ui.add_space(4.0);

    ScrollArea::vertical()
        .id_salt("quip-settings-appearance-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            section(ui, "Built-in Day & Night Presets", colors);
            for &preset in BUILTIN_PROFILES {
                let selected = BuiltinProfile::from_id(&settings.color_profile) == Some(preset);
                let sample = preset.colors(sys_theme);
                if profile_row(
                    ui,
                    preset.label(),
                    preset.category(),
                    &sample,
                    selected,
                    false,
                    colors,
                )
                .0
                {
                    settings.select_profile(preset.id(), sys_theme);
                    panel.message = None;
                    changed = true;
                }
            }

            ui.add_space(12.0);
            section(ui, "Saved Custom Profiles", colors);
            let mut delete_idx: Option<usize> = None;
            let mut select_name: Option<String> = None;
            if settings.custom_profiles.is_empty() {
                ui.label(
                    RichText::new("No saved custom profiles yet. Save one below to customize every color.")
                        .size(11.5)
                        .color(colors.muted),
                );
            } else {
                for (idx, saved) in settings.custom_profiles.iter().enumerate() {
                    let selected = settings
                        .color_profile
                        .trim()
                        .eq_ignore_ascii_case(&saved.name);
                    let sample = saved.to_colors();
                    let kind = if saved.dark { "Saved · Night" } else { "Saved · Day" };
                    let (clicked, deleted) =
                        profile_row(ui, &saved.name, kind, &sample, selected, true, colors);
                    if deleted {
                        delete_idx = Some(idx);
                    } else if clicked {
                        select_name = Some(saved.name.clone());
                    }
                }
            }
            if let Some(name) = select_name {
                settings.select_profile(name, sys_theme);
                panel.message = None;
                changed = true;
            }
            if let Some(idx) = delete_idx {
                let removed = settings.custom_profiles.remove(idx);
                if settings
                    .color_profile
                    .trim()
                    .eq_ignore_ascii_case(&removed.name)
                {
                    settings.color_profile = BuiltinProfile::Auto.id().to_string();
                }
                panel.message = Some((format!("Deleted profile `{}`", removed.name), false));
                changed = true;
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::singleline(&mut panel.new_profile_name)
                        .hint_text("New profile name (e.g. Soft Dusk)")
                        .desired_width(240.0),
                );
                if ui.button("Save Current as Profile").clicked() {
                    let trimmed = panel.new_profile_name.trim().to_string();
                    if trimmed.is_empty() {
                        panel.message = Some(("Enter a name for the profile first".to_string(), true));
                    } else if BuiltinProfile::from_id(&trimmed).is_some() {
                        panel.message = Some((
                            format!("`{trimmed}` is reserved by a built-in preset"),
                            true,
                        ));
                    } else {
                        let base = settings.resolve_colors(sys_theme);
                        let mut saved = SavedColorProfile::from_colors(&trimmed, &base);
                        if let Some(sep) = settings.line_separator_color {
                            saved.line_separator = format_hex_color(sep);
                        }
                        if let Some(existing) = settings
                            .custom_profiles
                            .iter_mut()
                            .find(|p| p.name.eq_ignore_ascii_case(&trimmed))
                        {
                            *existing = saved;
                        } else {
                            settings.custom_profiles.push(saved);
                        }
                        settings.select_profile(trimmed.clone(), sys_theme);
                        panel.new_profile_name.clear();
                        panel.message = Some((format!("Saved profile `{trimmed}`"), false));
                        changed = true;
                    }
                }
            });

            if let Some(saved) = settings
                .custom_profiles
                .iter_mut()
                .find(|p| p.name.eq_ignore_ascii_case(settings.color_profile.trim()))
            {
                ui.add_space(12.0);
                section(ui, &format!("Customize `{}`", saved.name), colors);
                changed |= ui
                    .checkbox(&mut saved.dark, "Dark window & sidebar chrome")
                    .changed();
                ui.add_space(4.0);
                egui::Grid::new("quip-custom-profile-colors")
                    .num_columns(4)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        changed |= hex_color_cell(ui, "Editor Bg", &mut saved.editor_bg, colors);
                        changed |= hex_color_cell(ui, "Sidebar", &mut saved.chrome, colors);
                        ui.end_row();
                        changed |= hex_color_cell(ui, "Text", &mut saved.text, colors);
                        changed |= hex_color_cell(ui, "Muted / Gutter", &mut saved.muted, colors);
                        ui.end_row();
                        changed |= hex_color_cell(ui, "Border", &mut saved.border, colors);
                        changed |= hex_color_cell(ui, "Selection", &mut saved.selection, colors);
                        ui.end_row();
                        changed |=
                            hex_color_cell(ui, "Active Line", &mut saved.line_highlight, colors);
                        changed |=
                            hex_color_cell(ui, "Line Separator", &mut saved.line_separator, colors);
                        ui.end_row();
                        changed |= hex_color_cell(ui, "Keywords", &mut saved.keyword, colors);
                        changed |= hex_color_cell(ui, "Strings", &mut saved.string, colors);
                        ui.end_row();
                        changed |= hex_color_cell(ui, "Comments", &mut saved.comment, colors);
                        changed |= hex_color_cell(ui, "Functions", &mut saved.function, colors);
                        ui.end_row();
                        changed |= hex_color_cell(ui, "Types", &mut saved.type_name, colors);
                        changed |= hex_color_cell(ui, "Numbers", &mut saved.number, colors);
                        ui.end_row();
                    });
            }
        });

    changed
}

fn profile_row(
    ui: &mut Ui,
    name: &str,
    category: &str,
    sample: &EditorColors,
    selected: bool,
    deletable: bool,
    colors: &EditorColors,
) -> (bool, bool) {
    let w = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, 26.0), Sense::click());
    if selected || response.hovered() {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(4),
            if selected {
                colors.selection
            } else {
                colors.hover
            },
        );
    }

    // 4-color mini swatch preview (bg, text, keyword, string).
    let swatch_colors = [sample.editor_bg, sample.text, sample.keyword, sample.string];
    for (i, &sw) in swatch_colors.iter().enumerate() {
        let cx = rect.left() + 12.0 + i as f32 * 11.0;
        ui.painter().circle(
            Pos2::new(cx, rect.center().y),
            4.2,
            sw,
            Stroke::new(1.0, colors.border),
        );
    }

    ui.painter().text(
        Pos2::new(rect.left() + 60.0, rect.center().y),
        Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(13.0),
        colors.text,
    );

    let mut deleted = false;
    let right_pad = if deletable { 28.0 } else { 8.0 };
    ui.painter().text(
        Pos2::new(rect.right() - right_pad, rect.center().y),
        Align2::RIGHT_CENTER,
        category,
        egui::FontId::proportional(11.5),
        colors.muted,
    );

    if deletable {
        let del_rect = Rect::from_center_size(
            Pos2::new(rect.right() - 12.0, rect.center().y),
            Vec2::new(18.0, 18.0),
        );
        let del_resp = ui
            .interact(del_rect, Id::unique(("del-prof", name)), Sense::click())
            .on_hover_text("Delete saved profile");
        let del_fg = if del_resp.hovered() {
            colors.error
        } else {
            colors.muted
        };
        ui.painter().text(
            del_rect.center(),
            Align2::CENTER_CENTER,
            "×",
            egui::FontId::proportional(13.0),
            del_fg,
        );
        if del_resp.clicked() {
            deleted = true;
        }
    }

    (response.clicked() && !deleted, deleted)
}

fn hex_color_cell(ui: &mut Ui, label: &str, hex: &mut String, colors: &EditorColors) -> bool {
    let mut color = parse_hex_color(hex).unwrap_or(Color32::GRAY);
    ui.label(RichText::new(label).size(12.0).color(colors.text));
    if ui.color_edit_button_srgba(&mut color).changed() {
        *hex = format_hex_color(color);
        return true;
    }
    false
}

fn section(ui: &mut Ui, title: &str, colors: &EditorColors) {
    ui.label(RichText::new(title).size(12.0).strong().color(colors.text));
    ui.add_space(2.0);
}

fn language_servers_page(
    ui: &mut Ui,
    panel: &mut SettingsPanel,
    settings: &mut Settings,
    lsp_ctx: &LspSettingsContext<'_>,
    colors: &EditorColors,
) -> bool {
    let mut changed = false;

    Frame::NONE
        .fill(colors.chrome)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (mode_title, order_text) = match lsp_ctx.project_folder {
                Some(folder) => {
                    let name = folder
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| folder.display().to_string());
                    (
                        format!("Project folder open: {name}"),
                        "Lookup order: 1. Project local folder → 2. Server override / Global folder → 3. Python venv → 4. PATH (last)",
                    )
                }
                None => (
                    "General text editor mode (no project folder open)".to_string(),
                    "Lookup order: 1. Server override / Global folder → 2. Python venv → 3. PATH (last)",
                ),
            };
            ui.label(RichText::new(mode_title).size(12.0).strong().color(colors.text));
            ui.label(RichText::new(order_text).size(11.0).color(colors.muted));
        });

    ui.add_space(6.0);

    ScrollArea::vertical()
        .id_salt("quip-settings-lsp-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            section(ui, "Project Local LSP Folder", colors);
            ui.horizontal(|ui| {
                let edit = ui.add(
                    TextEdit::singleline(&mut settings.local_lsp_dir)
                        .id_salt("quip-lsp-local-dir")
                        .hint_text(quip_extensions::DEFAULT_LOCAL_LSP_DIR)
                        .font(egui::FontId::monospace(12.0))
                        .desired_width(340.0),
                );
                if edit.changed() {
                    changed = true;
                }
                if ui
                    .button("Browse…")
                    .on_hover_text("Choose the project-local LSP directory")
                    .clicked()
                {
                    panel.pending_browse = Some(LspBrowseRequest::LocalFolder);
                }
                if settings.local_lsp_dir != quip_extensions::DEFAULT_LOCAL_LSP_DIR
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new("Default").size(11.5).color(colors.muted),
                            )
                            .frame(false),
                        )
                        .on_hover_text("Reset to `.lsp`")
                        .clicked()
                {
                    settings.local_lsp_dir = quip_extensions::DEFAULT_LOCAL_LSP_DIR.to_string();
                    changed = true;
                }
            });
            ui.label(
                RichText::new(
                    "Checked first when a folder is opened (relative to the project root, e.g. .lsp/pylsp or .lsp/bin/pylsp).",
                )
                .size(11.0)
                .color(colors.muted),
            );

            ui.add_space(10.0);
            section(ui, "Global LSP Folder", colors);
            ui.horizontal(|ui| {
                let edit = ui.add(
                    TextEdit::singleline(&mut settings.global_lsp_dir)
                        .id_salt("quip-lsp-global-dir")
                        .hint_text(quip_extensions::DEFAULT_GLOBAL_LSP_DIR)
                        .font(egui::FontId::monospace(12.0))
                        .desired_width(340.0),
                );
                if edit.changed() {
                    changed = true;
                }
                if ui
                    .button("Browse…")
                    .on_hover_text("Choose the global LSP directory")
                    .clicked()
                {
                    panel.pending_browse = Some(LspBrowseRequest::GlobalFolder);
                }
                if settings.global_lsp_dir != quip_extensions::DEFAULT_GLOBAL_LSP_DIR
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new("Default").size(11.5).color(colors.muted),
                            )
                            .frame(false),
                        )
                        .on_hover_text("Reset to the default global LSP folder")
                        .clicked()
                {
                    settings.global_lsp_dir = quip_extensions::DEFAULT_GLOBAL_LSP_DIR.to_string();
                    changed = true;
                }
            });
            ui.label(
                RichText::new(
                    "Used when no folder is open, or when a server is not found in the project's local LSP folder.",
                )
                .size(11.0)
                .color(colors.muted),
            );

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Language Server Paths")
                        .size(12.0)
                        .strong()
                        .color(colors.text),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Refresh").size(11.5).color(colors.muted),
                            )
                            .frame(false),
                        )
                        .on_hover_text("Re-scan language server locations on disk")
                        .clicked()
                    {
                        panel.lsp_preview_dirty = true;
                    }
                });
            });
            ui.add_space(2.0);

            if changed || panel.lsp_preview_dirty {
                refresh_lsp_previews(panel, settings, lsp_ctx);
            }

            let mut overrides_changed = false;
            for feature in lsp_ctx.host.features() {
                let Some(lsp) = feature.manifest.lsp.as_ref() else {
                    continue;
                };
                let feature_id = &feature.manifest.id;
                let preview = panel
                    .lsp_previews
                    .iter()
                    .find(|row| row.feature_id == *feature_id)
                    .and_then(|row| row.summary.as_ref());

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&feature.manifest.name)
                            .size(12.5)
                            .strong()
                            .color(colors.text),
                    );
                    ui.label(
                        RichText::new(&lsp.command)
                            .size(11.5)
                            .monospace()
                            .color(colors.muted),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        match preview {
                            Some((short, full)) => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(short).size(11.0).color(colors.muted),
                                    )
                                    .sense(Sense::hover()),
                                )
                                .on_hover_text(full);
                            }
                            None => {
                                ui.label(
                                    RichText::new("Not found").size(11.0).color(colors.warning),
                                );
                            }
                        }
                    });
                });

                ui.horizontal(|ui| {
                    let mut override_val = settings
                        .lsp_servers
                        .get(feature_id)
                        .cloned()
                        .unwrap_or_default();
                    let edit = ui.add(
                        TextEdit::singleline(&mut override_val)
                            .id_salt(("quip-lsp-override", feature_id.as_str()))
                            .hint_text(format!(
                                "Optional path to {} executable or folder",
                                lsp.command
                            ))
                            .font(egui::FontId::monospace(12.0))
                            .desired_width(340.0),
                    );
                    if edit.changed() {
                        if override_val.is_empty() {
                            settings.lsp_servers.remove(feature_id);
                        } else {
                            settings.lsp_servers.insert(feature_id.clone(), override_val.clone());
                        }
                        overrides_changed = true;
                    }
                    if ui
                        .button("Browse…")
                        .on_hover_text(format!("Choose {} executable", lsp.command))
                        .clicked()
                    {
                        panel.pending_browse = Some(LspBrowseRequest::ServerExecutable {
                            feature_id: feature_id.clone(),
                        });
                    }
                    if !override_val.is_empty()
                        && ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Clear").size(11.5).color(colors.muted),
                                )
                                .frame(false),
                            )
                            .on_hover_text("Remove custom path override")
                            .clicked()
                    {
                        settings.lsp_servers.remove(feature_id);
                        overrides_changed = true;
                    }
                });
                ui.add_space(6.0);
            }

            if overrides_changed {
                changed = true;
                panel.lsp_preview_dirty = true;
                refresh_lsp_previews(panel, settings, lsp_ctx);
            }
        });

    changed
}

fn refresh_lsp_previews(
    panel: &mut SettingsPanel,
    settings: &Settings,
    lsp_ctx: &LspSettingsContext<'_>,
) {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path_env = std::env::var_os("PATH");
    let mut rows = Vec::new();
    for feature in lsp_ctx.host.features() {
        let Some(lsp) = feature.manifest.lsp.as_ref() else {
            continue;
        };
        let feature_id = &feature.manifest.id;
        let bundled = if feature_id == "python" {
            lsp_ctx
                .python_interpreter
                .and_then(|interp| interp.bundled_server(&lsp.command))
        } else {
            None
        };
        let resolve_ctx = quip_extensions::LspResolveContext {
            project_folder: lsp_ctx.project_folder,
            local_lsp_dir: &settings.local_lsp_dir,
            override_path: settings.lsp_servers.get(feature_id).map(String::as_str),
            global_lsp_dir: &settings.global_lsp_dir,
            bundled_venv_server: bundled.as_deref(),
            path_env: path_env.as_deref(),
            home_dir: home.as_deref(),
        };
        let summary =
            quip_extensions::resolve_lsp_command(feature_id, &lsp.command, &resolve_ctx).map(
                |resolved| {
                    let full = resolved.executable.display().to_string();
                    let pretty = abbreviate_path(&resolved.executable, lsp_ctx.project_folder, home.as_deref());
                    let short = format!("{} · {}", resolved.source.label(), tail_truncate(&pretty, 34));
                    (short, full)
                },
            );
        rows.push(LspPreviewRow {
            feature_id: feature_id.clone(),
            summary,
        });
    }
    panel.lsp_previews = rows;
    panel.lsp_preview_dirty = false;
}

pub fn abbreviate_path(path: &Path, project_folder: Option<&Path>, home: Option<&Path>) -> String {
    if let Some(folder) = project_folder {
        if let Ok(rel) = path.strip_prefix(folder) {
            if !rel.as_os_str().is_empty() {
                return rel.display().to_string();
            }
        }
    }
    if let Some(home) = home {
        if let Ok(rel) = path.strip_prefix(home) {
            if rel.as_os_str().is_empty() {
                return "~".to_string();
            }
            return format!("~/{}", rel.display());
        }
    }
    path.display().to_string()
}

fn tail_truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let tail: String = text.chars().skip(count - max_chars.saturating_sub(1)).collect();
    format!("…{tail}")
}

fn shortcuts_page(
    ui: &mut Ui,
    panel: &mut SettingsPanel,
    settings: &mut Settings,
    colors: &EditorColors,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let response = ui.add(
            TextEdit::singleline(&mut panel.filter)
                .id(Id::unique(SETTINGS_FILTER_ID))
                .hint_text("Search commands or keys")
                .desired_width(300.0),
        );
        if panel.focus_filter {
            response.request_focus();
            panel.focus_filter = false;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let any_custom = ACTIONS
                .iter()
                .any(|action| !settings.keymap.is_default(action.command));
            if ui
                .add_enabled(any_custom, egui::Button::new("Reset All"))
                .clicked()
            {
                settings.keymap = Keymap::default();
                panel.recording = None;
                panel.message = Some((
                    "All shortcuts restored to the defaults".to_string(),
                    false,
                ));
                changed = true;
            }
        });
    });
    ui.add_space(4.0);
    let (hint, error) = match (&panel.recording, &panel.message) {
        (Some((command, _)), _) => (
            format!(
                "Press the new shortcut for {}. Esc cancels.",
                keymap::action(*command).label
            ),
            false,
        ),
        (None, Some((message, error))) => (message.clone(), *error),
        (None, None) => (
            "Click a shortcut to change it, or + to add another.".to_string(),
            false,
        ),
    };
    ui.label(
        RichText::new(hint)
            .size(11.5)
            .color(if error { colors.error } else { colors.muted }),
    );
    ui.add_space(6.0);

    let needle = panel.filter.trim().to_lowercase();
    ScrollArea::vertical()
        .id_salt("quip-settings-shortcuts-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for action in ACTIONS.iter().filter(|action| action.listed) {
                let chords: Vec<Chord> = settings.keymap.chords(action.command).to_vec();
                if !needle.is_empty() {
                    let label_hit =
                        quip_project::fuzzy::score_lower(action.label, &needle).is_some();
                    let chord_hit = chords
                        .iter()
                        .any(|chord| chord.label().to_lowercase().contains(&needle));
                    if !label_hit && !chord_hit {
                        continue;
                    }
                }
                ui.horizontal(|ui| {
                    ui.set_min_height(28.0);
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(235.0, 24.0), Sense::hover());
                    ui.painter().text(
                        rect.left_center(),
                        Align2::LEFT_CENTER,
                        action.label,
                        egui::FontId::proportional(13.0),
                        colors.text,
                    );
                    for (slot, chord) in chords.iter().enumerate() {
                        let recording = panel.recording == Some((action.command, Some(slot)));
                        let builtin = keymap::builtin_conflict(chord);
                        let text = if recording {
                            "Press keys…".to_string()
                        } else {
                            chord.label()
                        };
                        let color = if builtin.is_some() {
                            colors.warning
                        } else {
                            colors.text
                        };
                        let mut button =
                            egui::Button::new(RichText::new(text).size(12.5).color(color));
                        if recording {
                            button = button.fill(colors.selection);
                        }
                        let response = ui.add(button);
                        let response = match builtin {
                            Some(builtin) => response.on_hover_text(format!(
                                "Click to change. Replaces the built-in {builtin} key."
                            )),
                            None => response.on_hover_text("Click to change"),
                        };
                        if response.clicked() {
                            panel.recording = Some((action.command, Some(slot)));
                            panel.message = None;
                        }
                        let remove = ui
                            .add(
                                egui::Button::new(
                                    RichText::new("×").size(12.0).color(colors.muted),
                                )
                                .frame(false),
                            )
                            .on_hover_text("Remove this shortcut");
                        if remove.clicked() {
                            settings.keymap.remove(action.command, slot);
                            panel.recording = None;
                            panel.message = Some((
                                format!("Removed {} from {}", chord.label(), action.label),
                                false,
                            ));
                            changed = true;
                        }
                    }
                    let adding = panel.recording == Some((action.command, None));
                    let add_label = if adding { "Press keys…" } else { "+" };
                    let mut add =
                        egui::Button::new(RichText::new(add_label).size(12.5).color(colors.muted));
                    if adding {
                        add = add.fill(colors.selection);
                    }
                    if ui.add(add).on_hover_text("Add a shortcut").clicked() {
                        panel.recording = Some((action.command, None));
                        panel.message = None;
                    }
                    if !settings.keymap.is_default(action.command) {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let reset = ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Reset").size(11.5).color(colors.muted),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text("Restore the default shortcut");
                            if reset.clicked() {
                                settings.keymap.reset(action.command);
                                panel.recording = None;
                                panel.message =
                                    Some((format!("{} restored", action.label), false));
                                changed = true;
                            }
                        });
                    }
                });
            }
        });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Key;

    #[test]
    fn defaults_round_trip_and_store_no_shortcut_overrides() {
        let settings = Settings::default();
        assert!(settings.auto_close_braces);
        let text = settings.to_toml();
        assert!(text.contains("show_file_tree_on_open_folder = true"));
        assert!(text.contains("word_wrap = false"));
        assert!(text.contains("auto_close_braces = true"));
        assert!(text.contains("line_separators = false"));
        assert!(text.contains("local_dir = \".lsp\""));
        assert!(text.contains("global_dir = \"~/Library/Application Support/Quip/lsp\""));
        assert!(!text.contains("[lsp.servers]"));
        assert!(!text.contains("next_tab"));
        let (parsed, warnings) = Settings::from_toml(&text);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(parsed, settings);
    }

    #[test]
    fn lsp_directories_and_server_overrides_round_trip() {
        let mut settings = Settings::default();
        settings.local_lsp_dir = ".tools/lsp".to_string();
        settings.global_lsp_dir = "~/custom-lsps".to_string();
        settings
            .lsp_servers
            .insert("python".to_string(), "~/venvs/pylsp/bin/pylsp".to_string());
        settings.lsp_servers.insert("empty_ignored".to_string(), "   ".to_string());

        let text = settings.to_toml();
        assert!(text.contains("[lsp]"));
        assert!(text.contains("[lsp.servers]"));
        assert!(text.contains("python = \"~/venvs/pylsp/bin/pylsp\""));
        assert!(!text.contains("empty_ignored"));

        let (loaded, warnings) = Settings::from_toml(&text);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(loaded.local_lsp_dir, ".tools/lsp");
        assert_eq!(loaded.global_lsp_dir, "~/custom-lsps");
        assert_eq!(
            loaded.lsp_servers.get("python").map(String::as_str),
            Some("~/venvs/pylsp/bin/pylsp")
        );
        assert!(!loaded.lsp_servers.contains_key("empty_ignored"));
    }

    #[test]
    fn custom_settings_and_saved_profiles_round_trip_through_disk() {
        let mut settings = Settings::default();
        settings.word_wrap = true;
        settings.auto_close_braces = false;
        settings.line_separators = true;
        settings.line_separator_color = Some(Color32::from_rgb(0xE0, 0xE4, 0xEC));
        settings.show_hidden_files = true;
        settings.reveal_active_file = false;
        let custom = SavedColorProfile::from_colors("My Dusk", &EditorColors::midnight_ocean());
        settings.custom_profiles.push(custom);
        settings.select_profile("My Dusk", Theme::Dark);
        settings
            .keymap
            .assign(Command::NextTab, Some(0), Chord::parse("ctrl+Tab").unwrap());
        settings.keymap.remove(Command::NewWindow, 0);

        let path = std::env::temp_dir()
            .join(format!("quip-settings-test-{}/settings.toml", std::process::id()));
        settings.save(&path).unwrap();
        let (loaded, warnings) = Settings::load(&path);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(loaded, settings);
        assert_eq!(
            loaded.resolve_colors(Theme::Light).editor_bg,
            EditorColors::midnight_ocean().editor_bg
        );

        // Day / Night toggling switches between preferred Day ("classic") and Night ("My Dusk").
        let mut toggled = loaded;
        assert_eq!(toggled.toggle_day_night(Theme::Dark), "Classic Day");
        assert!(!toggled.resolve_colors(Theme::Dark).dark);
        assert_eq!(toggled.toggle_day_night(Theme::Light), "My Dusk");
        assert!(toggled.resolve_colors(Theme::Light).dark);

        fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn bad_entries_are_reported_and_skipped() {
        let text = "[general]\nshow_hidden_files = true\nline_separator_color = \"not-hex\"\n\n[shortcuts]\nnext_tab = [\"alt+L\", \"hyper+K\", \"K\"]\nnot_a_command = [\"cmd+K\"]\n";
        let (settings, warnings) = Settings::from_toml(text);
        assert!(settings.show_hidden_files);
        assert!(settings.auto_close_braces);
        assert_eq!(settings.line_separator_color, None);
        assert_eq!(
            settings.keymap.chords(Command::NextTab),
            &[Chord::parse("alt+L").unwrap()]
        );
        assert_eq!(warnings.len(), 4, "{warnings:?}");

        let (fallback, warnings) = Settings::from_toml("this is = = not toml");
        assert_eq!(fallback, Settings::default());
        assert_eq!(warnings.len(), 1);
        assert_eq!(
            Settings::load(Path::new("/definitely/missing/settings.toml")),
            (Settings::default(), Vec::new())
        );
    }

    #[test]
    fn recording_assigns_validates_and_cancels() {
        let mut settings = Settings::default();
        let mut panel = SettingsPanel::default();

        panel.recording = Some((Command::CloseFolder, None));
        assert!(panel.apply_capture(&mut settings, Capture::Chord(Chord::parse("alt+D").unwrap())));
        assert_eq!(
            settings.keymap.chords(Command::CloseFolder),
            &[Chord::parse("alt+D").unwrap()]
        );
        assert_eq!(
            settings.keymap.chords(Command::NextTab),
            &[Chord::parse("alt+cmd+ArrowRight").unwrap()]
        );
        assert!(panel.recording.is_none());

        panel.recording = Some((Command::CloseFolder, Some(0)));
        assert!(!panel.apply_capture(&mut settings, Capture::Chord(Chord::new(0, Key::K))));
        assert_eq!(
            settings.keymap.chords(Command::CloseFolder),
            &[Chord::parse("alt+D").unwrap()]
        );

        panel.recording = Some((Command::CloseFolder, Some(0)));
        assert!(!panel.apply_capture(&mut settings, Capture::Cancel));
        assert!(panel.recording.is_none());
    }
}
