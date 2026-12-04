//! Merging: which segments to merge ([`policy`]), how merged docs are ordered ([`sort`]) and
//! how many threads a node's shards merge on ([`budget`]). Merge execution lives with the shard
//! (it installs results under the writer lock).

pub mod budget;
pub mod policy;
pub mod sort;
