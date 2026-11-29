//! Keyboard shortcut dispatch, focus routing, layer dismissal, and macOS text editing keys.
//!
//! Global application shortcuts (`⌘S`, `⌘O`, `⌘⇧O`, `⌘T`, `⌘W`, `⌥A`, `⌥D`, `⌘F`, `⌘G`, `⌘P`,
//! `⌘B`, `⌘⇧A`, `⌘⇧P`, `⌘,`) are remappable and resolved through [`crate::keymap::Keymap`].
//! This module handles the fixed editing keys: completion popup navigation (`⌃Space`, `↑`, `↓`,
//! `Enter`, `Tab`) and standard macOS caret movement (`⌘←`/`⌘→` to line boundaries, `⌥←`/`⌥→`
//! by word, `⌘↑`/`⌘↓` to document edges).

use quip_core::Document;
use egui::{Event, Key, Modifiers, Ui};

use crate::editor::ViewState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Command {
    Save,
    SaveAs,
    OpenFile,
    OpenFolder,
    CloseFolder,
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    ToggleSidebar,
    RevealInTree,
    RefreshTree,
    CollapseTree,
    ToggleSyntax,
    ToggleWordWrap,
    ToggleAutoCloseBraces,
    ToggleLineSeparators,
    SelectColorProfile,
    ToggleDayNight,
    OpenAppearance,
    Find,
    FindNext,
    FindPrev,
    GoToFile,
    GoToLine,
    CommandPalette,
    OpenSettings,
    OpenLanguageServers,
    KeyboardShortcuts,
    ReloadFeatures,
    RestartLanguageServer,
    ShowFeatures,
    SelectPython,
    PickPython,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    Editor,
    Palette,
    Find,
    Settings,
    Other,
}

pub fn focus_target(ui: &Ui) -> FocusTarget {
    let focused = ui.memory(|memory| memory.focused());
    match focused {
        Some(id) if id == egui::Id::unique(crate::PALETTE_ID) => FocusTarget::Palette,
        Some(id) if id == egui::Id::unique(crate::FIND_ID) => FocusTarget::Find,
        Some(id) if id == egui::Id::unique(crate::SETTINGS_FILTER_ID) => FocusTarget::Settings,
        Some(id) if id == egui::Id::unique(crate::EDITOR_ID) => FocusTarget::Editor,
        None => FocusTarget::Editor,
        Some(_) => FocusTarget::Other,
    }
}

pub fn dismiss_layers(
    ui: &Ui,
    view: Option<&mut ViewState>,
    palette_open: &mut bool,
    settings_open: &mut bool,
    find_open: &mut bool,
) -> bool {
    if !pressed(ui, Key::Escape) {
        return false;
    }
    if let Some(view) = view {
        if view.completion_open {
            view.completion_open = false;
            view.pending_epoch = 0;
            view.want_completion = false;
            return true;
        }
    }
    if *palette_open {
        *palette_open = false;
        return true;
    }
    if *settings_open {
        *settings_open = false;
        return true;
    }
    if *find_open {
        *find_open = false;
        return true;
    }
    false
}

