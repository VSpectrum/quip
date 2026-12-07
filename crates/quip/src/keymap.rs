//! Remappable keyboard shortcuts.
//!
//! - [`Chord`]: a key plus modifiers, for example `⌥⌘→`. Settings store it as `alt+cmd+ArrowRight`.
//! - [`ACTIONS`]: every command, with its stable settings id, label, and default chords.
//! - [`Keymap`]: the active bindings. A command can have several chords, and a chord belongs to
//!   at most one command.
//! - [`dispatch`] and [`capture`]: read this frame's key events, and consume the matched key and
//!   any text it typed (`⌥A` would otherwise type `å`).
//!
//! Text editing keys stay fixed: `⌘A`, `⌘Z`, `⌘⇧Z`, caret movement, and `⌃Space`. Binding one of
//! them to a command is allowed, and the settings panel warns that the command takes priority.

use std::collections::BTreeMap;

use egui::{Event, Key, Modifiers};

use crate::input::Command;

const CMD: u8 = 1;
const SHIFT: u8 = 2;
const ALT: u8 = 4;
const CTRL: u8 = 8;

/// A key with modifiers. `cmd` is the platform command key (`⌘` on the Mac).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub cmd: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: Key,
}

impl Chord {
    pub const fn new(mods: u8, key: Key) -> Self {
        Self {
            cmd: mods & CMD != 0,
            ctrl: mods & CTRL != 0,
            alt: mods & ALT != 0,
            shift: mods & SHIFT != 0,
            key,
        }
    }

    pub fn from_modifiers(modifiers: Modifiers, key: Key) -> Self {
        Self {
            cmd: modifiers.command,
            // On the Mac `command` is ⌘ and `ctrl` is ⌃. Elsewhere `command` is Ctrl itself.
            ctrl: modifiers.ctrl && (modifiers.mac_cmd || !modifiers.command),
            alt: modifiers.alt,
            shift: modifiers.shift,
            key,
        }
    }

    pub fn has_modifier(&self) -> bool {
        self.cmd || self.ctrl || self.alt
    }

    /// The Mac-style label, with modifiers in Apple's order: `⌃⌥⇧⌘`.
    pub fn label(&self) -> String {
        let mut out = String::new();
        if self.ctrl {
            out.push('⌃');
        }
        if self.alt {
            out.push('⌥');
        }
        if self.shift {
            out.push('⇧');
        }
        if self.cmd {
            out.push('⌘');
        }
        out.push_str(key_label(self.key));
        out
    }

    /// The settings-file form, for example `alt+cmd+ArrowRight`.
    pub fn to_config(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("ctrl");
        }
        if self.alt {
            parts.push("alt");
        }
        if self.shift {
            parts.push("shift");
        }
        if self.cmd {
            parts.push("cmd");
        }
        let key = key_config_name(self.key);
        let mut out = parts.join("+");
        if !out.is_empty() {
            out.push('+');
        }
        out.push_str(&key);
        out
    }

    /// Parses `cmd+shift+P`, `option+D`, `alt+cmd+ArrowLeft`, and similar. Modifier names are
    /// case-insensitive. `+` and `,` are accepted as key names.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("empty shortcut".to_string());
        }
        let (mods, key) = match text.rsplit_once('+') {
            Some((mods, "")) => (mods.strip_suffix('+').unwrap_or(mods), "+"),
            Some((mods, key)) => (mods, key),
            None => ("", text),
        };
        let mut chord = Chord::new(0, Key::A);
        for part in mods.split('+').filter(|part| !part.is_empty()) {
            match part.to_ascii_lowercase().as_str() {
                "cmd" | "command" | "super" | "meta" => chord.cmd = true,
                "ctrl" | "control" => chord.ctrl = true,
                "alt" | "option" | "opt" => chord.alt = true,
                "shift" => chord.shift = true,
                other => return Err(format!("unknown modifier `{other}` in `{text}`")),
            }
        }
        chord.key = parse_key(key).ok_or_else(|| format!("unknown key `{key}` in `{text}`"))?;
        Ok(chord)
    }

    /// Rejects chords that can't work as shortcuts.
    pub fn validate(&self) -> Result<(), String> {
        if is_modifier_key(self.key) {
            return Err("press a key together with the modifier".to_string());
        }
        let function_key = matches!(
            self.key,
            Key::F1 | Key::F2 | Key::F3 | Key::F4 | Key::F5 | Key::F6 | Key::F7 | Key::F8 | Key::F9
                | Key::F10 | Key::F11 | Key::F12 | Key::F13 | Key::F14 | Key::F15 | Key::F16
                | Key::F17 | Key::F18 | Key::F19 | Key::F20
        );
        if !self.has_modifier() && !function_key {
            return Err(format!("{} needs ⌘, ⌃, or ⌥ so it doesn't block typing", self.label()));
        }
        if self.cmd && !self.ctrl && !self.alt && !self.shift && matches!(self.key, Key::C | Key::X | Key::V | Key::Q | Key::H | Key::M) {
            return Err(format!("{} is reserved by macOS", self.label()));
        }
        Ok(())
    }
}

