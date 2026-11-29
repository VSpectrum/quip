//! Tree-sitter grammars the editor can load.
//!
//! A feature names a grammar id (`rust` or `python`). The engine owns the compiled
//! grammar and turns a buffer into highlight spans plus an s-expression, which
//! is the abstract syntax tree made visible.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Mutex;

use tree_sitter::{InputEdit, Language, Node, Parser, Point, Query, QueryCursor, StreamingIterator, Tree};

const SEXP_CHAR_LIMIT: usize = 12_000;
const CACHE_CAPACITY: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HighlightKind {
    Text,
    Keyword,
    String,
    Comment,
    Function,
    Type,
    Number,
    Punctuation,
    Operator,
    Attribute,
    Property,
    Builtin,
    Macro,
}

impl HighlightKind {
    fn from_name(name: &str) -> Self {
        match name {
            "keyword" => Self::Keyword,
            "string" | "escape" => Self::String,
            "comment" | "comment.documentation" => Self::Comment,
            "function" | "function.method" | "function.builtin" => Self::Function,
            "function.macro" => Self::Macro,
            "type" | "type.builtin" | "constructor" => Self::Type,
            "constant" | "constant.builtin" | "number" => Self::Number,
            "punctuation" | "punctuation.special" => Self::Punctuation,
            "operator" => Self::Operator,
            "attribute" => Self::Attribute,
            "property" => Self::Property,
            "variable.builtin" => Self::Builtin,
            "label" => Self::Macro,
            _ => Self::Text,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HighlightSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub kind: HighlightKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxTree {
    pub sexp: String,
    pub has_error: bool,
}

#[derive(Clone)]
struct CachedDoc {
    source: String,
    line_starts: Vec<usize>,
    tree: Tree,
    tree_dirty: bool,
    spans: Vec<HighlightSpan>,
    sexp: Option<String>,
}

struct GrammarState {
    parser: Parser,
    cursor: QueryCursor,
    cache: Vec<CachedDoc>,
    scratch: Vec<HighlightSpan>,
}

struct Grammar {
    query: Query,
    capture_kinds: Vec<HighlightKind>,
    state: Mutex<GrammarState>,
}

pub struct SyntaxEngine {
    grammars: HashMap<String, Grammar>,
}

impl SyntaxEngine {
    pub fn new() -> Result<Self, String> {
        let mut engine = Self {
            grammars: HashMap::new(),
        };
        engine.register_rust()?;
        engine.register_python()?;
        Ok(engine)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.grammars.contains_key(id)
    }

    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.grammars.keys().map(String::as_str)
    }

    pub fn highlight(&mut self, grammar_id: &str, source: &str) -> Result<Vec<HighlightSpan>, String> {
        let mut out = Vec::new();
        self.highlight_into(grammar_id, source, &mut out)?;
        Ok(out)
    }

    pub fn highlight_into(
        &self,
        grammar_id: &str,
        source: &str,
        out: &mut Vec<HighlightSpan>,
    ) -> Result<(), String> {
        let grammar = self
            .grammars
            .get(grammar_id)
            .ok_or_else(|| format!("no grammar named {grammar_id}"))?;
        let mut state = grammar
            .state
            .lock()
            .map_err(|_| "syntax engine lock poisoned".to_string())?;
        ensure_cached(grammar, &mut state, source)?;
        out.clone_from(&state.cache[0].spans);
        Ok(())
    }

    pub fn syntax_tree(&self, grammar_id: &str, source: &str) -> Result<SyntaxTree, String> {
        let grammar = self
            .grammars
            .get(grammar_id)
            .ok_or_else(|| format!("no grammar named {grammar_id}"))?;
        let mut state = grammar
            .state
            .lock()
            .map_err(|_| "syntax engine lock poisoned".to_string())?;
        ensure_cached(grammar, &mut state, source)?;
        let GrammarState { parser, cache, .. } = &mut *state;
        let doc = &mut cache[0];
        if doc.tree_dirty {
            doc.tree = parser
                .parse(&doc.source, Some(&doc.tree))
                .ok_or_else(|| "parser returned no tree".to_string())?;
            doc.tree_dirty = false;
        }
        let has_error = doc.tree.root_node().has_error();
        let sexp = if let Some(sexp) = &doc.sexp {
            sexp.clone()
        } else {
            let formatted = format_sexp(doc.tree.root_node(), SEXP_CHAR_LIMIT);
            doc.sexp = Some(formatted.clone());
            formatted
        };
        Ok(SyntaxTree { sexp, has_error })
    }

    fn register_rust(&mut self) -> Result<(), String> {
        let language: Language = tree_sitter_rust::LANGUAGE.into();
        self.register_grammar("rust", language, tree_sitter_rust::HIGHLIGHTS_QUERY)
    }

    fn register_python(&mut self) -> Result<(), String> {
        let language: Language = tree_sitter_python::LANGUAGE.into();
        self.register_grammar("python", language, tree_sitter_python::HIGHLIGHTS_QUERY)
    }

    fn register_grammar(
        &mut self,
        id: &str,
        language: Language,
        highlights_query: &str,
    ) -> Result<(), String> {
        let mut query = Query::new(&language, highlights_query)
            .map_err(|err| format!("{id} highlight query: {err}"))?;
        let names: Vec<String> = query
            .capture_names()
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        let mut capture_kinds = Vec::with_capacity(names.len());
        for name in &names {
            let kind = HighlightKind::from_name(name);
            if kind == HighlightKind::Text {
                query.disable_capture(name);
            }
            capture_kinds.push(kind);
        }
        let mut parser = Parser::new();
        parser
            .set_language(&language)
            .map_err(|err| err.to_string())?;
        self.grammars.insert(
            id.to_string(),
            Grammar {
                query,
                capture_kinds,
                state: Mutex::new(GrammarState {
                    parser,
                    cursor: QueryCursor::new(),
                    cache: Vec::with_capacity(CACHE_CAPACITY),
                    scratch: Vec::new(),
                }),
            },
        );
        Ok(())
    }
}

fn ensure_cached(grammar: &Grammar, state: &mut GrammarState, source: &str) -> Result<(), String> {
    if let Some(idx) = state
        .cache
        .iter()
        .position(|doc| doc.source.len() == source.len() && doc.source == source)
    {
        if idx != 0 {
            let doc = state.cache.remove(idx);
            state.cache.insert(0, doc);
        }
        return Ok(());
    }

    // Check if any cached document can be incrementally updated.
    let mut best: Option<(usize, usize, usize, usize, usize)> = None;
    for (idx, doc) in state.cache.iter().enumerate() {
        if doc.source.is_empty() {
            continue;
        }
        let (start, old_end, new_end) = find_edit(doc.source.as_bytes(), source.as_bytes());
        let unchanged = start + (doc.source.len() - old_end);
        let edited = (old_end - start) + (new_end - start);
        if unchanged >= 512 && (edited <= 32_768 || unchanged >= source.len() / 2) {
            if best.is_none_or(|(_, best_unchanged, _, _, _)| unchanged > best_unchanged) {
                best = Some((idx, unchanged, start, old_end, new_end));
            }
            if edited <= 64 && unchanged + 64 >= doc.source.len().max(source.len()) {
                break;
            }
        }
    }

    if let Some((idx, _, start_byte, old_end_byte, new_end_byte)) = best {
        let edited = (old_end_byte - start_byte) + (new_end_byte - start_byte);
        if idx == 0 && state.cache[0].tree_dirty && edited <= 64 {
            let GrammarState {
                parser,
                cursor,
                cache,
                scratch,
            } = state;
            cache[0].sexp = None;
            if apply_incremental_edit(
                grammar,
                parser,
                cursor,
                scratch,
                &mut cache[0],
                source,
                start_byte,
                old_end_byte,
                new_end_byte,
            )
            .is_ok()
            {
                return Ok(());
            }
        }

        let mut updated = if state.cache.len() >= CACHE_CAPACITY {
            let mut slot = state.cache.pop().unwrap();
            let src_idx = idx.min(state.cache.len() - 1);
            slot.source.clone_from(&state.cache[src_idx].source);
            slot.line_starts.clone_from(&state.cache[src_idx].line_starts);
            slot.tree = state.cache[src_idx].tree.clone();
            slot.tree_dirty = state.cache[src_idx].tree_dirty;
            slot.spans.clone_from(&state.cache[src_idx].spans);
            slot.sexp = None;
            slot
        } else {
            let mut slot = state.cache[idx].clone();
            slot.sexp = None;
            slot
        };

        if apply_incremental_edit(
            grammar,
            &mut state.parser,
            &mut state.cursor,
            &mut state.scratch,
            &mut updated,
            source,
            start_byte,
            old_end_byte,
            new_end_byte,
        )
        .is_ok()
        {
            state.cache.insert(0, updated);
            return Ok(());
        }
    }

    // Full parse when no incremental base applies.
    let tree = state
        .parser
        .parse(source, None)
        .ok_or_else(|| "parser returned no tree".to_string())?;
    let line_starts = compute_line_starts(source.as_bytes());
    let initial_end = source.len().min(300_000);
    let mut spans = Vec::with_capacity(initial_end / 12);
    extract_highlights(
        &grammar.query,
        &grammar.capture_kinds,
        &mut state.cursor,
        tree.root_node(),
        source.as_bytes(),
        Some(0..initial_end),
        &mut spans,
    );
    if state.cache.len() >= CACHE_CAPACITY {
        state.cache.pop();
    }
    state.cache.insert(
        0,
        CachedDoc {
            source: source.to_string(),
            line_starts,
            tree,
            tree_dirty: false,
            spans,
            sexp: None,
        },
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_incremental_edit(
    grammar: &Grammar,
    parser: &mut Parser,
    cursor: &mut QueryCursor,
    scratch: &mut Vec<HighlightSpan>,
    doc: &mut CachedDoc,
    new_source: &str,
    start_byte: usize,
    old_end_byte: usize,
    new_end_byte: usize,
) -> Result<(), String> {
    let start_position = byte_to_point(&doc.line_starts, start_byte);
    let old_end_position = byte_to_point(&doc.line_starts, old_end_byte);
    update_line_starts(
        &mut doc.line_starts,
        start_byte,
        old_end_byte,
        new_end_byte,
        &new_source.as_bytes()[start_byte..new_end_byte],
    );
    let new_end_position = byte_to_point(&doc.line_starts, new_end_byte);

    doc.tree.edit(&InputEdit {
        start_byte,
        old_end_byte,
        new_end_byte,
        start_position,
        old_end_position,
        new_end_position,
    });
    doc.tree_dirty = true;

    let min_line = doc
        .line_starts
        .partition_point(|&b| b <= start_byte)
        .saturating_sub(1);
    let max_line = doc
        .line_starts
        .partition_point(|&b| b <= new_end_byte)
        .saturating_sub(1);
    let mut min_byte = doc.line_starts[min_line.saturating_sub(6)];
    let mut max_byte = if max_line + 7 < doc.line_starts.len() {
        doc.line_starts[max_line + 7]
    } else {
        new_source.len()
    };

    let delta = new_end_byte as isize - old_end_byte as isize;
    let mut old_max_byte = ((max_byte as isize) - delta).max(min_byte as isize) as usize;

    let mut first_span = doc.spans.partition_point(|s| s.end_byte < min_byte);
    if first_span < doc.spans.len() && doc.spans[first_span].start_byte < min_byte {
        min_byte = doc.spans[first_span].start_byte;
    }
    while first_span > 0 && doc.spans[first_span - 1].end_byte >= min_byte {
        first_span -= 1;
        min_byte = min_byte.min(doc.spans[first_span].start_byte);
    }

    let mut last_span = doc.spans.partition_point(|s| s.start_byte <= old_max_byte);
    if last_span > 0 && doc.spans[last_span - 1].end_byte > old_max_byte {
        old_max_byte = doc.spans[last_span - 1].end_byte;
        max_byte = ((old_max_byte as isize) + delta) as usize;
    }
    while last_span < doc.spans.len() && doc.spans[last_span].start_byte < old_max_byte {
        old_max_byte = old_max_byte.max(doc.spans[last_span].end_byte);
        max_byte = ((old_max_byte as isize) + delta) as usize;
        last_span += 1;
    }

    let window = &new_source[min_byte..max_byte];
    let window_tree = parser
        .parse(window, None)
        .ok_or_else(|| "parser returned no tree".to_string())?;

    scratch.clear();
    extract_highlights(
        &grammar.query,
        &grammar.capture_kinds,
        cursor,
        window_tree.root_node(),
        window.as_bytes(),
        None,
        scratch,
    );
    if min_byte > 0 {
        for span in scratch.iter_mut() {
            span.start_byte += min_byte;
            span.end_byte += min_byte;
        }
    }

    if delta != 0 {
        for span in &mut doc.spans[last_span..] {
            span.start_byte = ((span.start_byte as isize) + delta) as usize;
            span.end_byte = ((span.end_byte as isize) + delta) as usize;
        }
    }

    doc.spans.splice(first_span..last_span, scratch.iter().copied());
    doc.source
        .replace_range(start_byte..old_end_byte, &new_source[start_byte..new_end_byte]);
    Ok(())
}

fn extract_highlights(
    query: &Query,
    capture_kinds: &[HighlightKind],
    cursor: &mut QueryCursor,
    root: Node<'_>,
    source: &[u8],
    range: Option<Range<usize>>,
    spans: &mut Vec<HighlightSpan>,
) {
    if let Some(r) = &range {
        cursor.set_byte_range(r.clone());
    } else {
        cursor.set_byte_range(0..source.len());
    }

    let mut captures = cursor.captures(query, root, source);
    while let Some((mat, capture_idx)) = captures.next() {
        let capture = mat.captures[*capture_idx];
        let kind = capture_kinds
            .get(capture.index as usize)
            .copied()
            .unwrap_or(HighlightKind::Text);
        if kind == HighlightKind::Text {
            continue;
        }
        let node = capture.node;
        let mut start = node.start_byte();
        let mut end = node.end_byte();
        if let Some(r) = &range {
            if end <= r.start || start >= r.end {
                continue;
            }
            start = start.max(r.start);
            end = end.min(r.end);
        }
        if start >= end {
            continue;
        }

        if let Some(last) = spans.last_mut() {
            if last.start_byte == start && last.end_byte == end {
                last.kind = kind;
                continue;
            }
            if start >= last.start_byte && end <= last.end_byte {
                if last.kind == kind {
                    continue;
                }
                let old_end = last.end_byte;
                let old_kind = last.kind;
                if start > last.start_byte {
                    last.end_byte = start;
                    spans.push(HighlightSpan {
                        start_byte: start,
                        end_byte: end,
                        kind,
                    });
                } else {
                    last.end_byte = end;
                    last.kind = kind;
                }
                if end < old_end {
                    spans.push(HighlightSpan {
                        start_byte: end,
                        end_byte: old_end,
                        kind: old_kind,
                    });
                }
                continue;
            }
            if start < last.end_byte {
                if start > last.start_byte {
                    last.end_byte = start;
                } else {
                    spans.pop();
                }
            }
            if let Some(last) = spans.last_mut() {
                if last.kind == kind
                    && (last.end_byte == start
                        || (kind == HighlightKind::Punctuation
                            && start > last.end_byte
                            && source[last.end_byte..start]
                                .iter()
                                .all(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))))
                {
                    last.end_byte = end;
                    continue;
                }
            }
        }
        spans.push(HighlightSpan {
            start_byte: start,
            end_byte: end,
            kind,
        });
    }
}

fn find_edit(old: &[u8], new: &[u8]) -> (usize, usize, usize) {
    // Fast path for append at EOF.
    if new.len() > old.len() {
        let tail = old.len().min(32);
        if old[old.len() - tail..] == new[old.len() - tail..old.len()] && new.starts_with(old) {
            return (old.len(), old.len(), new.len());
        }
    } else if old.len() > new.len() {
        let tail = new.len().min(32);
        if new[new.len() - tail..] == old[new.len() - tail..new.len()] && old.starts_with(new) {
            return (new.len(), old.len(), new.len());
        }
    }

    let min_len = old.len().min(new.len());
    let mut prefix = 0usize;
    while prefix + 256 <= min_len && old[prefix..prefix + 256] == new[prefix..prefix + 256] {
        prefix += 256;
    }
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (old[prefix] & 0b1100_0000) == 0b1000_0000 {
        prefix -= 1;
    }

    let max_suffix = (old.len() - prefix).min(new.len() - prefix);
    let mut suffix = 0usize;
    while suffix + 256 <= max_suffix
        && old[old.len() - suffix - 256..old.len() - suffix]
            == new[new.len() - suffix - 256..new.len() - suffix]
    {
        suffix += 256;
    }
    while suffix < max_suffix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }
    while suffix > 0 && (old[old.len() - suffix] & 0b1100_0000) == 0b1000_0000 {
        suffix -= 1;
    }

    (prefix, old.len() - suffix, new.len() - suffix)
}

fn compute_line_starts(bytes: &[u8]) -> Vec<usize> {
    const LO: u64 = 0x0101_0101_0101_0101;
    const LOW7: u64 = 0x7F7F_7F7F_7F7F_7F7F;
    let mut starts = Vec::with_capacity(bytes.len() / 32 + 2);
    starts.push(0);
    let len = bytes.len();
    let mut i = 0usize;
    while i + 8 <= len {
        let w = u64::from_le_bytes([
            bytes[i],
            bytes[i + 1],
            bytes[i + 2],
            bytes[i + 3],
            bytes[i + 4],
            bytes[i + 5],
            bytes[i + 6],
            bytes[i + 7],
        ]);
        let x = w ^ (LO * (b'\n' as u64));
        let low7 = (x & LOW7).wrapping_add(LOW7);
        let mut nl = !(low7 | x | LOW7);
        while nl != 0 {
            let pos = i + (nl.trailing_zeros() as usize >> 3);
            starts.push(pos + 1);
            nl &= nl - 1;
        }
        i += 8;
    }
    while i < len {
        if bytes[i] == b'\n' {
            starts.push(i + 1);
        }
        i += 1;
    }
    starts
}

fn update_line_starts(
    line_starts: &mut Vec<usize>,
    start_byte: usize,
    old_end_byte: usize,
    new_end_byte: usize,
    inserted: &[u8],
) {
    let first = line_starts.partition_point(|&b| b <= start_byte);
    let last = line_starts.partition_point(|&b| b <= old_end_byte);
    let delta = new_end_byte as isize - old_end_byte as isize;
    for pos in &mut line_starts[last..] {
        *pos = ((*pos as isize) + delta) as usize;
    }
    let new_starts = inserted
        .iter()
        .enumerate()
        .filter_map(|(i, &b)| (b == b'\n').then_some(start_byte + i + 1));
    line_starts.splice(first..last, new_starts);
}

fn byte_to_point(line_starts: &[usize], byte: usize) -> Point {
    let row = line_starts
        .partition_point(|&start| start <= byte)
        .saturating_sub(1);
    let column = byte.saturating_sub(line_starts[row]);
    Point { row, column }
}

fn format_sexp(root: Node<'_>, limit: usize) -> String {
    let cap = root.end_byte().saturating_mul(3).min(limit + 256);
    let mut out = String::with_capacity(cap);
    let mut cursor = root.walk();
    write_sexp_cursor(&mut cursor, &mut out, limit);
    out
}

fn write_sexp_cursor(cursor: &mut tree_sitter::TreeCursor<'_>, out: &mut String, limit: usize) {
    let node = cursor.node();
    out.push('(');
    out.push_str(node.kind());
    if out.len() < limit && cursor.goto_first_child() {
        loop {
            let child = cursor.node();
            if child.is_named() {
                out.push(' ');
                if let Some(field) = cursor.field_name() {
                    out.push_str(field);
                    out.push_str(": ");
                }
                write_sexp_cursor(cursor, out, limit);
                if out.len() >= limit {
                    break;
                }
            } else if child.is_missing() {
                out.push_str(" (MISSING ");
                out.push_str(child.kind());
                out.push(')');
            } else if child.is_error() {
                out.push(' ');
                write_sexp_cursor(cursor, out, limit);
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
        cursor.goto_parent();
    }
    out.push(')');
}

impl Default for SyntaxEngine {
    fn default() -> Self {
        Self::new().expect("built-in rust grammar")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_fn_is_a_keyword_and_a_function_item() {
        let mut engine = SyntaxEngine::new().expect("grammar");
        let source = "fn main() {\n    let value = \"hi\";\n}\n";
        let spans = engine.highlight("rust", source).expect("highlight");
        let fn_span = spans.iter().find(|span| {
            &source.as_bytes()[span.start_byte..span.end_byte] == b"fn"
        });
        assert_eq!(fn_span.map(|span| span.kind), Some(HighlightKind::Keyword));
        assert!(spans.iter().any(|span| {
            span.kind == HighlightKind::String
                && &source.as_bytes()[span.start_byte..span.end_byte] == b"\"hi\""
        }));

        let tree = engine.syntax_tree("rust", source).expect("tree");
        assert!(!tree.has_error);
        assert!(tree.sexp.contains("function_item"));
    }

    #[test]
    fn python_def_is_a_keyword_and_a_function_definition() {
        let mut engine = SyntaxEngine::new().expect("grammar");
        let source = "def greet():\n    return \"hi\"\n";
        let spans = engine.highlight("python", source).expect("highlight");
        let def_span = spans.iter().find(|span| {
            &source.as_bytes()[span.start_byte..span.end_byte] == b"def"
        });
        assert_eq!(def_span.map(|span| span.kind), Some(HighlightKind::Keyword));
        assert!(spans.iter().any(|span| {
            span.kind == HighlightKind::String
                && &source.as_bytes()[span.start_byte..span.end_byte] == b"\"hi\""
        }));
        let tree = engine.syntax_tree("python", source).expect("tree");
        assert!(!tree.has_error);
        assert!(tree.sexp.contains("function_definition"));
    }
}
