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
//!
//! Not ignored: `bp_holds_its_term_ids_and_24_bytes_a_document_at_any_thread_count`, BP's heap
//! against what `search_index::merge::budget::merge_bytes` reserves for it.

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

/// One indexed field, its terms' postings in memory.
struct Src {
    max_doc: u32,
    terms: Vec<(Vec<u8>, Vec<u32>)>,
}
struct Terms<'a> {
    terms: &'a [(Vec<u8>, Vec<u32>)],
    next: usize,
    p: Post<'a>,
}
struct Post<'a> {
    docs: &'a [u32],
    at: usize,
}
impl search_codec::PostingsSource for Post<'_> {
    fn next_doc(&mut self) -> u32 {
        let d = self.docs.get(self.at).copied().unwrap_or(NO_MORE_DOCS);
        self.at += 1;
        d
    }
    fn freq(&mut self) -> u32 {
        1
    }
    fn next_position(&mut self) -> u32 {
        0
    }
}
impl search_codec::TermsSource for Terms<'_> {
    fn next_term(&mut self) -> search_codec::Result<Option<&[u8]>> {
        let Some((t, docs)) = self.terms.get(self.next) else { return Ok(None) };
        self.next += 1;
        self.p = Post { docs, at: 0 };
        Ok(Some(t))
    }
    fn postings(&mut self) -> search_codec::Result<&mut dyn search_codec::PostingsSource> {
        Ok(&mut self.p)
    }
}
impl SegmentSource for Src {
    fn segment_id(&self) -> [u8; 16] {
        [0; 16]
    }
    fn max_doc(&self) -> u32 {
        self.max_doc
    }
    fn field_infos(&self) -> Vec<search_codec::FieldInfo> {
        vec![search_codec::FieldInfo { index: search_codec::IndexOptions::Docs, ..search_codec::FieldInfo::new(0, "f") }]
    }
    fn terms(&self, field: u32) -> search_codec::Result<Option<Box<dyn search_codec::TermsSource + '_>>> {
        Ok((field == 0).then(|| -> Box<dyn search_codec::TermsSource + '_> { Box::new(Terms { terms: &self.terms, next: 0, p: Post { docs: &[], at: 0 } }) }))
    }
    fn norms(&self, _: u32) -> search_codec::Result<Option<search_codec::NormsIter<'_>>> {
        Ok(None)
    }
    fn doc_values(&self, _: u32) -> search_codec::Result<Option<search_codec::DocValuesSource<'_>>> {
        Ok(None)
    }
    fn points(&self, _: u32) -> search_codec::Result<Option<Box<dyn search_codec::BytesSource + '_>>> {
        Ok(None)
    }
    fn vectors(&self, _: u32) -> search_codec::Result<Option<Box<dyn search_codec::BytesSource + '_>>> {
        Ok(None)
    }
    fn stored(&self, _: u32, _: &mut Vec<u8>) -> search_codec::Result<()> {
        Ok(())
    }
}

/// `merge_bytes` counts BP's phase as its term ids (4 bytes a kept posting) plus 24 bytes a
/// document: offsets 4, unit starts 4, the order 4, the bias scratch 12 for all threads together.
#[test]
fn bp_holds_its_term_ids_and_24_bytes_a_document_at_any_thread_count() {
    let n = 1u32 << 18;
    let mut s = 0x2545_f491_4f6c_dd1du64;
    let mut rnd = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    // 16 terms, each in about a quarter of the docs: about 4 kept postings a doc.
    let terms: Vec<(Vec<u8>, Vec<u32>)> = (0..16).map(|t| (format!("t{t:02}").into_bytes(), (0..n).filter(|_| rnd() % 4 == 0).collect())).collect();
    let kept: usize = terms.iter().map(|t| t.1.len()).sum();
    let src = Src { max_doc: n, terms };
    for threads in [1usize, 8] {
        let base = LIVE.load(Ordering::Relaxed);
        PEAK.store(base, Ordering::Relaxed);
        let map = bp_reorder(&src, &BpOptions { threads, ..BpOptions::default() }).unwrap().expect("reordering expected");
        drop(map);
        let beside = (PEAK.load(Ordering::Relaxed) - base - 4 * kept) as f64 / n as f64;
        assert!(beside <= 24.5, "{threads} threads: {beside:.2} bytes a document beside the term ids");
    }
}
