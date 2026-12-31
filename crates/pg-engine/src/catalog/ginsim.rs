//! GIN indexes' sizes (access/gin): the pages a build lays out (ginbuild: the entries
//! accumulated, sorted, and inserted in order; each key's heap TIDs as a compressed
//! posting list in its entry tuple, or a posting tree when that doesn't fit), and the
//! fast-update pending list rows inserted later go to (ginHeapTupleFastInsert).

use super::heapsim::{BLCKSZ, maxalign};
use crate::error::Result;

const PAGE_HEADER: usize = 24;
/// GinPageOpaqueData.
const OPAQUE: usize = 8;
const ITEM_ID: usize = 4;
/// GinMaxItemSize.
const MAX_ITEM_SIZE: usize = 2712;
/// The memory one index's model may take, its keys and their TIDs as they are read included. Past it
/// the index has none, and its size is an estimate. 256 MB, or an eighth of the server's memory if that
/// is less (`configuration::server_memory`).
pub fn model_bytes() -> usize {
    static BYTES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *BYTES.get_or_init(|| (crate::configuration::server_memory() / 8).min(256 << 20) as usize)
}
/// GinDataPageMaxDataSize.
const DATA_PAGE_MAX: usize = BLCKSZ - PAGE_HEADER - 8 - OPAQUE;
/// GinListPageSize and GIN_PAGE_FREESIZE.
const LIST_PAGE_SIZE: usize = BLCKSZ - PAGE_HEADER - OPAQUE;
/// The posting list segment sizes (gindatapage.c).
const SEG_MAX: usize = 384;
const SEG_TARGET: usize = 256;
const SEG_MIN: usize = 128;
/// sizeof(PostingItem): a posting tree's downlink.
const POSTING_ITEM: usize = 10;

fn shortalign(n: usize) -> usize {
    (n + 1) & !1
}

/// A key of the index: its null category (0 for a normal key), a byte string that sorts
/// as the operator class compares keys, and its datum's size in a tuple (from offset 8).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GinKey {
    pub category: u8,
    sort: Vec<u8>,
    datum: usize,
}

/// The bytes of a key a model keeps: of a longer one the first of them, and a hash of all in the
/// others' place (keys alike so far may come in another order than theirs).
const SORT_MAX: usize = 256;

impl GinKey {
    /// A key that is `sort` to its operator class, `datum` bytes long in a tuple. (No key a tuple
    /// can't hold: GinFormTuple refuses it, and pages it doesn't fit on would split without end.)
    pub fn new(mut sort: Vec<u8>, datum: usize) -> GinKey {
        if sort.len() > SORT_MAX {
            use std::hash::Hasher;
            let mut h = std::hash::DefaultHasher::new();
            h.write(&sort);
            let a = h.finish();
            h.write(&sort);
            let b = h.finish();
            sort.truncate(SORT_MAX - 16);
            sort.extend_from_slice(&a.to_be_bytes());
            sort.extend_from_slice(&b.to_be_bytes());
            sort.shrink_to_fit();
        }
        GinKey { category: 0, sort, datum: datum.min(MAX_ITEM_SIZE - 8) }
    }

    /// The bytes of its value in a tuple.
    pub fn datum(&self) -> usize {
        self.datum
    }

    /// The entry of a null category (GinNullCategory).
    pub fn null(category: u8) -> GinKey {
        GinKey { category, sort: Vec::new(), datum: 0 }
    }

    /// The memory of one in a list.
    pub fn held(&self) -> usize {
        std::mem::size_of::<GinKey>() + self.sort.capacity() + 8
    }

    /// index_form_tuple's size for the key alone.
    fn base(&self) -> usize {
        if self.category == 0 {
            maxalign(8 + self.datum)
        } else {
            16
        }
    }

    /// GinFormTuple: the key, then `data` bytes of posting list.
    fn tuple(&self, data: usize) -> usize {
        let mut size = self.base();
        if self.category != 0 {
            size = size.max(16 + 1);
        }
        maxalign(shortalign(size) + data)
    }

    /// GinFormInteriorTuple: the key without its posting list.
    fn interior(&self) -> usize {
        maxalign(self.tuple(0))
    }
}

/// A heap TID as the posting lists encode it.
pub fn tid_code(block: u32, offset: u16) -> u64 {
    ((block as u64) << 11) | offset as u64
}