/// A command that can be bound to keys.
pub struct Action {
    pub command: Command,
    /// Stable id used in `settings.toml`.
    pub id: &'static str,
    pub label: &'static str,
    /// Listed in the command palette and the shortcut editor.
    pub listed: bool,
    pub defaults: &'static [Chord],
}

const fn chord(mods: u8, key: Key) -> Chord {
    Chord::new(mods, key)
}

/// Every bindable command, in the order the command palette and the settings panel show them.
pub const ACTIONS: &[Action] = &[
    Action { command: Command::GoToFile, id: "go_to_file", label: "Go to File", listed: true, defaults: &[chord(CMD, Key::P)] },
    Action { command: Command::GoToLine, id: "go_to_line", label: "Go to Line…", listed: true, defaults: &[chord(CTRL, Key::G)] },
    Action { command: Command::GoToDefinition, id: "go_to_definition", label: "Go to Definition", listed: true, defaults: &[chord(0, Key::F12)] },
    Action { command: Command::ShowHover, id: "show_documentation", label: "Show Documentation", listed: true, defaults: &[] },
    Action { command: Command::CommandPalette, id: "command_palette", label: "Command Palette", listed: true, defaults: &[chord(CMD | SHIFT, Key::P)] },
    Action { command: Command::NewTab, id: "new_tab", label: "New Tab", listed: true, defaults: &[chord(CMD, Key::T)] },
    Action { command: Command::NewWindow, id: "new_window", label: "New Window", listed: true, defaults: &[chord(CMD, Key::N)] },
    Action { command: Command::OpenFile, id: "open_file", label: "Open File…", listed: true, defaults: &[chord(CMD, Key::O)] },
    Action { command: Command::OpenFolder, id: "open_folder", label: "Open Folder…", listed: true, defaults: &[chord(CMD | SHIFT, Key::O)] },
    Action { command: Command::CloseFolder, id: "close_folder", label: "Close Folder", listed: true, defaults: &[] },
    Action { command: Command::Save, id: "save", label: "Save", listed: true, defaults: &[chord(CMD, Key::S)] },
    Action { command: Command::SaveAs, id: "save_as", label: "Save As…", listed: true, defaults: &[chord(CMD | SHIFT, Key::S)] },
    Action { command: Command::CloseTab, id: "close_tab", label: "Close Tab", listed: true, defaults: &[chord(CMD, Key::W)] },
    Action { command: Command::PrevTab, id: "previous_tab", label: "Previous Tab", listed: true, defaults: &[chord(ALT, Key::A), chord(ALT | CMD, Key::ArrowLeft)] },
    Action { command: Command::NextTab, id: "next_tab", label: "Next Tab", listed: true, defaults: &[chord(ALT, Key::D), chord(ALT | CMD, Key::ArrowRight)] },
    Action { command: Command::Find, id: "find", label: "Find", listed: true, defaults: &[chord(CMD, Key::F)] },
    Action { command: Command::FindNext, id: "find_next", label: "Find Next", listed: true, defaults: &[chord(CMD, Key::G)] },
    Action { command: Command::FindPrev, id: "find_previous", label: "Find Previous", listed: true, defaults: &[chord(CMD | SHIFT, Key::G)] },
    Action { command: Command::ToggleWordWrap, id: "toggle_word_wrap", label: "Toggle Word Wrap", listed: true, defaults: &[chord(ALT, Key::Z)] },
    Action { command: Command::ToggleAutoCloseBraces, id: "toggle_auto_close_braces", label: "Toggle Auto-Closing Braces", listed: true, defaults: &[] },
    Action { command: Command::ToggleLineSeparators, id: "toggle_line_separators", label: "Toggle Notebook Line Separators", listed: true, defaults: &[] },
    Action { command: Command::SelectColorProfile, id: "select_color_profile", label: "Select Color Profile…", listed: true, defaults: &[] },
    Action { command: Command::ToggleDayNight, id: "toggle_day_night", label: "Toggle Day / Night Color Profile", listed: true, defaults: &[] },
    Action { command: Command::ToggleSidebar, id: "toggle_file_tree", label: "Toggle File Tree", listed: true, defaults: &[chord(CMD, Key::B)] },
    Action { command: Command::RevealInTree, id: "reveal_in_file_tree", label: "Reveal Active File in File Tree", listed: true, defaults: &[] },
    Action { command: Command::RefreshTree, id: "refresh_file_tree", label: "Refresh File Tree", listed: true, defaults: &[] },
    Action { command: Command::CollapseTree, id: "collapse_file_tree", label: "Collapse Folders in File Tree", listed: true, defaults: &[] },
    Action { command: Command::ToggleSyntax, id: "toggle_syntax_tree", label: "Toggle Syntax Tree", listed: true, defaults: &[chord(CMD | SHIFT, Key::A)] },
    Action { command: Command::OpenSettings, id: "open_settings", label: "Settings", listed: true, defaults: &[chord(CMD, Key::Comma)] },
    Action { command: Command::OpenAppearance, id: "open_appearance", label: "Color Profiles & Appearance", listed: true, defaults: &[] },
    Action { command: Command::OpenLanguageServers, id: "open_language_servers", label: "Language Servers", listed: true, defaults: &[] },
    Action { command: Command::KeyboardShortcuts, id: "keyboard_shortcuts", label: "Keyboard Shortcuts", listed: true, defaults: &[] },
    Action { command: Command::ReloadFeatures, id: "reload_features", label: "Reload Features", listed: true, defaults: &[] },
    Action { command: Command::RestartLanguageServer, id: "restart_language_server", label: "Restart Language Server", listed: true, defaults: &[] },
    Action { command: Command::SelectPython, id: "select_python", label: "Select Python Interpreter", listed: true, defaults: &[] },
    Action { command: Command::ShowFeatures, id: "show_features", label: "Show Loaded Features", listed: true, defaults: &[] },
    Action { command: Command::PickPython, id: "pick_python", label: "Choose Python Executable…", listed: false, defaults: &[] },
];

