//! Times the work a keystroke, navigation, viewport lookup, and an open do,
//! across file sizes and languages, and enforces the < 1% CPU budget.
//!
//! CPU percent is one core: `milliseconds * repeats_per_second / 10`.
//! A value under 1 means that steady rate stays under 1% CPU.

use std::fs;
use std::time::Instant;

use quip_core::Document;
use quip_project::{fuzzy, make_fixture, FileTree};
use quip_syntax::{HighlightSpan, SyntaxEngine};

pub const SIZES: &[usize] = &[4_000, 64_000, 256_000, 1_000_000];
pub const WORKSPACE_FILES: &[usize] = &[50, 500, 2_000, 4_000];
pub const LANGUAGES: &[&str] = &["plain", "rust", "python", "json", "markdown", "unicode"];
pub const MAX_CPU_PCT: f64 = 1.0;

#[derive(Clone, Debug)]
pub struct Sample {
    pub op: &'static str,
    pub language: &'static str,
    pub bytes: usize,
    pub median_us: u128,
    pub cpu_pct: f64,
}

fn main() {
    let samples = run_suite(true);
    let failures: Vec<&Sample> = samples
        .iter()
        .filter(|sample| sample.cpu_pct >= MAX_CPU_PCT)
        .collect();
    if !failures.is_empty() {
        eprintln!(
            "\nERROR: {} benchmark metric(s) exceeded the {:.2}% CPU budget:",
            failures.len(),
            MAX_CPU_PCT
        );
        for fail in failures {
            eprintln!(
                "  - {},{},{} bytes: {} us ({:.2}% CPU >= {:.2}%)",
                fail.op, fail.language, fail.bytes, fail.median_us, fail.cpu_pct, MAX_CPU_PCT
            );
        }
        std::process::exit(1);
    }
}

