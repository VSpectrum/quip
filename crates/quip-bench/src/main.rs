//! Times the work a keystroke, navigation, viewport lookup, and an open do,
//! across file sizes and languages, and enforces the < 1% CPU budget.
//!
//! CPU percent is one core: `milliseconds * repeats_per_second / 10`.
//! A value under 1 means that steady rate stays under 1% CPU.

use std::time::Instant;

use quip_core::Document;
use quip_syntax::{HighlightSpan, SyntaxEngine};

pub const SIZES: &[usize] = &[4_000, 64_000, 256_000, 1_000_000];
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

            let open = time(|| {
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

            let tree = time(|| {
                syntax.syntax_tree(language, &source).expect("tree");
            });
            record(&mut results, print_csv, "syntax_tree", language, len, tree);
        }
    }
    results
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