pub fn action(command: Command) -> &'static Action {
    ACTIONS
        .iter()
        .find(|action| action.command == command)
        .expect("every command has an action entry")
}

fn action_index(command: Command) -> usize {
    ACTIONS
        .iter()
        .position(|action| action.command == command)
        .expect("every command has an action entry")
}

/// The active bindings, stored in [`ACTIONS`] order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keymap {
    bindings: Vec<Vec<Chord>>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self {
            bindings: ACTIONS.iter().map(|action| action.defaults.to_vec()).collect(),
        }
    }
}

impl Keymap {
    pub fn chords(&self, command: Command) -> &[Chord] {
        &self.bindings[action_index(command)]
    }

    /// The label of the first chord, or an empty string if the command is unbound.
    pub fn label(&self, command: Command) -> String {
        self.chords(command).first().map(Chord::label).unwrap_or_default()
    }

    pub fn is_default(&self, command: Command) -> bool {
        let index = action_index(command);
        self.bindings[index] == ACTIONS[index].defaults
    }

    pub fn owner(&self, chord: &Chord) -> Option<Command> {
        self.bindings
            .iter()
            .position(|chords| chords.contains(chord))
            .map(|index| ACTIONS[index].command)
    }

    /// Binds `chord` to `command`, replacing the chord at `slot` or appending if `slot` is `None`.
    /// The chord is removed from any other command. Returns that command.
    pub fn assign(&mut self, command: Command, slot: Option<usize>, chord: Chord) -> Option<Command> {
        let previous = self.owner(&chord).filter(|owner| *owner != command);
        for chords in &mut self.bindings {
            chords.retain(|existing| *existing != chord);
        }
        let chords = &mut self.bindings[action_index(command)];
        match slot {
            Some(slot) if slot < chords.len() => chords[slot] = chord,
            _ => chords.push(chord),
        }
        previous
    }

