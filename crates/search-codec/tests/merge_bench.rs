//! Merge benchmark over real segment files (ignored by default):
//!
//! ```sh
//! ROLL_BENCH_SEGMENTS=<dir with .seg files> cargo test -p search-codec --release \
//!     --test merge_bench -- --ignored --nocapture
//! ```
//!
//! Merges every segment in the directory the way a shard does (BP reordering, then writing the
//! remapped source), several times, and prints the median time of each phase: BP's doc map,
//! writing the reordered segment, and writing the plain merge for comparison. A `search-dev`
//! data directory keeps its segment files under `cache/seg/`. It also prints the postings BP
//! keeps and the most heap BP held above what was allocated before it started (the forward
//! index, its arrays and the doc map). `ROLL_BENCH_BP_ONLY=1` skips the writes;
//! `ROLL_BENCH_FORWARD_ONLY=1` times BP's forward index (its two passes over the postings) and
//! one partition's counts, with no swap iterations and no recursion.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use search_codec::{BpOptions, MergeInput, MergeSource, NO_MORE_DOCS, RemappedSource, SegmentReader, SegmentSource, Slice, WriteOptions, bp_reorder, write_segment_with};

/// The system allocator, counting the bytes live and the most live since the last reset.
struct Peak;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(n: usize) {
    let now = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() { grew(new_size - layout.size()) } else { LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed); }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Peak = Peak;

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

/// The postings BP keeps with `opts` (terms in at least `min_doc_freq` docs).
fn kept_postings(src: &dyn SegmentSource, opts: &BpOptions) -> u64 {
    let mut n = 0u64;
    for f in src.field_infos().iter().filter(|f| f.index.is_indexed()) {
        let Some(mut terms) = src.terms_docs_only(f.number).unwrap() else { continue };
        while terms.next_term_min_doc_freq(u64::from(opts.min_doc_freq)).unwrap().is_some() {
            let p = terms.postings().unwrap();
            let mut df = 0u64;
            while p.next_doc() != NO_MORE_DOCS {
                df += 1;
            }
            if df >= u64::from(opts.min_doc_freq) {
                n += df;
            }
        }
    }
    n
}

#[test]
#[ignore]
fn bench_merge_files() {
    let Some(dir) = std::env::var_os("ROLL_BENCH_SEGMENTS") else {
        eprintln!("ROLL_BENCH_SEGMENTS is not set");
        return;
    };
    let reps: usize = std::env::var("ROLL_BENCH_REPS").ok().and_then(|r| r.parse().ok()).unwrap_or(5);
    let bp_only = std::env::var_os("ROLL_BENCH_BP_ONLY").is_some();
    let mut paths: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "seg")).collect();
    paths.sort();
    let readers: Vec<SegmentReader> = paths.iter().map(|p| SegmentReader::open(Slice::map_file(p).unwrap()).unwrap()).collect();
    let docs: u64 = readers.iter().map(|r| r.max_doc() as u64).sum();
    let source = || MergeSource::new(readers.iter().map(|r| MergeInput { reader: r.clone(), live: None }).collect(), [7; 16]).unwrap();
    let kept = kept_postings(&source(), &BpOptions::default());
    // No budget in the way: the bench measures what BP holds.
    let mut bp_opts = BpOptions { ram_budget_bytes: usize::MAX / 2, ..BpOptions::default() };
    if std::env::var_os("ROLL_BENCH_FORWARD_ONLY").is_some() {
        (bp_opts.max_iters, bp_opts.min_partition_size) = (0, (docs / 2) as usize);
    }
    let opts = WriteOptions::default();
    let (mut bp, mut remapped, mut plain, mut peaks) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut bytes = (0, 0);
    for _ in 0..reps {
        let ms = source();
        let base = LIVE.load(Ordering::Relaxed);
        PEAK.store(base, Ordering::Relaxed);
        let t = Instant::now();
        let map = bp_reorder(&ms, &bp_opts).unwrap();
        bp.push(t.elapsed());
        peaks.push(PEAK.load(Ordering::Relaxed) - base);
        if bp_only {
            continue;
        }
        let map = map.expect("BP found nothing to reorder");
        let t = Instant::now();
        let r = RemappedSource::new(&ms, map, None).unwrap();
        let mut out = Vec::new();
        write_segment_with(&r, &mut out, &opts).unwrap();
        remapped.push(t.elapsed());
        let t = Instant::now();
        let mut plain_out = Vec::new();
        write_segment_with(&source(), &mut plain_out, &opts).unwrap();
        plain.push(t.elapsed());
        bytes = (out.len(), plain_out.len());
    }
    let mib = |b: usize| b as f64 / (1 << 20) as f64;
    eprintln!(
        "{} segments, {docs} docs, {kept} kept postings ({:.1} a doc): bp {:?} (all: {bp:?}), bp peak heap {:.1} MiB ({:.2} bytes a kept posting, max of {} runs)",
        readers.len(),
        kept as f64 / docs as f64,
        median(bp.clone()),
        mib(*peaks.iter().max().unwrap()),
        *peaks.iter().max().unwrap() as f64 / kept as f64,
        peaks.len(),
    );
    if !bp_only {
        eprintln!("write reordered {:?} ({} bytes), plain merge {:?} ({} bytes)", median(remapped), bytes.0, median(plain), bytes.1);
    }
}
