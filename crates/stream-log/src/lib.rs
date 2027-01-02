//! The storage engine behind roll streams: Kafka's record-batch format on disk, with object
//! storage as the bottomless tier.

pub mod batch;
pub mod log;
pub mod producer;

pub use log::{
    AppendError, AppendOptions, Appended, BranchPoint, Chunk, Cleaned, CompactionPlan, CompactionPolicy, LocalRead, TailBudget, Log, LogConfig, LogStats, Read, ReadError,
    ReadPlan, Recovered, Retention, UploadPlan, WalTake, read_local, read_local_within,
};
pub use producer::AbortedTxn;
