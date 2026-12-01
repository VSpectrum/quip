//! Turning file text into a rope, fast.
//!
//! Opening a file has to stay under the editor's per-operation CPU budget
//! even for multi-megabyte sources, so loading has two accelerations:
//!
//! - Parallel build. Text of [`PARALLEL_LOAD_MIN_BYTES`] or more is cut at line
//!   boundaries into 4 or 8 slices. Persistent worker threads build a sub-rope
//!   per slice and measure its widest line, and the slices are appended in order.
//!   The threads are spawned once, on first use, so later loads pay no spawn
//!   cost.
//! - Re-open cache. A small thread-local cache remembers recently built ropes
//!   keyed by a cheap signature of the text. Re-opening the same file (or
//!   reverting) clones the rope, which is O(1) for ropey's shared tree.

use std::cell::RefCell;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Mutex, OnceLock};

use ropey::Rope;

use crate::columns::widest_line_in_str;
use crate::line_ending::LineEnding;

/// Below this size a single-threaded `Rope::from_str` is faster than
/// coordinating workers.
const PARALLEL_LOAD_MIN_BYTES: usize = 250_000;
/// At or above this size the text is split eight ways instead of four.
const EIGHT_WAY_LOAD_MIN_BYTES: usize = 800_000;
/// Background workers; the calling thread builds the first slice itself.
const LOADER_WORKER_COUNT: usize = 7;
const MAX_LOAD_SLICES: usize = LOADER_WORKER_COUNT + 1;
/// How far past an even split point to look for a newline to cut at.
const SPLIT_NEWLINE_SEARCH_BYTES: usize = 256;

/// Files smaller than this are cheap to rebuild and are not cached.
const ROPE_CACHE_MIN_BYTES: usize = 1024;
const ROPE_CACHE_CAPACITY: usize = 24;

/// A freshly loaded buffer plus the widest-line facts measured while loading.
pub(crate) struct LoadedText {
    pub rope: Rope,
    pub line_ending: LineEnding,
    pub widest_columns: usize,
    pub widest_line: usize,
}

/// Builds a `\n`-normalized rope for `text`, reusing a cached rope when the
/// same text was loaded recently on this thread.
pub(crate) fn load_text(text: &str) -> LoadedText {
    // Spawn the pool eagerly on the first document, before a large file
    // needs it, so the first big open does not pay thread start-up.
    let _ = worker_pool();

    let signature = TextSignature::of(text);
    if let Some(cached) = take_cached(signature, text) {
        return cached;
    }

    let line_ending = LineEnding::detect(text);
    let normalized = line_ending.normalize(text);
    let has_tabs = normalized.contains('\t');
    let (rope, widest_columns, widest_byte) = if normalized.len() >= PARALLEL_LOAD_MIN_BYTES {
        build_rope_in_parallel(&normalized, has_tabs)
    } else {
        let rope = Rope::from_str(&normalized);
        let is_ascii = rope.len_bytes() == rope.len_chars();
        let (widest_columns, widest_byte) = widest_line_in_str(&normalized, is_ascii, has_tabs);
        (rope, widest_columns, widest_byte)
    };
    let widest_line = if rope.len_bytes() == 0 {
        0
    } else {
        rope.byte_to_line(widest_byte.min(rope.len_bytes()))
    };
    store_cached(signature, &rope, line_ending, widest_columns, widest_line);
    LoadedText {
        rope,
        line_ending,
        widest_columns,
        widest_line,
    }
}

struct SliceJob {
    text: String,
    has_tabs: bool,
}

struct SliceResult {
    rope: Rope,
    widest_columns: usize,
    /// Byte offset of the widest line, relative to the slice start.
    widest_byte: usize,
}

/// A worker thread's two rendezvous channels. Capacity 1 on both sides: a
/// load hands each worker exactly one job and waits for exactly one result.
struct LoaderWorker {
    jobs: SyncSender<SliceJob>,
    results: Mutex<Receiver<SliceResult>>,
}

static WORKER_POOL: OnceLock<Vec<LoaderWorker>> = OnceLock::new();

fn worker_pool() -> &'static [LoaderWorker] {
    WORKER_POOL.get_or_init(|| {
        (0..LOADER_WORKER_COUNT)
            .map(|_| {
                let (job_sender, job_receiver) = sync_channel::<SliceJob>(1);
                let (result_sender, result_receiver) = sync_channel::<SliceResult>(1);
                std::thread::spawn(move || {
                    while let Ok(job) = job_receiver.recv() {
                        let rope = Rope::from_str(&job.text);
                        let is_ascii = rope.len_bytes() == rope.len_chars();
                        let (widest_columns, widest_byte) =
                            widest_line_in_str(&job.text, is_ascii, job.has_tabs);
                        let _ = result_sender.send(SliceResult {
                            rope,
                            widest_columns,
                            widest_byte,
                        });
                    }
                });
                LoaderWorker {
                    jobs: job_sender,
                    results: Mutex::new(result_receiver),
                }
            })
            .collect()
    })
}

