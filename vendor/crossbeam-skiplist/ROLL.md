# crossbeam-skiplist 0.1.3, patched

This is upstream `crossbeam-skiplist` 0.1.3 from crates.io (crossbeam-rs/crossbeam, git
`3aa2598e3943c791e68d668d9f92e84e748bab65` as its `.cargo_vcs_info.json` says; crates.io checksum
`df29de440c58ca2cc6e587ec3d22347551a32435fbde9d2bff64e78a9ffa151b`, the base to diff against),
used through `[patch.crates-io]` in the root `Cargo.toml`, which by intent applies to every
workspace member that uses it; the workspace dependency (`crossbeam-skiplist = "0.1"`) is
unchanged. Everything changed is marked `roll:`.

One method added:

- `src/base.rs`: `RefEntry::mark_removed`, and its wrapper `Entry::mark_removed` in `src/map.rs`:
  `RefEntry::remove`'s first half (the tower marked, `len` decremented) without the search that
  unlinks the node. The entry is removed for every reader at once; the next search or iteration
  that passes the node unlinks it (`help_unlink`), or the list's drop frees it. An iteration
  (`next_node`) unlinks a marked node at level 0 only, so a tall node can stay linked at its upper
  levels alone: the drop's port below frees it.

Why: pg-engine's commit trims a hot key's old versions from the memtable (`Store::apply_hot`). The
version it trims lies a node or two after the version the same commit just inserted, so it is
reached with `Entry::next` and marked (`Store::trim_after`), instead of a second search from the
head (about 1.5-2k instructions each, under the commit lock). A scan, or a search of a key after
it, unlinks it.

One search change:

- `src/base.rs`: `search_position` and `search_bound` don't compare a node's key again when going
  down a level meets the node that ended the level above (`bigger`): its key was at or past the
  searched one there, so it is here too (RocksDB's InlineSkipList does the same). With towers of
  height p = 1/2 that is about half of the levels, about a quarter of a search's comparisons.
  Only the comparison is left out: the node's successor at the level is still read and a mark on it
  handled first (`help_unlink`, a restart), so removals are seen as before.

Why: pg-engine's memtable (`MemKey`, 32 MB) is searched about 9 times a TPC-B transaction (5.4
inserts, 3.8 point reads), about 34 comparisons each: the comparisons and their memcmp calls were
4.8% of TPC-B's instructions. `tests/roll.rs` `searches_read_as_a_sorted_map` checks every search
against a `BTreeMap`.

Three fixes from upstream's master, not in a release yet:

- `src/base.rs`: `RefRange::next` and `next_back` release the entry they replace, as upstream
  `e7ccb30d0adf` ("skiplist: Release RefRange in SkipList when dropping it", #1217) does (and as
  `RefIter` already did in 0.1.3). In 0.1.3 they overwrite it, so every `SkipMap::range` step
  leaks one reference on the node it leaves. A node still linked is freed by the list's drop
  anyway (it ignores the counts); a node removed after a range passed it never reaches zero and
  is never freed. pg-engine removes memtable versions (hot-chain trims, `Store::apply_hot`) that
  range scans passed, and those versions' values stayed allocated after the memtable dropped
  (`storage::tests::trimmed_versions_a_scan_passed_are_freed`).
- `src/base.rs`: nodes are reached through `NodeRef` (a `NonNull` wrapper) and towers through
  `TowerRef`, never through a `&Node` a node is later freed by, as upstream `b8c88aa57de3`
  ("skiplist: Fix stacked borrows violations") does: its diff applied as it is, 50 of its 54 hunks
  unchanged, the other 4 by hand (the drop, below; `RefRange::next`'s and `next_back`'s bounds
  through `as_ref()`; `RefEntry::key` and `value` keep 0.1.3's signatures, returning `&K` / `&V`).
  `mark_removed` and #1217's lines use `NodeRef`'s `mark_tower` and `decrement`.
- `src/base.rs`: `SkipList`'s `Drop` walks every level and frees each node at its last
  occurrence: upstream `81ff7fe69e8c` ("skiplist: reclaim upper-level nodes when dropping a list",
  #1344) as it is there (upstream's `tests/drop.rs` uses master's comparator API and isn't copied).
  0.1.3's walked level 0 alone, so a removed node an iteration had unlinked at level 0 but that
  stayed linked above was never freed; `mark_removed` makes such nodes (pg-engine's
  `storage::tests::hot_trims_mark_in_place` caught it: 127 values).
  `IntoIter` (a list consumed by `into_iter`) keeps 0.1.3's level-0 walk: pg-engine never consumes
  a memtable's map that way, and nothing else in the workspace uses this crate.

`tests/roll.rs` (roll's own): `marks_under_concurrent_writes_removes_and_scans`: eight threads insert versions of a few shared keys and mark the version
after each (`mark_removed`, any height), remove others with their search, and read with `RefRange`,
`iter` and `lower_bound`; then a tail of keys trimmed once and never searched again, iterated. Every
surviving key is read back and every value is freed once the list and its own `Collector` drop (as
upstream's `tests/drop.rs`). It fails with 0.1.3's `RefRange` (3,741 values never freed) and with
0.1.3's drop (129). Smaller under miri. The crate's tests were run from a copy outside the
workspace, with its own target dir.

Miri (nightly 2026-12-08, every test alone, from a copy, crossbeam-epoch 0.9.21 as the workspace
locks it; 2026-12-09): tree borrows reports no UB in any of upstream's 78 tests or `tests/roll.rs`.
(Before `b8c88aa57de3`: 7 tests, through 0.1.3's `Node::decrement`'s deferred `Self::finalize(self)`;
0.1.3 unmodified reports 59, 56 of them through its drop.) Stacked borrows stops every test inside
crossbeam-epoch (`internal.rs:567`, `&*local_ptr` in `Local::element_of`) before this crate runs:
fixed in upstream's `02fb08a6c608` ("epoch: Fix stacked borrows violations"), not in a released
epoch yet (0.9.21 doesn't have it), so it stays unreachable until one does. Every test that ends
reports memory still pending in crossbeam-epoch's default (static, never dropped) collector: epoch's
design, not a leak of the list.

`Cargo.toml`'s `[lints.rust]` also allows two lints: built from a path, the crate's lints aren't
capped as crates.io's are, and two of upstream's own lines would fail the build
(`dangerous_implicit_autorefs` at base.rs's `(*self.node).tower[0]`) or warn (`isize::max_value`,
deprecated). No other upstream line is edited.

To re-sync: replace this directory with a newer upstream release and add `mark_removed` again (it
uses only `NodeRef::mark_tower` and `hot_data.len`); a release with #1217, #1344 and b8c88aa57de3
needs no copy of those fixes. Drop this copy once upstream has an equivalent of `mark_removed`.

Insert hints for pg-engine's interleaved heap and index writes:

- `map::HintedMap` keeps 16 optional predecessors. Each slot owns a reference like an
  Entry and drops before its list. Only nodes inserted into that same map with height
  at least three are published. The default collector protects readers during a swap.
- `base::SkipList::search_from` can start at level two (zero based) on the first attempt
  to insert a tower of height at most three. It checks the predecessor is strictly
  below the key and its level-two successor reaches the key or the end. Mark checks,
  comparisons below the start, duplicate handling and the installation CASes stay
  the same. A marked predecessor forces a fresh search from the head. All retries,
  including those building upper levels, start at the head.
- `tests/roll.rs` checks interleaved streams, backfills, replacements, marked nodes
  and concurrent removals. Ordinary SkipMap and SkipSet use no slots.
