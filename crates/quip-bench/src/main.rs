//! Times the work a keystroke and an open do, for a few file sizes and languages.
//!
//! CPU percent is one core: `milliseconds * repeats_per_second / 10`.
//! A value under 1 means that steady rate stays under 1% CPU.

use std::time::Instant;

use quip_core::Document;
use quip_syntax::SyntaxEngine;

const SIZES: &[usize] = &[4_000, 64_000, 256_000, 1_000_000];

fn main() {
    let mut syntax = SyntaxEngine::new().expect("grammars");
    println!("op,language,bytes,median_us,at_8_keys_per_sec_cpu_pct");
    for &bytes in SIZES {
        for language in ["plain", "rust", "python"] {
            let source = generate(language, bytes);
            let open = time(|| {
                let doc = Document::from_text(&source);
                let _ = doc.max_display_columns();
            });
            report("open+columns", language, source.len(), open);

            let mut doc = Document::from_text(&source);
            let columns = time(|| {
                let _ = doc.max_display_columns();
            });
            report("columns", language, source.len(), columns);

            let mut typing = Vec::new();
            let end = doc.len_chars();
            doc.place(end, false);
            for _ in 0..24 {
                let started = Instant::now();
                doc.insert_at_caret("x");
                let _ = doc.max_display_columns();
                typing.push(started.elapsed().as_micros());
            }
            report("type+columns", language, source.len(), median(&mut typing));

            if language == "plain" {
                continue;
            }
            let highlight = repeat(5, || {
                syntax.highlight(language, &source).expect("highlight");
            });
            report("highlight", language, source.len(), highlight);

            let mut changed = source.clone();
            changed.push('\n');
            let rehighlight = repeat(5, || {
                syntax.highlight(language, &changed).expect("highlight");
            });
            report("rehighlight", language, changed.len(), rehighlight);

            if source.len() <= 256_000 {
                let tree = time(|| {
                    syntax.syntax_tree(language, &source).expect("tree");
                });
                report("syntax_tree", language, source.len(), tree);
            }
        }
    }
}

fn generate(language: &str, bytes: usize) -> String {
    let mut out = String::new();
    let mut index = 0usize;
    while out.len() < bytes {
        let chunk = match language {
            "rust" => format!("fn f{index}() {{\n    let value = \"{index}\";\n    println!(\"{{}}\", value);\n}}\n"),
            "python" => format!("def f{index}():\n    value = \"{index}\"\n    return value\n\n"),
            _ => format!("line {index} the quick brown fox jumps over the lazy dog\n"),
        };
        out.push_str(&chunk);
        index += 1;
    }
    out.truncate(bytes);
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

fn report(op: &str, language: &str, bytes: usize, micros: u128) {
    let cpu = micros as f64 * 8.0 / 10_000.0;
    println!("{op},{language},{bytes},{micros},{cpu:.2}");
}