fn varbyte_len(mut v: u64) -> usize {
    let mut n = 1;
    while v > 0x7F {
        v >>= 7;
        n += 1;
    }
    n
}

/// ginCompressPostingList: (bytes of the GinPostingList, items it holds) for the items
/// fitting `maxsize` bytes.
fn compress(items: &[u64], maxsize: usize) -> (usize, usize) {
    let maxbytes = (maxsize & !1) - 8;
    let mut nbytes = 0;
    let mut n = 1;
    while n < items.len() {
        let len = varbyte_len(items[n] - items[n - 1]);
        if nbytes + len > maxbytes {
            break;
        }
        nbytes += len;
        n += 1;
    }
    (8 + shortalign(nbytes), n)
}

/// A posting tree segment: its items and encoded size (None: to be compressed).
struct Seg {
    items: Vec<u64>,
    size: Option<usize>,
}

/// createPostingTree with ginInsertItemPointers in build mode: the pages the tree takes.
fn posting_tree_pages(items: &[u64]) -> u32 {
    // The root leaf: segments of up to SEG_MAX bytes while they fit.
    let mut segs: Vec<Seg> = Vec::new();
    let mut used = 0;
    let mut i = 0;
    while i < items.len() {
        let (size, n) = compress(&items[i..], SEG_MAX);
        if used + size > DATA_PAGE_MAX {
            break;
        }
        segs.push(Seg {
            items: items[i..i + n].to_vec(),
            size: Some(size),
        });
        used += size;
        i += n;
    }
    let mut pages = 1u32;
    let mut root_split = false;
    let mut leaf = segs;
    while i < items.len() {
        // dataBeginPlaceToPageLeaf, appending to the rightmost leaf.
        let free = DATA_PAGE_MAX - leaf.iter().map(|s| s.size.unwrap_or(0)).sum::<usize>();
        let maxitems = (items.len() - i).min(free + DATA_PAGE_MAX);
        let batch = &items[i..i + maxitems];
        // addItemsToLeaf.
        match leaf.last_mut() {
            Some(last) if last.size.is_some_and(|s| s >= SEG_TARGET) => {
                leaf.push(Seg {
                    items: batch.to_vec(),
                    size: None,
                });
            }
            Some(last) => {
                last.items.extend_from_slice(batch);
                last.size = None;
            }
            None => leaf.push(Seg {
                items: batch.to_vec(),
                size: None,
            }),
        }
        // leafRepackItems.
        let mut out: Vec<Seg> = Vec::new();
        let mut pending: std::collections::VecDeque<Seg> = leaf.into();
        let mut pgused = 0;
        let mut split_at: Option<usize> = None;
        let mut placed_all = true;
        let mut dropped: usize = 0;
        while let Some(mut seg) = pending.pop_front() {
            if seg.size.is_none() {
                let npacked = if seg.items.len() > SEG_MAX {
                    0
                } else {
                    compress(&seg.items, SEG_MAX).1
                };
                if npacked != seg.items.len() {
                    let (size, n) = compress(&seg.items, SEG_TARGET);
                    let rest = seg.items.split_off(n);
                    seg.size = Some(size);
                    pending.push_front(Seg {
                        items: rest,
                        size: None,
                    });
                } else {
                    seg.size = Some(compress(&seg.items, SEG_MAX).0);
                }
            }
            let size = seg.size.unwrap();
            if size < SEG_MIN && !pending.is_empty() {
                let mut next = pending.pop_front().unwrap();
                let mut merged = seg.items;
                merged.extend(next.items);
                next.items = merged;
                next.size = None;
                pending.push_front(next);
                continue;
            }
            if pgused + size > DATA_PAGE_MAX {
                if split_at.is_none() {
                    split_at = Some(out.len());
                    pgused = 0;
                } else {
                    dropped = seg.items.len() + pending.iter().map(|s| s.items.len()).sum::<usize>();
                    placed_all = false;
                    break;
                }
            }
            pgused += size;
            out.push(seg);
        }
        let placed = maxitems - if placed_all { 0 } else { dropped.min(maxitems) };
        i += placed.max(1);
        match split_at {
            Some(at) => {
                let right = out.split_off(at);
                pages += if root_split { 1 } else { 2 };
                root_split = true;
                leaf = right;
            }
            None => leaf = out,
        }
    }
    let _ = POSTING_ITEM;
    pages
}