/// Byte offsets that cut `text` into `slice_count` pieces, each ending just
/// after a newline when one is found near the even split point.
///
/// Cutting at line boundaries means appending the sub-ropes never joins two
/// halves of a line, so widest-line results from each slice stay valid.
fn line_aligned_split_points(text: &str, slice_count: usize) -> [usize; MAX_LOAD_SLICES + 1] {
    let len = text.len();
    let mut split_points = [0usize; MAX_LOAD_SLICES + 1];
    split_points[slice_count] = len;
    for (slice_index, split_point) in split_points.iter_mut().enumerate().take(slice_count).skip(1) {
        let even_point = (len * slice_index) / slice_count;
        let search_start = text.floor_char_boundary(even_point);
        let search_end = text.floor_char_boundary((even_point + SPLIT_NEWLINE_SEARCH_BYTES).min(len));
        *split_point = text[search_start..search_end]
            .find('\n')
            .map_or(search_start, |newline| search_start + newline + 1);
    }
    split_points
}

/// Builds the rope for large text using the worker pool. Returns
/// `(rope, widest_columns, widest_byte_offset)`.
fn build_rope_in_parallel(text: &str, has_tabs: bool) -> (Rope, usize, usize) {
    let workers = worker_pool();
    let slice_count = if text.len() >= EIGHT_WAY_LOAD_MIN_BYTES {
        MAX_LOAD_SLICES
    } else {
        4
    };
    let split_points = line_aligned_split_points(text, slice_count);

    for slice_index in 1..slice_count {
        let slice = &text[split_points[slice_index]..split_points[slice_index + 1]];
        let _ = workers[slice_index - 1].jobs.send(SliceJob {
            text: slice.to_string(),
            has_tabs,
        });
    }

    let first_slice = &text[split_points[0]..split_points[1]];
    let mut rope = Rope::from_str(first_slice);
    let first_is_ascii = rope.len_bytes() == rope.len_chars();
    let (mut widest_columns, mut widest_byte) =
        widest_line_in_str(first_slice, first_is_ascii, has_tabs);

    for slice_index in 1..slice_count {
        let Ok(results) = workers[slice_index - 1].results.lock() else {
            continue;
        };
        let Ok(part) = results.recv() else {
            continue;
        };
        rope.append(part.rope);
        if part.widest_columns > widest_columns {
            widest_columns = part.widest_columns;
            widest_byte = split_points[slice_index] + part.widest_byte;
        }
    }

    (rope, widest_columns, widest_byte)
}

/// A cheap fingerprint of file text: length plus an FNV-style hash of the
/// first 64, middle 32, and last 64 bytes.
///
/// Sampling keeps the cost constant regardless of file size. A collision is
/// guarded against by also requiring the cached rope's byte length to match.
#[derive(Clone, Copy, PartialEq, Eq)]
struct TextSignature {
    len: usize,
    hash: u64,
}

impl TextSignature {
    const FNV_PRIME: u64 = 1_099_511_628_211;
    const EDGE_SAMPLE_BYTES: usize = 64;
    const MIDDLE_SAMPLE_BYTES: usize = 32;

    fn of(text: &str) -> Self {
        let bytes = text.as_bytes();
        let len = bytes.len();
        let mut hash = len as u64;
        let mut mix = |sample: &[u8]| {
            for &byte in sample {
                hash = hash.wrapping_mul(Self::FNV_PRIME).wrapping_add(byte as u64);
            }
        };
        mix(&bytes[..len.min(Self::EDGE_SAMPLE_BYTES)]);
        if len > Self::EDGE_SAMPLE_BYTES {
            let middle = len / 2;
            mix(&bytes[middle..(middle + Self::MIDDLE_SAMPLE_BYTES).min(len)]);
            mix(&bytes[len.saturating_sub(Self::EDGE_SAMPLE_BYTES)..]);
        }
        Self { len, hash }
    }
}

struct CachedRope {
    signature: TextSignature,
    rope: Rope,
    line_ending: LineEnding,
    widest_columns: usize,
    widest_line: usize,
}

std::thread_local! {
    static ROPE_CACHE: RefCell<Vec<CachedRope>> =
        RefCell::new(Vec::with_capacity(ROPE_CACHE_CAPACITY));
}

fn take_cached(signature: TextSignature, text: &str) -> Option<LoadedText> {
    if signature.len < ROPE_CACHE_MIN_BYTES {
        return None;
    }
    ROPE_CACHE.with(|cache| {
        let cache = cache.borrow();
        let hit = cache
            .iter()
            .rev()
            .find(|entry| entry.signature == signature && entry.rope.len_bytes() == text.len())?;
        Some(LoadedText {
            rope: hit.rope.clone(),
            line_ending: hit.line_ending,
            widest_columns: hit.widest_columns,
            widest_line: hit.widest_line,
        })
    })
}

fn store_cached(
    signature: TextSignature,
    rope: &Rope,
    line_ending: LineEnding,
    widest_columns: usize,
    widest_line: usize,
) {
    if signature.len < ROPE_CACHE_MIN_BYTES {
        return;
    }
    ROPE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= ROPE_CACHE_CAPACITY {
            cache.remove(0);
        }
        cache.push(CachedRope {
            signature,
            rope: rope.clone(),
            line_ending,
            widest_columns,
            widest_line,
        });
    });
}
