//! Behavioural tests for `Document`: grouped undo, auto-closing delimiters,
//! line endings, LSP coordinates, and soft-wrap row counts.

use super::*;

#[test]
fn typing_groups_into_one_undo() {
    let mut doc = Document::from_text("");
    doc.insert_at_caret("h");
    doc.insert_at_caret("i");
    assert_eq!(doc.text(), "hi");
    assert!(doc.is_dirty());
    assert!(doc.undo());
    assert_eq!(doc.text(), "");
    assert!(!doc.is_dirty());
    assert!(doc.redo());
    assert_eq!(doc.text(), "hi");
    assert!(doc.is_dirty());
}

#[test]
fn newline_breaks_the_typing_group() {
    let mut doc = Document::from_text("");
    doc.insert_at_caret("a");
    doc.insert_newline_keeping_indent();
    doc.insert_at_caret("b");
    assert_eq!(doc.text(), "a\nb");
    assert!(doc.undo());
    assert_eq!(doc.text(), "a\n");
    assert!(doc.undo());
    assert_eq!(doc.text(), "a");
}

#[test]
fn selection_is_replaced_by_typing() {
    let mut doc = Document::from_text("hello");
    doc.select_all();
    doc.insert_at_caret("ok");
    assert_eq!(doc.text(), "ok");
    assert_eq!(doc.caret(), 2);
}

#[test]
fn backspace_groups_and_restores() {
    let mut doc = Document::from_text("abcd");
    doc.place(4, false);
    doc.backspace();
    doc.backspace();
    assert_eq!(doc.text(), "ab");
    assert!(doc.undo());
    assert_eq!(doc.text(), "abcd");
}

#[test]
fn crlf_round_trip() {
    let doc = Document::from_text("a\r\nb\r\n");
    assert_eq!(doc.text(), "a\nb\n");
    assert_eq!(doc.line_ending(), LineEnding::Crlf);
    assert_eq!(doc.to_file_string(), "a\r\nb\r\n");
}

#[test]
fn utf16_columns_count_emoji_as_two() {
    assert_eq!(char_to_utf16("a😀b", 0), 0);
    assert_eq!(char_to_utf16("a😀b", 1), 1);
    assert_eq!(char_to_utf16("a😀b", 2), 3);
    assert_eq!(utf16_to_char("a😀b", 3), 2);
    assert_eq!(utf16_to_char("a😀b", 2), 1);
    let doc = Document::from_text("a😀b");
    assert_eq!(doc.lsp_position(2), (0, 3));
    assert_eq!(doc.offset_from_lsp(0, 3), 2);
}

#[test]
fn columns_follow_the_longest_line() {
    let mut doc = Document::from_text("hi\n");
    assert_eq!(doc.max_display_columns(), 2);
    doc.place(2, false);
    doc.insert_at_caret("yyyy");
    assert_eq!(doc.max_display_columns(), 6);
    doc.undo();
    assert_eq!(doc.max_display_columns(), 2);
    doc.place(3, false);
    doc.insert_at_caret("zzzzzzz");
    assert_eq!(doc.max_display_columns(), 7);
}

#[test]
fn vertical_movement_keeps_the_column() {
    let mut doc = Document::from_text("short\nlonger line");
    doc.place(4, false);
    doc.move_down(false);
    assert_eq!(doc.caret_line_col(), (1, 4));
    doc.move_up(false);
    assert_eq!(doc.caret_line_col(), (0, 4));
}

#[test]
fn indent_and_save_point() {
    let mut doc = Document::from_text("a\nb");
    doc.mark_clean();
    doc.select_all();
    doc.indent(false);
    assert_eq!(doc.text(), "    a\n    b");
    assert!(doc.is_dirty());
    doc.mark_clean();
    assert!(!doc.is_dirty());
}

#[test]
fn goto_line_end_places_caret_at_end_and_clamps() {
    let mut doc = Document::from_text("first\r\nsecond line\r\n\r\nfourth");
    doc.goto_line_end(2);
    assert_eq!(doc.caret_line_col(), (1, 11));
    assert!(!doc.has_selection());

    doc.goto_line_end(3);
    assert_eq!(doc.caret_line_col(), (2, 0));

    doc.goto_line_end(999);
    assert_eq!(doc.caret_line_col(), (3, 6));

    doc.goto_line_end(0);
    assert_eq!(doc.caret_line_col(), (0, 5));
}

#[test]
fn wrapped_line_prefix_counts_word_and_char_wraps() {
    let doc = Document::from_text("short\nhello world\nabcdefghijkl\n");
    let mut prefix = Vec::new();
    doc.wrapped_line_prefix(10, &mut prefix);
    // line 0: "short" -> 1 row (0..1)
    // line 1: "hello world" (11 cols, breaks before "world") -> 2 rows (1..3)
    // line 2: "abcdefghijkl" (12 cols, single word breaks at 10) -> 2 rows (3..5)
    // line 3: "" -> 1 row (5..6)
    assert_eq!(prefix, vec![0, 1, 3, 5, 6]);
    assert_eq!(doc.wrapped_rows_for_line(1, 10), 2);
    assert_eq!(doc.wrapped_rows_for_line(2, 10), 2);
}