/// A leaf entry's TIDs: inline in its tuple, or in a posting tree of so many pages (as `settle`
/// counted them last).
enum Post {
    List(Vec<u64>),
    /// (And whether some went in since.)
    Tree(Vec<u64>, u32, bool),
}

/// An entry tree item: its key and size on its page; a leaf's TIDs, an internal one's
/// child page.
struct Item {
    key: GinKey,
    size: usize,
    child: usize,
    post: Option<Post>,
}

struct Node {
    leaf: bool,
    items: Vec<Item>,
}

/// The metapage's statistics (GinStatsData): the pending list's pages as they are now, the
/// rest as the build or the last VACUUM counted them (ginbuild's buildStats,
/// ginvacuumcleanup's count of the pages).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GinStats {
    pub pending_pages: u32,
    pub total_pages: u32,
    pub entry_pages: u32,
    pub data_pages: u32,
    pub entries: u64,
}

/// A GIN index as its pages hold it: the entry tree (with posting trees), the pending
/// list, and the file's pages (some freed for reuse).
pub struct GinIndex {
    nodes: Vec<Node>,
    root: usize,
    /// Pages in the file (the metapage too), and those free for reuse.
    pages: u32,
    free: u32,
    /// The pending list: its pages, the tail's free space, the rows in it (keys, TID).
    pending_pages: u32,
    tail_free: Option<usize>,
    pending: Vec<(Vec<GinKey>, u64)>,
    /// The metapage's counts (`GinStats`) as last recorded (`record_stats`).
    meta: GinStats,
    /// The memory it holds.
    bytes: usize,
}

impl Default for GinIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl GinIndex {
    /// An empty index: the metapage and the entry tree's root leaf.
    pub fn new() -> GinIndex {
        GinIndex {
            nodes: vec![Node {
                leaf: true,
                items: Vec::new(),
            }],
            root: 0,
            pages: 2,
            free: 0,
            pending_pages: 0,
            tail_free: None,
            pending: Vec::new(),
            meta: GinStats::default(),
            bytes: 0,
        }
    }

    /// The build's or a VACUUM's count of the pages into the metapage (ginUpdateStats): the
    /// file's pages, the entry tree's pages and leaf tuples, the posting trees' pages.
    pub fn record_stats(&mut self) {
        self.settle();
        let mut data_pages = 0;
        let mut entries = 0u64;
        for n in self.nodes.iter().filter(|n| n.leaf) {
            entries += n.items.len() as u64;
            for it in &n.items {
                if let Some(Post::Tree(_, pages, _)) = &it.post {
                    data_pages += *pages;
                }
            }
        }
        self.meta = GinStats {
            pending_pages: 0,
            total_pages: self.pages,
            entry_pages: self.nodes.len() as u32,
            data_pages,
            entries,
        };
    }

    /// ginGetStats: the metapage's statistics.
    pub fn stats(&self) -> GinStats {
        GinStats {
            pending_pages: self.pending_pages,
            ..self.meta
        }
    }

    /// What SSI names for a key (page ids standing for the pages, consistent for the same
    /// index): the entry tree leaf it is (or would be inserted) on, and its posting tree
    /// when its TIDs are in one (the tree's root, which insertions into it check).
    pub fn key_pages(&self, key: &GinKey) -> (u32, Option<u32>) {
        let mut cur = self.root;
        while !self.nodes[cur].leaf {
            let n = &self.nodes[cur];
            let idx = n
                .items
                .iter()
                .position(|it| it.key >= *key)
                .unwrap_or(n.items.len().saturating_sub(1));
            match n.items.get(idx) {
                Some(it) => cur = it.child,
                None => break,
            }
        }
        let tree = self.nodes[cur].items.iter().find(|it| it.key == *key).and_then(|it| match it.post {
            Some(Post::Tree(..)) => {
                // (A posting tree's identity: its key's.)
                let h = crate::catalog::hashidx::hash_bytes(&key.sort);
                Some(0x4000_0000 | (h & 0x3fff_ffff))
            }
            _ => None,
        });
        (cur as u32 + 1, tree)
    }