    pub fn remove(&mut self, command: Command, slot: usize) {
        let chords = &mut self.bindings[action_index(command)];
        if slot < chords.len() {
            chords.remove(slot);
        }
    }

    /// Restores the default chords for `command`. Other commands that held them lose them.
    pub fn reset(&mut self, command: Command) {
        let index = action_index(command);
        let defaults = ACTIONS[index].defaults;
        for (other, chords) in self.bindings.iter_mut().enumerate() {
            if other != index {
                chords.retain(|chord| !defaults.contains(chord));
            }
        }
        self.bindings[index] = defaults.to_vec();
    }

    /// Finds the command for a key event. Logical keys win over physical keys, so a Dvorak
    /// `⌘W` never triggers whatever sits on the QWERTY `W` position.
    pub fn lookup(&self, modifiers: Modifiers, key: Key, physical: Option<Key>) -> Option<Command> {
        if is_modifier_key(key) {
            return None;
        }
        let pressed = Chord::from_modifiers(modifiers, key);
        if let Some(command) = self.owner(&pressed) {
            return Some(command);
        }
        let physical = physical.filter(|physical| *physical != key)?;
        self.owner(&Chord::from_modifiers(modifiers, physical))
    }

    /// Bindings that differ from the defaults, keyed by action id. An empty list means unbound.
    pub fn overrides(&self) -> BTreeMap<String, Vec<String>> {
        let mut out = BTreeMap::new();
        for (index, action) in ACTIONS.iter().enumerate() {
            if self.bindings[index] != action.defaults {
                out.insert(
                    action.id.to_string(),
                    self.bindings[index].iter().map(Chord::to_config).collect(),
                );
            }
        }
        out
    }

    /// Applies overrides read from settings. Returns a message for each entry it couldn't use.
    pub fn apply_overrides(&mut self, overrides: &BTreeMap<String, Vec<String>>) -> Vec<String> {
        let mut warnings = Vec::new();
        for (id, chords) in overrides {
            let Some(action) = ACTIONS.iter().find(|action| action.id == id) else {
                warnings.push(format!("unknown command `{id}`"));
                continue;
            };
            let index = action_index(action.command);
            self.bindings[index].clear();
            for text in chords {
                match Chord::parse(text).and_then(|chord| chord.validate().map(|_| chord)) {
                    Ok(chord) => {
                        self.assign(action.command, None, chord);
                    }
                    Err(err) => warnings.push(err),
                }
            }
        }
        warnings
    }
}

