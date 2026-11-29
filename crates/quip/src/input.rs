//! Keyboard shortcut dispatch, focus routing, layer dismissal, and macOS text editing keys.
//!
//! Handles global application shortcuts (`⌘S`, `⌘O`, `⌘⇧O`, `⌘N`, `⌘W`, `⌘F`, `⌘G`, `⌘T`,
//! `⌘B`, `⌘⇧A`, `⌘⇧P`), completion popup navigation (`⌃Space`, `↑`, `↓`, `Enter`, `Tab`),
//! and standard macOS caret movement (`⌘←`/`⌘→` to line boundaries, `⌥←`/`⌥→` by word,
//! `⌘↑`/`⌘↓` to document edges).

use quip_core::Document;
use egui::{Event, Key, Modifiers, Ui};

use crate::editor::ViewState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Save,
    SaveAs,
    OpenFile,
    OpenFolder,
    NewFile,
    CloseTab,
    ToggleSidebar,
    ToggleSyntax,
    Find,
    FindNext,
    FindPrev,
    GoToFile,
    CommandPalette,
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
    Other,
}

pub fn focus_target(ui: &Ui) -> FocusTarget {
    let focused = ui.memory(|memory| memory.focused());
    match focused {
        Some(id) if id == egui::Id::unique(crate::PALETTE_ID) => FocusTarget::Palette,
        Some(id) if id == egui::Id::unique(crate::FIND_ID) => FocusTarget::Find,
        Some(id) if id == egui::Id::unique(crate::EDITOR_ID) => FocusTarget::Editor,
        None => FocusTarget::Editor,
        Some(_) => FocusTarget::Other,
    }
}

pub fn dismiss_layers(ui: &Ui, view: Option<&mut ViewState>, palette_open: &mut bool, find_open: &mut bool) -> bool {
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
    if *find_open {
        *find_open = false;
        return true;
    }
    false
}

pub fn shortcut(ui: &Ui) -> Option<Command> {
    let mods = ui.input(|input| input.modifiers);
    if !(mods.command || mods.ctrl && !mods.command) {
        return None;
    }
    // Global commands use the platform command key (Command on the Mac).
    if !mods.command {
        return None;
    }
    let key = |key: Key| pressed(ui, key);
    if mods.shift {
        if key(Key::P) {
            return Some(Command::CommandPalette);
        }
        if key(Key::S) {
            return Some(Command::SaveAs);
        }
        if key(Key::O) {
            return Some(Command::OpenFolder);
        }
        if key(Key::G) {
            return Some(Command::FindPrev);
        }
        if key(Key::Z) {
            return None;
        }
        if key(Key::A) {
            return Some(Command::ToggleSyntax);
        }
        return None;
    }
    if key(Key::S) {
        Some(Command::Save)
    } else if key(Key::O) {
        Some(Command::OpenFile)
    } else if key(Key::N) {
        Some(Command::NewFile)
    } else if key(Key::W) {
        Some(Command::CloseTab)
    } else if key(Key::F) {
        Some(Command::Find)
    } else if key(Key::G) {
        Some(Command::FindNext)
    } else if key(Key::T) || key(Key::P) {
        Some(Command::GoToFile)
    } else if key(Key::B) {
        Some(Command::ToggleSidebar)
    } else {
        None
    }
}