    /// Whether rows wait in the pending list.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// The memory it holds (bytes).
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// What key `key` with rows `tids` (ascending) takes in an index's build: the bytes of its entry, and the pages of its
    /// posting tree where it has one.
    pub fn weight(key: &GinKey, tids: &[u64]) -> (usize, u32) {
        let (bytes, n) = compress(tids, MAX_ITEM_SIZE);
        let size = key.tuple(bytes);
        match n == tids.len() && size <= MAX_ITEM_SIZE {
            true => (size + 4, 0),
            false => (key.tuple(0) + 4, posting_tree_pages(tids)),
        }
    }

    /// The posting trees' pages as their TIDs are now: they are counted here, once for all that
    /// went in since, before the file's pages are read or some are freed. (After each TID, a
    /// table's time for a key every row has grew with the square of its rows.)
    pub fn settle(&mut self) {
        let mut grown = 0;
        for it in self.nodes.iter_mut().filter(|n| n.leaf).flat_map(|n| &mut n.items) {
            if let Some(Post::Tree(list, pages, new @ true)) = &mut it.post {
                if !list.is_sorted() {
                    list.sort_unstable();
                }
                list.dedup();
                let now = posting_tree_pages(list).max(*pages);
                grown += now - *pages;
                (*pages, *new) = (now, false);
            }
        }
        self.alloc_n(grown);
    }

    /// The main fork's size in pages (`settle` first).
    pub fn nblocks(&self) -> u64 {
        self.pages as u64
    }

    /// The pages of the pending list.
    pub fn pending_pages(&self) -> u32 {
        self.pending_pages
    }

    /// The pages free for reuse (deleted, and recorded in the free space map).
    pub fn free_pages(&self) -> u32 {
        self.free
    }

    /// GinNewBuffer: a free page if there is one, else a new one.
    fn alloc(&mut self) {
        if self.free > 0 {
            self.free -= 1;
        } else {
            self.pages += 1;
        }
    }

    fn alloc_n(&mut self, n: u32) {
        for _ in 0..n {
            self.alloc();
        }
    }

    /// A leaf item for `key` with TIDs `items` (buildFreshLeafTuple / a posting list grown
    /// past the tuple: a posting tree).
    fn leaf_item(&mut self, key: GinKey, items: Vec<u64>) -> Item {
        let (bytes, n) = compress(&items, MAX_ITEM_SIZE);
        let size = key.tuple(bytes);
        if n == items.len() && size <= MAX_ITEM_SIZE {
            return Item {
                size,
                key,
                child: 0,
                post: Some(Post::List(items)),
            };
        }
        let pages = posting_tree_pages(&items);
        self.alloc_n(pages);
        Item {
            size: key.tuple(0),
            key,
            child: 0,
            post: Some(Post::Tree(items, pages, false)),
        }
    }

    /// ginEntryInsert: a key's TIDs into the entry tree.
    pub fn insert(&mut self, key: GinKey, tids: Vec<u64>) {
        // ginFindLeafPage: the first downlink whose key is not below the key's (the
        // rightmost one of a rightmost page covering everything after).
        let mut path: Vec<(usize, usize)> = Vec::new();
        let mut cur = self.root;
        while !self.nodes[cur].leaf {
            let n = &self.nodes[cur];
            let idx = n
                .items
                .iter()
                .position(|it| it.key >= key)
                .unwrap_or(n.items.len() - 1);
            path.push((cur, idx));
            cur = n.items[idx].child;
        }
        let pos = self.nodes[cur].items.partition_point(|it| it.key < key);
        let found = self.nodes[cur]
            .items
            .get(pos)
            .is_some_and(|it| it.key == key);
        self.bytes += tids.len() * 8;
        if found {
            let list = match &mut self.nodes[cur].items[pos].post {
                Some(Post::List(list)) => list,
                Some(Post::Tree(list, _, new)) => {
                    list.extend(tids);
                    *new = true;
                    return;
                }
                None => return,
            };
            let mut list = std::mem::take(list);
            list.extend(tids);
            list.sort_unstable();
            list.dedup();
            let item = self.leaf_item(key, list);
            self.place(cur, path, pos, item, true);
        } else {
            self.bytes += std::mem::size_of::<Item>() + key.held();
            let item = self.leaf_item(key, tids);
            self.place(cur, path, pos, item, false);
        }
    }