/// Explains which built-in editing key a chord shadows, if any.
pub fn builtin_conflict(chord: &Chord) -> Option<&'static str> {
    let Chord { cmd, ctrl, alt, shift, key } = *chord;
    let movement = matches!(key, Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown);
    match (cmd, ctrl, alt, shift, key) {
        (true, false, false, false, Key::A) => Some("Select All"),
        (true, false, false, false, Key::Z) => Some("Undo"),
        (true, false, false, true, Key::Z) | (true, false, false, false, Key::Y) => Some("Redo"),
        (false, true, false, false, Key::Space) => Some("Completion"),
        (false, true, false, _, Key::A) | (false, true, false, _, Key::E) => Some("Move to line edge"),
        (false, false, true, _, Key::ArrowLeft) | (false, false, true, _, Key::ArrowRight) => Some("Move by word"),
        (true, false, false, _, _) if movement => Some("Move to line or document edge"),
        (false, false, false, _, _) if movement => Some("Move caret"),
        _ => None,
    }
}

/// Matches this frame's key presses against `keymap`. On a match, the key event and any text
/// typed this frame are removed from the input, so nothing reaches the editor or a text field.
pub fn dispatch(ctx: &egui::Context, keymap: &Keymap) -> Option<Command> {
    let found = ctx.input(|input| {
        input.events.iter().enumerate().find_map(|(index, event)| match event {
            Event::Key { key, physical_key, pressed: true, modifiers, .. } => {
                keymap.lookup(*modifiers, *key, *physical_key).map(|command| (index, command))
            }
            _ => None,
        })
    });
    let (index, command) = found?;
    ctx.input_mut(|input| {
        let mut position = 0usize;
        input.events.retain(|event| {
            let keep = position != index && !matches!(event, Event::Text(_));
            position += 1;
            keep
        });
    });
    Some(command)
}

/// The result of recording a shortcut in the settings panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    Cancel,
    Chord(Chord),
}

pub fn is_modifier_key(key: Key) -> bool {
    matches!(
        key,
        Key::ShiftLeft
            | Key::ShiftRight
            | Key::ControlLeft
            | Key::ControlRight
            | Key::AltLeft
            | Key::AltRight
            | Key::SuperLeft
            | Key::SuperRight
            | Key::CapsLock
    )
}

/// Takes the first non-modifier key press this frame for the shortcut recorder, and swallows all
/// key and text events so nothing else reacts to it. `Esc` cancels.
pub fn capture(ctx: &egui::Context) -> Option<Capture> {
    let found = ctx.input(|input| {
        input.events.iter().find_map(|event| match event {
            Event::Key { key: Key::Escape, pressed: true, modifiers, .. } if modifiers.is_none() => Some(Capture::Cancel),
            Event::Key { key, pressed: true, .. } if is_modifier_key(*key) => None,
            Event::Key { key, pressed: true, modifiers, .. } => Some(Capture::Chord(Chord::from_modifiers(*modifiers, *key))),
            _ => None,
        })
    });
    ctx.input_mut(|input| {
        input
            .events
            .retain(|event| !matches!(event, Event::Key { .. } | Event::Text(_) | Event::Copy | Event::Cut | Event::Paste(_)));
    });
    found
}

fn key_label(key: Key) -> &'static str {
    match key {
        Key::ArrowLeft => "←",
        Key::ArrowRight => "→",
        Key::ArrowUp => "↑",
        Key::ArrowDown => "↓",
        Key::Enter => "↩",
        Key::Tab => "⇥",
        Key::Backspace => "⌫",
        Key::Delete => "⌦",
        Key::Escape => "⎋",
        Key::Space => "Space",
        other => other.symbol_or_name(),
    }
}

fn key_config_name(key: Key) -> String {
    match key {
        Key::ArrowLeft => "ArrowLeft".to_string(),
        Key::ArrowRight => "ArrowRight".to_string(),
        Key::ArrowUp => "ArrowUp".to_string(),
        Key::ArrowDown => "ArrowDown".to_string(),
        Key::Comma => ",".to_string(),
        Key::Plus => "Plus".to_string(),
        other => other.name().to_string(),
    }
}

