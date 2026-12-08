# crossbeam-skiplist 0.1.3, patched

This is upstream `crossbeam-skiplist` 0.1.3 from crates.io (crossbeam-rs/crossbeam, git
`3aa2598e3943c791e68d668d9f92e84e748bab65` as its `.cargo_vcs_info.json` says; crates.io checksum
`df29de440c58ca2cc6e587ec3d22347551a32435fbde9d2bff64e78a9ffa151b`, the base to diff against),
used through `[patch.crates-io]` in the root `Cargo.toml`, which by intent applies to every
workspace member that uses it; the workspace dependency (`crossbeam-skiplist = "0.1"`) is
unchanged. One fix from upstream's master, not in a release yet, marked `roll:`:

- `src/base.rs`: `RefRange::next` and `next_back` release the entry they replace, as upstream
  `e7ccb30d0adf` ("skiplist: Release RefRange in SkipList when dropping it", #1217) does (and as
  `RefIter` already did in 0.1.3). In 0.1.3 they overwrite it, so every `SkipMap::range` step
  leaks one reference on the node it leaves. A node still linked is freed by the list's drop
  anyway (it ignores the counts); a node removed after a range passed it never reaches zero and
  is never freed. pg-engine removes memtable versions (hot-chain trims, `Store::apply_hot`) that
  range scans passed, and those versions' values stayed allocated after the memtable dropped
  (`storage::tests::trimmed_versions_a_scan_passed_are_freed`).

`Cargo.toml`'s `[lints.rust]` also allows two lints (marked `roll:`): built from a path, the crate's
lints aren't capped as crates.io's are, and two of upstream's own lines would fail the build
(`dangerous_implicit_autorefs` at base.rs's `(*self.node).tower[0]`) or warn (`isize::max_value`,
deprecated). No other upstream line is edited.

To re-sync: drop this directory and the `[patch.crates-io]` line once a release has #1217; until
then, replace it with a newer release and apply the fix again.
