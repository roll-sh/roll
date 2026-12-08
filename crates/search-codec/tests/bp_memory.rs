//! BP holds what a merge reserves for it: `search_index::merge::budget::merge_bytes` counts BP's
//! phase as its term ids (4 bytes a kept posting) plus 24 bytes a document (offsets 4, unit
//! starts 4, the order 4, the bias scratch 12 for all threads together), at 1 thread and at 8.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use search_codec::Result;
use search_codec::info::{FieldInfo, IndexOptions};
use search_codec::source::{BytesSource, DocValuesSource, NormsIter, PostingsSource, SegmentSource, TermsSource};
use search_codec::{BpOptions, NO_MORE_DOCS, bp_reorder};

struct Peak;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
fn grew(n: usize) {
    let now = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(now, Ordering::Relaxed);
}
unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        grew(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        grew(l.size());
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if n > l.size() { grew(n - l.size()) } else { LIVE.fetch_sub(l.size() - n, Ordering::Relaxed); }
        unsafe { System.realloc(p, l, n) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Peak = Peak;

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
impl PostingsSource for Post<'_> {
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
impl TermsSource for Terms<'_> {
    fn next_term(&mut self) -> Result<Option<&[u8]>> {
        let Some((t, docs)) = self.terms.get(self.next) else { return Ok(None) };
        self.next += 1;
        self.p = Post { docs, at: 0 };
        Ok(Some(t))
    }
    fn postings(&mut self) -> Result<&mut dyn PostingsSource> {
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
    fn field_infos(&self) -> Vec<FieldInfo> {
        vec![FieldInfo { index: IndexOptions::Docs, ..FieldInfo::new(0, "f") }]
    }
    fn terms(&self, field: u32) -> Result<Option<Box<dyn TermsSource + '_>>> {
        Ok((field == 0).then(|| -> Box<dyn TermsSource + '_> { Box::new(Terms { terms: &self.terms, next: 0, p: Post { docs: &[], at: 0 } }) }))
    }
    fn norms(&self, _: u32) -> Result<Option<NormsIter<'_>>> {
        Ok(None)
    }
    fn doc_values(&self, _: u32) -> Result<Option<DocValuesSource<'_>>> {
        Ok(None)
    }
    fn points(&self, _: u32) -> Result<Option<Box<dyn BytesSource + '_>>> {
        Ok(None)
    }
    fn vectors(&self, _: u32) -> Result<Option<Box<dyn BytesSource + '_>>> {
        Ok(None)
    }
    fn stored(&self, _: u32, _: &mut Vec<u8>) -> Result<()> {
        Ok(())
    }
}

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