pub fn run_suite(print_csv: bool) -> Vec<Sample> {
    let mut syntax = SyntaxEngine::new().expect("grammars");
    let mut results = Vec::new();
    if print_csv {
        println!("op,language,bytes,median_us,at_8_keys_per_sec_cpu_pct");
    }

    // Warm up allocator and worker pool before timed measurements.
    let warmup_src = generate("rust", 512_000);
    let _ = Document::from_text(&warmup_src);

    for &bytes in SIZES {
        for &language in LANGUAGES {
            let source = generate(language, bytes);
            let len = source.len();

            let open = repeat(5, || {
                let doc = Document::from_text(&source);
                let _ = doc.max_display_columns();
            });
            record(&mut results, print_csv, "open+columns", language, len, open);

            let mut doc = Document::from_text(&source);
            let columns = time(|| {
                let _ = doc.max_display_columns();
            });
            record(&mut results, print_csv, "columns", language, len, columns);

            let mut typing = Vec::new();
            let end = doc.len_chars();
            doc.place(end, false);
            for _ in 0..24 {
                let started = Instant::now();
                doc.insert_at_caret("x");
                let _ = doc.max_display_columns();
                typing.push(started.elapsed().as_micros());
            }
            record(
                &mut results,
                print_csv,
                "type+columns",
                language,
                len,
                median(&mut typing),
            );

            let mut typing_mid = Vec::new();
            let mid = doc.len_chars() / 2;
            doc.place(mid, false);
            for _ in 0..24 {
                let started = Instant::now();
                doc.insert_at_caret("m");
                let _ = doc.max_display_columns();
                typing_mid.push(started.elapsed().as_micros());
            }
            record(
                &mut results,
                print_csv,
                "type_mid+columns",
                language,
                len,
                median(&mut typing_mid),
            );

            let mut backspaces = Vec::new();
            for _ in 0..24 {
                let started = Instant::now();
                doc.backspace();
                let _ = doc.max_display_columns();
                backspaces.push(started.elapsed().as_micros());
            }
            record(
                &mut results,
                print_csv,
                "backspace+columns",
                language,
                len,
                median(&mut backspaces),
            );

            let undo_redo = repeat(9, || {
                doc.undo();
                doc.redo();
            });
            record(&mut results, print_csv, "undo+redo", language, len, undo_redo);

            let nav = repeat(15, || {
                doc.move_word_left(false);
                doc.move_word_right(true);
                doc.move_down(false);
                doc.move_line_end(false);
                let _ = doc.lsp_position(doc.caret());
            });
            record(&mut results, print_csv, "nav+word+lsp_pos", language, len, nav);

            let mut wrap_prefix = Vec::new();
            let wrap_build = repeat(7, || {
                doc.wrapped_line_prefix(48, &mut wrap_prefix);
                std::hint::black_box(wrap_prefix.len());
            });
            record(
                &mut results,
                print_csv,
                "word_wrap_prefix",
                language,
                len,
                wrap_build,
            );

            let caret_line = doc.line_of(doc.caret());
            let wrap_line_update = repeat(15, || {
                std::hint::black_box(doc.wrapped_rows_for_line(caret_line, 48));
            });
            record(
                &mut results,
                print_csv,
                "word_wrap_line",
                language,
                len,
                wrap_line_update,
            );

            let has_grammar = matches!(language, "rust" | "python");
            let mut spans: Vec<HighlightSpan> = Vec::new();
            if has_grammar {
                syntax
                    .highlight_into(language, &source, &mut spans)
                    .expect("highlight");
            }
            let mid_line = (doc.line_count() / 2).saturating_sub(22);
            let end_line = (mid_line + 45).min(doc.line_count());
            let viewport_us = repeat(9, || {
                let mut total_sections = 0usize;
                for line in mid_line..end_line {
                    let content = doc.line(line);
                    let line_byte = doc.line_byte(line);
                    let line_byte_end = line_byte + content.len();
                    let first_span = spans.partition_point(|s| s.end_byte <= line_byte);
                    for span in &spans[first_span..] {
                        if span.start_byte >= line_byte_end {
                            break;
                        }
                        total_sections += 1;
                    }
                }
                std::hint::black_box(total_sections);
            });
            record(
                &mut results,
                print_csv,
                "viewport_45_lines",
                language,
                len,
                viewport_us,
            );

            if !has_grammar {
                continue;
            }
            let highlight = repeat(5, || {
                syntax.highlight(language, &source).expect("highlight");
            });
            record(&mut results, print_csv, "highlight", language, len, highlight);

            let mut changed = source.clone();
            changed.push('\n');
            let rehighlight = repeat(5, || {
                syntax.highlight(language, &changed).expect("highlight");
            });
            record(
                &mut results,
                print_csv,
                "rehighlight",
                language,
                changed.len(),
                rehighlight,
            );

            let tree = repeat(5, || {
                syntax.syntax_tree(language, &source).expect("tree");
            });
            record(&mut results, print_csv, "syntax_tree", language, len, tree);
        }
    }

    run_workspace_benchmarks(&mut results, print_csv);
    results
}