pub fn edit_document(
    ui: &Ui,
    doc: &mut Document,
    view: &mut ViewState,
    auto_close_braces: bool,
    now: f64,
) {
    let input_mods = ui.input(|input| input.modifiers);
    let events = ui.input(|input| input.events.clone());
    let mut changed = false;
    let mut moved = false;

    for event in &events {
        match event {
            Event::Paste(text) => {
                doc.insert_at_caret(text);
                changed = true;
            }
            Event::Copy => {
                if doc.has_selection() {
                    ui.ctx().copy_text(doc.selected_text());
                }
            }
            Event::Cut => {
                if doc.has_selection() {
                    ui.ctx().copy_text(doc.selected_text());
                    doc.insert_at_caret("");
                    changed = true;
                }
            }
            Event::Text(text) if !input_mods.command && !input_mods.ctrl => {
                match doc.type_text(text, auto_close_braces) {
                    quip_core::TypeOutcome::Edited => {
                        changed = true;
                        if text.ends_with('.') || text.ends_with(':') {
                            view.want_completion = true;
                        }
                    }
                    quip_core::TypeOutcome::Moved => {
                        moved = true;
                        if view.completion_open {
                            view.completion_open = false;
                            view.pending_epoch = 0;
                        }
                    }
                }
            }
            Event::Key {
                key,
                pressed: true,
                modifiers: mods,
                ..
            } => {
                if mods.command && *key == Key::A {
                    doc.select_all();
                    moved = true;
                    continue;
                }
                if (mods.command && mods.shift && *key == Key::Z)
                    || (mods.command && *key == Key::Y)
                {
                    if doc.redo() {
                        changed = true;
                    }
                    continue;
                }
                if mods.command && *key == Key::Z {
                    if doc.undo() {
                        changed = true;
                    }
                    continue;
                }

                if view.completion_open && !view.entries.is_empty() {
                    if *key == Key::ArrowDown {
                        view.completion_index =
                            (view.completion_index + 1).min(view.entries.len() - 1);
                        continue;
                    }
                    if *key == Key::ArrowUp {
                        view.completion_index = view.completion_index.saturating_sub(1);
                        continue;
                    }
                    if *key == Key::Enter || *key == Key::Tab {
                        if let Some(entry) = view.entries.get(view.completion_index).cloned() {
                            crate::editor::apply_completion(doc, &entry);
                            view.completion_open = false;
                            view.entries.clear();
                            view.pending_epoch = 0;
                            changed = true;
                        }
                        continue;
                    }
                }

                if *key == Key::Backspace {
                    doc.backspace_with_auto_close(auto_close_braces);
                    changed = true;
                } else if *key == Key::Delete {
                    doc.delete_forward();
                    changed = true;
                } else if *key == Key::Enter {
                    doc.insert_newline_with_auto_close(auto_close_braces);
                    changed = true;
                } else if *key == Key::Tab {
                    doc.indent(mods.shift);
                    changed = true;
                } else if mods.ctrl && !mods.command && *key == Key::Space {
                    view.entries.clear();
                    view.want_completion = true;
                    view.completion_immediate = true;
                    view.explicit = true;
                    view.completion_open = false;
                } else if move_caret_key(doc, *key, *mods, view.page_lines.max(1)) {
                    moved = true;
                    if view.completion_open {
                        view.completion_open = false;
                        view.pending_epoch = 0;
                    }
                }
            }
            _ => {}
        }
    }

    if changed {
        after_edit(view, doc, now);
        if view.completion_open {
            view.want_completion = true;
        }
    } else if moved {
        view.ensure_caret = true;
        view.solid_caret_until = now + 0.6;
    }
}

fn after_edit(view: &mut ViewState, doc: &Document, now: f64) {
    view.ensure_caret = true;
    view.solid_caret_until = now + 0.6;
    view.columns_revision = u64::MAX;
    let _ = doc;
}

fn move_caret_key(doc: &mut Document, key: Key, mods: Modifiers, page: usize) -> bool {
    let extend = mods.shift;
    if mods.command && key == Key::ArrowLeft {
        doc.move_line_start(extend);
    } else if mods.command && key == Key::ArrowRight {
        doc.move_line_end(extend);
    } else if mods.command && key == Key::ArrowUp {
        doc.move_doc_start(extend);
    } else if mods.command && key == Key::ArrowDown {
        doc.move_doc_end(extend);
    } else if mods.alt && key == Key::ArrowLeft {
        doc.move_word_left(extend);
    } else if mods.alt && key == Key::ArrowRight {
        doc.move_word_right(extend);
    } else if mods.ctrl && !mods.command && !mods.alt && key == Key::A {
        doc.move_line_start(extend);
    } else if mods.ctrl && !mods.command && !mods.alt && key == Key::E {
        doc.move_line_end(extend);
    } else if !mods.command && !mods.alt && !mods.ctrl && key == Key::ArrowLeft {
        doc.move_left(extend);
    } else if !mods.command && !mods.alt && !mods.ctrl && key == Key::ArrowRight {
        doc.move_right(extend);
    } else if !mods.command && !mods.alt && key == Key::ArrowUp {
        doc.move_up(extend);
    } else if !mods.command && !mods.alt && key == Key::ArrowDown {
        doc.move_down(extend);
    } else if key == Key::Home {
        if mods.command {
            doc.move_doc_start(extend);
        } else {
            doc.move_line_start(extend);
        }
    } else if key == Key::End {
        if mods.command {
            doc.move_doc_end(extend);
        } else {
            doc.move_line_end(extend);
        }
    } else if key == Key::PageUp {
        doc.move_page(page, false, extend);
    } else if key == Key::PageDown {
        doc.move_page(page, true, extend);
    } else {
        return false;
    }
    true
}

fn pressed(ui: &Ui, key: Key) -> bool {
    ui.input(|input| input.key_pressed(key))
}