pub fn edit_document(ui: &Ui, doc: &mut Document, view: &mut ViewState, now: f64) {
    let mods = ui.input(|input| input.modifiers);
    let mut changed = false;

    if mods.command && pressed(ui, Key::A) {
        doc.select_all();
        view.ensure_caret = true;
        view.solid_caret_until = now + 0.6;
        return;
    }
    if mods.command && mods.shift && pressed(ui, Key::Z) || mods.command && pressed(ui, Key::Y) {
        if doc.redo() {
            after_edit(view, doc, now);
        }
        return;
    }
    if mods.command && pressed(ui, Key::Z) {
        if doc.undo() {
            after_edit(view, doc, now);
        }
        return;
    }

    let events = ui.input(|input| input.events.clone());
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
            Event::Text(text) if !mods.command && !mods.ctrl => {
                doc.insert_at_caret(text);
                changed = true;
                if text.ends_with('.') || text.ends_with(':') {
                    view.want_completion = true;
                }
            }
            _ => {}
        }
    }

    if view.completion_open && !view.entries.is_empty() {
        if pressed(ui, Key::ArrowDown) {
            view.completion_index = (view.completion_index + 1).min(view.entries.len() - 1);
            return;
        }
        if pressed(ui, Key::ArrowUp) {
            view.completion_index = view.completion_index.saturating_sub(1);
            return;
        }
        if pressed(ui, Key::Enter) || pressed(ui, Key::Tab) {
            if let Some(entry) = view.entries.get(view.completion_index).cloned() {
                crate::editor::apply_completion(doc, &entry);
                view.completion_open = false;
                view.entries.clear();
                view.pending_epoch = 0;
                after_edit(view, doc, now);
            }
            return;
        }
    }

    if pressed(ui, Key::Backspace) {
        doc.backspace();
        changed = true;
    } else if pressed(ui, Key::Delete) {
        doc.delete_forward();
        changed = true;
    } else if pressed(ui, Key::Enter) {
        doc.insert_newline_keeping_indent();
        changed = true;
    } else if pressed(ui, Key::Tab) {
        doc.indent(mods.shift);
        changed = true;
    } else if mods.ctrl && !mods.command && pressed(ui, Key::Space) {
        view.entries.clear();
        view.want_completion = true;
        view.completion_immediate = true;
        view.explicit = true;
        view.completion_open = false;
    } else if move_caret(ui, doc, mods, view.page_lines.max(1)) {
        view.ensure_caret = true;
        view.solid_caret_until = now + 0.6;
        if view.completion_open {
            view.completion_open = false;
            view.pending_epoch = 0;
        }
    }

    if changed {
        after_edit(view, doc, now);
        if view.completion_open {
            view.want_completion = true;
        }
    }
}

fn after_edit(view: &mut ViewState, doc: &Document, now: f64) {
    view.ensure_caret = true;
    view.solid_caret_until = now + 0.6;
    view.columns_revision = u64::MAX;
    let _ = doc;
}

fn move_caret(ui: &Ui, doc: &mut Document, mods: Modifiers, page: usize) -> bool {
    let extend = mods.shift;
    if mods.command && pressed(ui, Key::ArrowLeft) {
        doc.move_line_start(extend);
    } else if mods.command && pressed(ui, Key::ArrowRight) {
        doc.move_line_end(extend);
    } else if mods.command && pressed(ui, Key::ArrowUp) {
        doc.move_doc_start(extend);
    } else if mods.command && pressed(ui, Key::ArrowDown) {
        doc.move_doc_end(extend);
    } else if mods.alt && pressed(ui, Key::ArrowLeft) {
        doc.move_word_left(extend);
    } else if mods.alt && pressed(ui, Key::ArrowRight) {
        doc.move_word_right(extend);
    } else if mods.ctrl && !mods.command && !mods.alt && pressed(ui, Key::A) {
        doc.move_line_start(extend);
    } else if mods.ctrl && !mods.command && !mods.alt && pressed(ui, Key::E) {
        doc.move_line_end(extend);
    } else if !mods.command && !mods.alt && !mods.ctrl && pressed(ui, Key::ArrowLeft) {
        doc.move_left(extend);
    } else if !mods.command && !mods.alt && !mods.ctrl && pressed(ui, Key::ArrowRight) {
        doc.move_right(extend);
    } else if !mods.command && !mods.alt && pressed(ui, Key::ArrowUp) {
        doc.move_up(extend);
    } else if !mods.command && !mods.alt && pressed(ui, Key::ArrowDown) {
        doc.move_down(extend);
    } else if pressed(ui, Key::Home) {
        if mods.command {
            doc.move_doc_start(extend);
        } else {
            doc.move_line_start(extend);
        }
    } else if pressed(ui, Key::End) {
        if mods.command {
            doc.move_doc_end(extend);
        } else {
            doc.move_line_end(extend);
        }
    } else if pressed(ui, Key::PageUp) {
        doc.move_page(page, false, extend);
    } else if pressed(ui, Key::PageDown) {
        doc.move_page(page, true, extend);
    } else {
        return false;
    }
    true
}

fn pressed(ui: &Ui, key: Key) -> bool {
    ui.input(|input| input.key_pressed(key))
}