    /// A page's tuples, with a new item at `pos` (`replace`: in place of the one there).
    fn place(&mut self, page: usize, mut path: Vec<(usize, usize)>, pos: usize, item: Item, replace: bool) {
        let fits = {
            let items = &self.nodes[page].items;
            let mut used: usize = items.iter().map(|t| t.size + ITEM_ID).sum();
            if replace {
                used -= items[pos].size + ITEM_ID;
            }
            let free = (BLCKSZ - PAGE_HEADER - OPAQUE).saturating_sub(used + ITEM_ID);
            free >= item.size + ITEM_ID
        };
        let items = &mut self.nodes[page].items;
        if replace {
            items[pos] = item;
        } else {
            items.insert(pos, item);
        }
        if fits {
            return;
        }
        // entrySplitPage: halves by size.
        let all = std::mem::take(&mut self.nodes[page].items);
        let total: usize = all.iter().map(|t| t.size + ITEM_ID).sum();
        let mut lsize = 0;
        let mut split = all.len();
        for (i, t) in all.iter().enumerate() {
            if lsize > total / 2 {
                split = i;
                break;
            }
            lsize += t.size + ITEM_ID;
        }
        // (Both pages get an item: a last item bigger than the rest together, which a key
        // near GinMaxItemSize with its posting list can be, would leave the right one empty.)
        if all.len() < 2 {
            self.nodes[page].items = all;
            return;
        }
        let split = split.clamp(1, all.len() - 1);
        let mut left = all;
        let right = left.split_off(split);
        // (It has the whole page's room: in an index built in the order of its keys nothing more comes into most of them.)
        left.shrink_to_fit();
        let leaf = self.nodes[page].leaf;
        let down = |it: &Item| it.key.interior();
        let lkey = left.last().unwrap().key.clone();
        self.bytes += std::mem::size_of::<Node>() + 2 * (std::mem::size_of::<Item>() + lkey.held());
        let lsz = down(left.last().unwrap());
        match path.pop() {
            None => {
                // The root splits: two new pages under it.
                self.alloc_n(2);
                let (l, r) = (self.nodes.len(), self.nodes.len() + 1);
                let rkey = right.last().unwrap().key.clone();
                let rsz = down(right.last().unwrap());
                self.nodes.push(Node { leaf, items: left });
                self.nodes.push(Node { leaf, items: right });
                self.nodes[page].leaf = false;
                self.nodes[page].items = vec![
                    Item {
                        key: lkey,
                        size: lsz,
                        child: l,
                        post: None,
                    },
                    Item {
                        key: rkey,
                        size: rsz,
                        child: r,
                        post: None,
                    },
                ];
            }
            Some((parent, idx)) => {
                self.alloc();
                let r = self.nodes.len();
                self.nodes[page].items = left;
                self.nodes.push(Node { leaf, items: right });
                // The parent's downlink now leads to the right page; the left page's goes in
                // before it.
                self.nodes[parent].items[idx].child = r;
                let item = Item {
                    key: lkey,
                    size: lsz,
                    child: page,
                    post: None,
                };
                self.place(parent, path, idx, item, false);
            }
        }
    }

    /// ginHeapTupleFastInsert: a row's keys into the pending list.
    pub fn insert_pending(&mut self, keys: Vec<GinKey>, tid: u64) {
        if keys.is_empty() {
            return;
        }
        let sizes: Vec<usize> = keys.iter().map(|k| k.tuple(0)).collect();
        let sumsize: usize = sizes.iter().sum();
        let need = sumsize + sizes.len() * ITEM_ID;
        match self.tail_free {
            Some(free) if need <= LIST_PAGE_SIZE && need <= free => {
                self.tail_free = Some(free - need);
            }
            _ => {
                // makeSublist.
                let mut used = 0;
                self.alloc();
                self.pending_pages += 1;
                for s in &sizes {
                    let t = maxalign(*s) + ITEM_ID;
                    if used + t > LIST_PAGE_SIZE {
                        self.alloc();
                        self.pending_pages += 1;
                        used = 0;
                    }
                    used += t;
                }
                self.tail_free = Some(LIST_PAGE_SIZE - used);
            }
        }
        self.bytes += keys.iter().map(GinKey::held).sum::<usize>() + 32;
        self.pending.push((keys, tid));
    }

    /// Its keys go, the entry tree's and the pending list's: what stays says its pages and
    /// statistics, and takes further rows on the pending list.
    pub fn forget_entries(&mut self) {
        self.settle();
        (self.nodes, self.root) = (Vec::new(), 0);
        self.pending = Vec::new();
        self.bytes = 0;
    }

