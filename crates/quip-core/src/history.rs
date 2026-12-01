//! Undo/redo records and keystroke grouping.
//!
//! Every edit is recorded as "at `start`, `deleted` was replaced by
//! `inserted`", which is enough to replay it in either direction. Consecutive
//! single-character typing or deleting on one line is merged into one record
//! so Cmd+Z undoes a word-ish chunk rather than one letter.

/// Maximum chars a merged typing/deleting run may reach before a new undo
/// step starts. Keeps one Cmd+Z from discarding a long paragraph.
const MAX_MERGED_RUN_CHARS: usize = 80;

/// The widest-line bookkeeping that [`crate::Document`] keeps up to date on
/// every edit, so the horizontal scroll extent never requires a full scan.
///
/// Snapshotted into every [`HistoryEntry`] because undo cannot cheaply
/// recompute it: restoring the snapshot is O(1), rescanning is O(file).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WidestLine {
    /// Display columns of the widest line.
    pub columns: usize,
    /// 0-based index of that line.
    pub line: usize,
    /// Width of the second-widest line, or 0 when unknown. Lets shrinking
    /// the widest line avoid a rescan when it is still at least this wide.
    pub runner_up_columns: usize,
}

/// One undoable change.
#[derive(Clone, Debug)]
pub(crate) struct HistoryEntry {
    /// Char offset where the change begins.
    pub start: usize,
    pub deleted: String,
    pub inserted: String,
    pub caret_before: usize,
    pub anchor_before: usize,
    pub caret_after: usize,
    pub anchor_after: usize,
    /// Save-point generation before/after. Comparing the current generation
    /// with the clean one is how "unsaved" survives undo back to the save.
    pub generation_before: i32,
    pub generation_after: i32,
    pub widest_before: WidestLine,
    pub widest_after: WidestLine,
}

impl HistoryEntry {
    /// Folds `next` into `self` when both are part of one typing or deleting
    /// run. Returns `false` (leaving `self` untouched) when `next` must be a
    /// separate undo step.
    ///
    /// Three runs merge:
    ///
    /// - Typing: single-char inserts, each directly after the previous one.
    /// - Backspace: single-char deletes, each directly before the previous one.
    /// - Forward delete: single-char deletes at the same offset.
    ///
    /// A newline in either record always breaks the run, so each line typed
    /// is its own undo step.
    pub(crate) fn try_absorb(&mut self, next: &HistoryEntry) -> bool {
        let absorbed = if self.continues_typing_with(next) {
            self.inserted.push_str(&next.inserted);
            true
        } else if self.continues_backspacing_with(next) {
            self.start = next.start;
            self.deleted.insert_str(0, &next.deleted);
            true
        } else if self.continues_forward_deleting_with(next) {
            self.deleted.push_str(&next.deleted);
            true
        } else {
            false
        };
        if absorbed {
            self.generation_after = next.generation_after;
            self.caret_after = next.caret_after;
            self.anchor_after = next.anchor_after;
            self.widest_after = next.widest_after;
        }
        absorbed
    }

    fn continues_typing_with(&self, next: &HistoryEntry) -> bool {
        let run_len = self.inserted.chars().count();
        next.deleted.is_empty()
            && self.deleted.is_empty()
            && is_single_char_on_one_line(&next.inserted)
            && !self.inserted.contains('\n')
            && run_len < MAX_MERGED_RUN_CHARS
            && next.start == self.start + run_len
    }

    fn continues_backspacing_with(&self, next: &HistoryEntry) -> bool {
        self.is_mergeable_deletion(next) && next.start + 1 == self.start
    }

    fn continues_forward_deleting_with(&self, next: &HistoryEntry) -> bool {
        self.is_mergeable_deletion(next) && next.start == self.start
    }

    fn is_mergeable_deletion(&self, next: &HistoryEntry) -> bool {
        next.inserted.is_empty()
            && self.inserted.is_empty()
            && is_single_char_on_one_line(&next.deleted)
            && !self.deleted.contains('\n')
            && self.deleted.chars().count() < MAX_MERGED_RUN_CHARS
    }
}

fn is_single_char_on_one_line(text: &str) -> bool {
    let mut chars = text.chars();
    matches!((chars.next(), chars.next()), (Some(ch), None) if ch != '\n')
}