#[test]
fn insert_newline_moves_caret_to_new_line_and_preserves_leading_indent_up_to_caret() {
    let mut doc = Document::from_text("");
    doc.insert_at_caret("hello");
    assert_eq!(doc.caret_line_col(), (0, 5));
    doc.insert_newline_keeping_indent();
    assert_eq!(doc.text(), "hello\n");
    assert_eq!(doc.line_count(), 2);
    assert_eq!(doc.caret_line_col(), (1, 0));

    // Indented line preserves indentation on the new line.
    doc.insert_at_caret("    let x = 1;");
    assert_eq!(doc.caret_line_col(), (1, 14));
    doc.insert_newline_keeping_indent();
    assert_eq!(doc.text(), "hello\n    let x = 1;\n    ");
    assert_eq!(doc.caret_line_col(), (2, 4));

    // Pressing Enter at column 0 of an indented line inserts a clean newline before it.
    let mut doc2 = Document::from_text("    indented");
    doc2.place(0, false);
    doc2.insert_newline_keeping_indent();
    assert_eq!(doc2.text(), "\n    indented");
    assert_eq!(doc2.caret_line_col(), (1, 0));
}

#[test]
fn auto_close_pairs_overtype_and_backspace_empty_pair() {
    for (open, close, expected) in [
        ("{", "}", "{}"),
        ("[", "]", "[]"),
        ("(", ")", "()"),
        ("\"", "\"", "\"\""),
        ("'", "'", "''"),
        ("`", "`", "``"),
    ] {
        let mut doc = Document::from_text("");
        assert_eq!(doc.type_text(open, true), TypeOutcome::Edited);
        assert_eq!(doc.text(), expected);
        assert_eq!(doc.caret(), 1, "caret should sit inside {expected}");

        // Typing the closing delimiter right before it skips over instead of duplicating.
        let rev_before = doc.revision();
        assert_eq!(doc.type_text(close, true), TypeOutcome::Moved);
        assert_eq!(doc.text(), expected);
        assert_eq!(doc.caret(), 2);
        assert_eq!(doc.revision(), rev_before);

        // Move back inside the empty pair and press Backspace to remove both delimiters.
        doc.move_left(false);
        assert_eq!(doc.caret(), 1);
        doc.backspace_with_auto_close(true);
        assert_eq!(doc.text(), "");
        assert_eq!(doc.caret(), 0);

        // Undo restores the empty pair with caret inside; second undo returns to empty.
        assert!(doc.undo());
        assert_eq!(doc.text(), expected);
        assert_eq!(doc.caret(), 1);
        assert!(doc.undo());
        assert_eq!(doc.text(), "");
        assert_eq!(doc.caret(), 0);
    }
}

#[test]
fn auto_close_disabled_inserts_literal_characters() {
    let mut doc = Document::from_text("");
    assert_eq!(doc.type_text("{", false), TypeOutcome::Edited);
    assert_eq!(doc.text(), "{");
    assert_eq!(doc.caret(), 1);

    doc.insert_at_caret("}");
    doc.move_left(false);
    assert_eq!(doc.caret(), 1);
    doc.backspace_with_auto_close(false);
    assert_eq!(doc.text(), "}");
}

#[test]
fn auto_close_wraps_selection_and_preserves_undo_redo() {
    let mut doc = Document::from_text("let x = value;");
    // Select "value" (chars 8..13) left-to-right.
    doc.place(8, false);
    doc.place(13, true);
    assert_eq!(doc.selected_text(), "value");

    assert_eq!(doc.type_text("(", true), TypeOutcome::Edited);
    assert_eq!(doc.text(), "let x = (value);");
    assert_eq!(doc.selected_text(), "value");
    assert_eq!((doc.anchor(), doc.caret()), (9, 14));

    // Wrapping again nests cleanly around the kept selection.
    assert_eq!(doc.type_text("\"", true), TypeOutcome::Edited);
    assert_eq!(doc.text(), "let x = (\"value\");");
    assert_eq!(doc.selected_text(), "value");

    // Undo unwraps one layer at a time while preserving the selection.
    assert!(doc.undo());
    assert_eq!(doc.text(), "let x = (value);");
    assert_eq!(doc.selected_text(), "value");
    assert!(doc.undo());
    assert_eq!(doc.text(), "let x = value;");
    assert_eq!(doc.selected_text(), "value");

    assert!(doc.redo());
    assert_eq!(doc.text(), "let x = (value);");
    assert_eq!(doc.selected_text(), "value");
}

#[test]
fn auto_close_enter_expands_empty_bracket_block_and_leaves_quotes_inline() {
    let mut doc = Document::from_text("    if ready ");
    doc.place(doc.len_chars(), false);
    doc.type_text("{", true);
    assert_eq!(doc.text(), "    if ready {}");
    assert_eq!(doc.caret(), 14);

    doc.insert_newline_with_auto_close(true);
    assert_eq!(doc.text(), "    if ready {\n        \n    }");
    assert_eq!(doc.caret_line_col(), (1, 8));

    doc.type_text("run", true);
    doc.type_text("(", true);
    doc.type_text(")", true);
    doc.type_text(";", true);
    assert_eq!(doc.text(), "    if ready {\n        run();\n    }");

    // Quotes do not add extra block indentation on Enter.
    let mut qdoc = Document::from_text("");
    qdoc.type_text("\"", true);
    qdoc.insert_newline_with_auto_close(true);
    assert_eq!(qdoc.text(), "\"\n\"");
    assert_eq!(qdoc.caret_line_col(), (1, 0));
}

#[test]
fn auto_close_triple_quotes_and_fences_type_naturally() {
    let mut doc = Document::from_text("");
    for _ in 0..3 {
        doc.type_text("`", true);
    }
    assert_eq!(doc.text(), "```");
    assert_eq!(doc.caret(), 3);
    doc.insert_at_caret("rust\n");
    for _ in 0..3 {
        doc.type_text("`", true);
    }
    assert_eq!(doc.text(), "```rust\n```");
}