    /// What stays of a model whose entries were forgotten, to be kept over a restart; None: it has them still.
    pub fn summary(&self) -> Option<[u64; 10]> {
        let m = &self.meta;
        (self.nodes.is_empty() && self.pending.is_empty()).then(|| {
            let tail = self.tail_free.map_or(0, |f| f as u64 + 1);
            [
                self.pages.into(), self.free.into(), self.pending_pages.into(), tail, m.pending_pages.into(), m.total_pages.into(),
                m.entry_pages.into(), m.data_pages.into(), m.entries, 0,
            ]
        })
    }

    /// The model `summary` gave `s` of.
    pub fn of_summary(s: &[u64; 10]) -> Option<GinIndex> {
        let n = |i: usize| u32::try_from(s[i]).ok();
        let meta = GinStats { pending_pages: n(4)?, total_pages: n(5)?, entry_pages: n(6)?, data_pages: n(7)?, entries: s[8] };
        let tail_free = s[3].checked_sub(1).map(|f| f as usize);
        if s[9] != 0 || tail_free.is_some_and(|f| f > LIST_PAGE_SIZE) {
            return None;
        }
        Some(GinIndex { nodes: Vec::new(), pages: n(0)?, free: n(1)?, pending_pages: n(2)?, tail_free, meta, ..GinIndex::new() })
    }

    /// Its file has `pages` pages at least: it was that big, and a GIN index's file doesn't shrink.
    pub fn at_least(&mut self, pages: u32) {
        if let Some(more) = pages.checked_sub(self.pages).filter(|m| *m > 0) {
            self.free += more;
            self.pages = pages;
            self.meta.total_pages = pages;
        }
    }

    /// ginInsertCleanup (as VACUUM runs it): the pending rows' entries go into the tree, a
    /// key at a time in order; the pending pages are freed for reuse. (`check`: whether to go on.)
    pub fn cleanup(&mut self, check: &dyn Fn() -> Result<()>) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut acc: std::collections::BTreeMap<GinKey, Vec<u64>> = Default::default();
        for (keys, tid) in std::mem::take(&mut self.pending) {
            for k in keys {
                acc.entry(k).or_default().push(tid);
            }
        }
        for (i, (k, mut tids)) in acc.into_iter().enumerate() {
            if i.is_multiple_of(256) {
                check()?;
            }
            tids.sort_unstable();
            self.insert(k, tids);
        }
        self.settle();
        self.free += self.pending_pages;
        self.pending_pages = 0;
        self.tail_free = None;
        Ok(())
    }
}

/// The main-fork pages of a GIN index built over `built` (key, sorted TIDs) entries, then
/// `pending`: per row inserted after the build, its keys (the fast-update pending list).
pub fn index_pages(built: &[(GinKey, Vec<u64>)], pending: &[Vec<GinKey>]) -> u64 {
    let mut g = GinIndex::new();
    for (k, items) in built {
        g.insert(k.clone(), items.clone());
    }
    for (i, keys) in pending.iter().enumerate() {
        g.insert_pending(keys.clone(), i as u64);
    }
    g.settle();
    g.nblocks()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posting_list_sizes() {
        let items: Vec<u64> = (1..=10).map(|i| tid_code(0, i)).collect();
        assert_eq!(compress(&items, MAX_ITEM_SIZE), (18, 10));
    }

    /// Rows that go straight into the tree one after another, a key common to all of them among
    /// theirs: the pages the trees have when they are counted after some rows and when only at the
    /// end, in a time that grows with the rows (each row's TID had the whole posting tree counted
    /// again: minutes here, and nothing ended it).
    #[test]
    fn a_common_keys_tree_is_counted_once() {
        let key = |i: u64| GinKey::new(i.to_be_bytes().to_vec(), 8);
        let fill = |every: usize| {
            let mut g = GinIndex::new();
            for i in 0..150_000u64 {
                let t = tid_code((i / 120) as u32, (i % 120) as u16 + 1);
                g.insert(key(0), vec![t]);
                g.insert(key(1 + i % 7), vec![t]);
                if (i as usize + 1).is_multiple_of(every) {
                    g.settle();
                }
            }
            g.record_stats();
            (g.nblocks(), g.stats())
        };
        let start = std::time::Instant::now();
        let once = fill(usize::MAX);
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
        assert_eq!(once, fill(9_973));
        assert!(once.0 > 20 && once.1.entries == 8, "{once:?}");
    }
}