fn parse_key(text: &str) -> Option<Key> {
    match text.to_ascii_lowercase().as_str() {
        "left" | "arrowleft" => return Some(Key::ArrowLeft),
        "right" | "arrowright" => return Some(Key::ArrowRight),
        "up" | "arrowup" => return Some(Key::ArrowUp),
        "down" | "arrowdown" => return Some(Key::ArrowDown),
        "," | "comma" => return Some(Key::Comma),
        "+" | "plus" => return Some(Key::Plus),
        "esc" => return Some(Key::Escape),
        "return" => return Some(Key::Enter),
        _ => {}
    }
    if text.len() == 1 {
        return Key::from_name(&text.to_ascii_uppercase());
    }
    Key::from_name(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mods(command: bool, alt: bool, shift: bool, ctrl: bool) -> Modifiers {
        Modifiers { alt, ctrl, shift, mac_cmd: command, command }
    }

    #[test]
    fn defaults_cover_requested_shortcuts() {
        let keymap = Keymap::default();
        let lookup = |m: Modifiers, key| keymap.lookup(m, key, None);
        assert_eq!(lookup(mods(true, false, false, false), Key::T), Some(Command::NewTab));
        assert_eq!(lookup(mods(true, false, false, false), Key::N), Some(Command::NewWindow));
        assert_eq!(lookup(mods(true, false, false, false), Key::Comma), Some(Command::OpenSettings));
        assert_eq!(lookup(mods(false, true, false, false), Key::A), Some(Command::PrevTab));
        assert_eq!(lookup(mods(false, true, false, false), Key::D), Some(Command::NextTab));
        assert_eq!(lookup(mods(true, true, false, false), Key::ArrowLeft), Some(Command::PrevTab));
        assert_eq!(lookup(mods(true, true, false, false), Key::ArrowRight), Some(Command::NextTab));
        assert_eq!(lookup(mods(true, false, false, false), Key::P), Some(Command::GoToFile));
        // ⌥← stays word movement, and ⌘A stays Select All.
        assert_eq!(lookup(mods(false, true, false, false), Key::ArrowLeft), None);
        assert_eq!(lookup(mods(true, false, false, false), Key::A), None);
        // Modifiers must match exactly.
        assert_eq!(lookup(mods(true, false, true, false), Key::T), None);
    }

    #[test]
    fn no_default_chord_is_bound_twice() {
        let mut seen = std::collections::HashSet::new();
        for action in ACTIONS {
            for chord in action.defaults {
                assert!(seen.insert(*chord), "{} is bound twice", chord.label());
                chord.validate().expect("defaults are valid");
            }
        }
    }

    #[test]
    fn chords_round_trip_through_config_strings() {
        for action in ACTIONS {
            for chord in action.defaults {
                assert_eq!(Chord::parse(&chord.to_config()).unwrap(), *chord);
            }
        }
        assert_eq!(Chord::parse("option+d").unwrap(), Chord::new(ALT, Key::D));
        assert_eq!(Chord::parse("cmd+,").unwrap(), Chord::new(CMD, Key::Comma));
        assert_eq!(Chord::parse("ctrl+shift+F5").unwrap(), Chord::new(CTRL | SHIFT, Key::F5));
        assert_eq!(Chord::new(ALT | CMD, Key::ArrowRight).label(), "⌥⌘→");
        assert!(Chord::parse("hyper+K").is_err());
        assert!(Chord::parse("cmd+NotAKey").is_err());
        assert!(Chord::new(0, Key::K).validate().is_err());
        assert!(Chord::new(CMD, Key::C).validate().is_err());
        assert!(Chord::new(CMD, Key::SuperLeft).validate().is_err());
        assert!(Chord::new(0, Key::F5).validate().is_ok());
    }

    #[test]
    fn assigning_moves_a_chord_and_overrides_round_trip() {
        let mut keymap = Keymap::default();
        let chord = Chord::new(CMD, Key::T);
        let previous = keymap.assign(Command::GoToFile, None, chord);
        assert_eq!(previous, Some(Command::NewTab));
        assert!(keymap.chords(Command::NewTab).is_empty());
        assert_eq!(keymap.lookup(mods(true, false, false, false), Key::T, None), Some(Command::GoToFile));
        keymap.remove(Command::NextTab, 0);

        let overrides = keymap.overrides();
        assert_eq!(overrides["go_to_file"], vec!["cmd+P", "cmd+T"]);
        assert_eq!(overrides["next_tab"], vec!["alt+cmd+ArrowRight"]);
        let mut restored = Keymap::default();
        assert!(restored.apply_overrides(&overrides).is_empty());
        assert_eq!(restored, keymap);

        keymap.reset(Command::NewTab);
        assert_eq!(keymap.chords(Command::NewTab), action(Command::NewTab).defaults);
        assert_eq!(keymap.chords(Command::GoToFile), &[Chord::new(CMD, Key::P)]);
    }

    #[test]
    fn physical_key_is_a_fallback_only() {
        let keymap = Keymap::default();
        // A layout that types something unmapped for ⌥D still reaches Next Tab through the physical key.
        assert_eq!(keymap.lookup(mods(false, true, false, false), Key::Questionmark, Some(Key::D)), Some(Command::NextTab));
        // A logical ⌘W on a layout where W sits on the physical `,` key closes the tab, not Settings.
        assert_eq!(keymap.lookup(mods(true, false, false, false), Key::W, Some(Key::Comma)), Some(Command::CloseTab));
    }

    #[test]
    fn builtin_conflicts_are_reported() {
        assert_eq!(builtin_conflict(&Chord::new(ALT, Key::ArrowLeft)), Some("Move by word"));
        assert_eq!(builtin_conflict(&Chord::new(ALT | SHIFT, Key::ArrowRight)), Some("Move by word"));
        assert_eq!(builtin_conflict(&Chord::new(CMD, Key::A)), Some("Select All"));
        assert_eq!(builtin_conflict(&Chord::new(ALT, Key::D)), None);
    }

    #[test]
    fn labels_render_with_the_default_fonts() {
        let ctx = egui::Context::default();
        ctx.add_font_provider(std::sync::Arc::new(egui_system_font_provider::SystemFontProvider::new()));
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        let font = egui::FontId::proportional(12.0);
        let mut labels: Vec<String> = ACTIONS.iter().flat_map(|a| a.defaults.iter().map(Chord::label)).collect();
        labels.push(Chord::new(CTRL | ALT | SHIFT | CMD, Key::ArrowUp).label());
        labels.push(Chord::new(CMD, Key::ArrowDown).label());
        for label in labels {
            for ch in label.chars() {
                assert!(ctx.fonts_mut(|fonts| fonts.has_glyph(&font, ch)), "missing glyph {ch:?} in {label}");
            }
        }
    }

    #[test]
    fn capture_ignores_standalone_modifier_keydowns() {
        let ctx = egui::Context::default();
        let mut out = None;
        let _ = ctx.run_ui(
            egui::RawInput {
                events: vec![
                    Event::Key {
                        key: Key::SuperLeft,
                        physical_key: Some(Key::SuperLeft),
                        pressed: true,
                        repeat: false,
                        modifiers: mods(true, false, false, false),
                    },
                    Event::Key {
                        key: Key::AltLeft,
                        physical_key: Some(Key::AltLeft),
                        pressed: true,
                        repeat: false,
                        modifiers: mods(true, true, false, false),
                    },
                ],
                ..Default::default()
            },
            |ui| {
                out = capture(ui.ctx());
            },
        );
        assert_eq!(out, None, "holding modifiers alone must wait for the chord key");

        let _ = ctx.run_ui(
            egui::RawInput {
                events: vec![Event::Key {
                    key: Key::ArrowLeft,
                    physical_key: Some(Key::ArrowLeft),
                    pressed: true,
                    repeat: false,
                    modifiers: mods(false, true, false, false),
                }],
                ..Default::default()
            },
            |ui| {
                out = capture(ui.ctx());
            },
        );
        assert_eq!(out, Some(Capture::Chord(Chord::new(ALT, Key::ArrowLeft))));
    }
}