fn run_workspace_benchmarks(results: &mut Vec<Sample>, print_csv: bool) {
    for &file_count in WORKSPACE_FILES {
        let root = std::env::temp_dir().join(format!(
            "quip-bench-ws-{file_count}-{}",
            std::process::id()
        ));
        make_fixture(&root, file_count).expect("workspace fixture");

        let open_us = repeat(7, || {
            let mut tree = FileTree::new(&root, false);
            std::hint::black_box(tree.rows().len());
        });
        record(results, print_csv, "tree_open", "workspace", file_count, open_us);

        let mut tree = FileTree::new(&root, false);
        let _ = tree.rows();
        let pkg = root.join("pkg_000");
        let module = pkg.join("mod_000");
        // Warm cached directory listing once, then benchmark interactive expand/collapse rebuilds.
        tree.expand(&pkg);
        tree.expand(&module);
        let _ = tree.rows();

        let toggle_us = repeat(15, || {
            tree.toggle(&pkg);
            std::hint::black_box(tree.rows().len());
            tree.toggle(&pkg);
            std::hint::black_box(tree.rows().len());
        });
        record(
            results,
            print_csv,
            "tree_expand_collapse",
            "workspace",
            file_count,
            toggle_us,
        );

        tree.expand_all(64);
        let _ = tree.rows();
        let cached_rows_us = repeat(15, || {
            std::hint::black_box(tree.rows().len());
        });
        record(
            results,
            print_csv,
            "tree_cached_rows",
            "workspace",
            file_count,
            cached_rows_us,
        );

        let last_idx = file_count.saturating_sub(1);
        let last_folder = last_idx / 20;
        let deep_target = root
            .join(format!("pkg_{:03}", last_folder / 10))
            .join(format!("mod_{:03}", last_folder % 10))
            .join(format!("file_{last_idx:05}.rs"));
        let _ = tree.reveal(&deep_target);
        let reveal_us = repeat(11, || {
            tree.collapse_all();
            std::hint::black_box(tree.reveal(&deep_target));
        });
        record(results, print_csv, "tree_reveal", "workspace", file_count, reveal_us);

        let labels: Vec<String> = quip_project::list_files(&root, file_count + 16, false)
            .into_iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .map(|rel| rel.display().to_string())
                    .unwrap_or_else(|_| p.display().to_string())
            })
            .collect();
        let query = format!("file_{:05}", file_count / 2);
        let fuzzy_us = repeat(9, || {
            let hits = fuzzy::filter_labels(labels.iter().map(String::as_str), &query, 80);
            std::hint::black_box(hits.len());
        });
        record(
            results,
            print_csv,
            "palette_fuzzy_filter",
            "workspace",
            file_count,
            fuzzy_us,
        );

        let _ = fs::remove_dir_all(&root);
    }
}

fn generate(language: &str, bytes: usize) -> String {
    let mut out = String::with_capacity(bytes + 128);
    let mut index = 0usize;
    while out.len() < bytes {
        let chunk = match language {
            "rust" => format!(
                "fn f{index}() {{\n    let value = \"{index}\";\n    println!(\"{{}}\", value);\n}}\n"
            ),
            "python" => format!(
                "def f{index}():\n    value = \"{index}\"\n    return value\n\n"
            ),
            "json" => format!(
                "  {{\"id\": {index}, \"name\": \"item_{index}\", \"active\": true, \"tags\": [\"a\", \"b\"]}},\n"
            ),
            "markdown" => format!(
                "## Section {index}\n\nThe quick brown fox jumps over the *lazy* dog with `code_{index}`.\n\n"
            ),
            "unicode" => format!(
                "line {index} café naïve résumé 🚀✨🔥 こんにちは世界 αβγδε\n"
            ),
            _ => format!("line {index} the quick brown fox jumps over the lazy dog\n"),
        };
        out.push_str(&chunk);
        index += 1;
    }
    out.truncate(out.floor_char_boundary(bytes.min(out.len())));
    out
}

fn time(mut body: impl FnMut()) -> u128 {
    let started = Instant::now();
    body();
    started.elapsed().as_micros()
}

fn repeat(count: usize, mut body: impl FnMut()) -> u128 {
    let mut samples = Vec::with_capacity(count);
    for _ in 0..count {
        samples.push(time(&mut body));
    }
    median(&mut samples)
}

fn median(samples: &mut [u128]) -> u128 {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn record(
    results: &mut Vec<Sample>,
    print_csv: bool,
    op: &'static str,
    language: &'static str,
    bytes: usize,
    micros: u128,
) {
    let cpu = micros as f64 * 8.0 / 10_000.0;
    if print_csv {
        println!("{op},{language},{bytes},{micros},{cpu:.2}");
    }
    results.push(Sample {
        op,
        language,
        bytes,
        median_us: micros,
        cpu_pct: cpu,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_benchmarks_stay_under_one_percent_cpu() {
        let samples = run_suite(true);
        let failures: Vec<&Sample> = samples
            .iter()
            .filter(|s| s.cpu_pct >= MAX_CPU_PCT)
            .collect();
        assert!(
            failures.is_empty(),
            "Benchmark metrics exceeded {:.2}% CPU budget: {:#?}",
            MAX_CPU_PCT,
            failures
        );
    }
}
