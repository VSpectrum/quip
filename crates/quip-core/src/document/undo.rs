//! Recording edits and replaying them for undo/redo.

use super::Document;
use crate::history::HistoryEntry;

/// Oldest entries are dropped past this depth to bound memory on long sessions.
const UNDO_DEPTH_LIMIT: usize = 512;

impl Document {
    /// Reverts the most recent undo step. Returns `false` when there is
    /// nothing to undo.
    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo_stack.pop() else {
            return false;
        };
        self.replay_backward(&entry);
        self.widest = entry.widest_before;
        self.caret = entry.caret_before;
        self.anchor = entry.anchor_before;
        self.preferred_column = self.column_of(self.caret);
        self.generation = entry.generation_before;
        self.redo_stack.push(entry);
        self.revision += 1;
        true
    }

    /// Re-applies the most recently undone step. Returns `false` when there
    /// is nothing to redo.
    pub fn redo(&mut self) -> bool {
        let Some(entry) = self.redo_stack.pop() else {
            return false;
        };
        self.replay_forward(&entry);
        self.widest = entry.widest_after;
        self.caret = entry.caret_after;
        self.anchor = entry.anchor_after;
        self.preferred_column = self.column_of(self.caret);
        self.generation = entry.generation_after;
        self.undo_stack.push(entry);
        self.revision += 1;
        true
    }

    /// Pushes a just-applied edit, merging it into the previous step when it
    /// continues a typing or deleting run. Any new edit clears redo.
    pub(super) fn record_history(&mut self, mut entry: HistoryEntry) {
        self.redo_stack.clear();
        self.generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        entry.generation_after = self.generation;
        entry.caret_after = self.caret;
        entry.anchor_after = self.anchor;
        if let Some(previous) = self.undo_stack.last_mut() {
            if previous.try_absorb(&entry) {
                return;
            }
        }
        self.undo_stack.push(entry);
        if self.undo_stack.len() > UNDO_DEPTH_LIMIT {
            self.undo_stack.remove(0);
        }
    }

    fn replay_backward(&mut self, entry: &HistoryEntry) {
        let inserted_end = entry.start + entry.inserted.chars().count();
        if !entry.inserted.is_empty() {
            self.rope.remove(entry.start..inserted_end.min(self.len_chars()));
        }
        if !entry.deleted.is_empty() {
            self.rope.insert(entry.start, &entry.deleted);
        }
    }

    fn replay_forward(&mut self, entry: &HistoryEntry) {
        let deleted_end = entry.start + entry.deleted.chars().count();
        if !entry.deleted.is_empty() {
            self.rope.remove(entry.start..deleted_end.min(self.len_chars()));
        }
        if !entry.inserted.is_empty() {
            self.rope.insert(entry.start, &entry.inserted);
        }
    }
}
