//! What roll CI costs (docs/billing.md, "CI prices"): one rate per vCPU, billed by the
//! millisecond, with 4 GB of memory to each vCPU, no fee per start and no minimum. A check that
//! asks for more memory than that pays for the vCPUs the memory comes with.
//!
//! Plans include free minutes ([`CiLimits`]), counted in minutes of a 2 vCPU / 8 GB check: a larger
//! check uses them faster, a smaller one slower. What roll skipped, its own failures and its own
//! audits are never reported here at all.
//!
//! roll CI reports a repo's time in blocks of [`BLOCK_MS`], never a row per run: a busy repo ends
//! thousands of runs a minute, and an account's usage is added up on every spend check.

use crate::Usage;
use crate::money::{Nanos, Rate};
use serde::{Deserialize, Serialize};

/// The product CI's line items are under.
pub const PRODUCT: &str = "ci";

/// What its time is counted in.
pub const UNIT: &str = "minutes of 2 vCPU";

/// $0.0006 per vCPU-minute ($0.0012 a minute for 2 vCPU / 8 GB): 10 nano-dollars a vCPU-ms.
pub const NANOS_PER_VCPU_MS: Nanos = 10;

/// Memory that comes with each vCPU.
pub const MB_PER_VCPU: u64 = 4096;

/// A repo's time is reported in blocks this long.
pub const BLOCK_MS: i64 = 600_000;

/// A free minute is one of a 2 vCPU check.
const FREE_MINUTE_VCPU_MS: Nanos = 2 * 60_000;

/// What a plan gives CI.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CiLimits {
    /// Free minutes a month, of a 2 vCPU / 8 GB check. They don't roll over.
    #[serde(default)]
    pub free_minutes: u32,
    /// vCPUs its checks may use at once; the rest wait. Unset is unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vcpus: Option<u32>,
}

impl CiLimits {
    /// What the free minutes are worth at list price.
    pub fn free_nanos(&self) -> Nanos {
        Nanos::from(self.free_minutes) * FREE_MINUTE_VCPU_MS * NANOS_PER_VCPU_MS
    }
}

/// Where an account's checks stand this month.
#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct Month {
    /// The plan's free minutes and vCPUs at once (`None`: no limit).
    pub free_minutes: u32,
    pub vcpus: Option<u32>,
    /// Minutes of a 2 vCPU check run so far, free ones first.
    pub used_minutes: f64,
    /// Checks stop when the free minutes are used; otherwise they're paid for from there.
    pub stops: bool,
}

/// Thousandths of a vCPU a check of this size is billed as: its CPUs, or the vCPUs its memory
/// comes with when that's more.
pub fn billed_millicpus(cpus: f64, memory_mb: u64) -> i64 {
    let cpu = (cpus.max(0.0) * 1000.0).round() as i64;
    let memory = (memory_mb.saturating_mul(1000)).div_ceil(MB_PER_VCPU) as i64;
    cpu.max(memory)
}

/// The minutes of a 2 vCPU check that cost `nanos`.
pub fn minutes(nanos: Nanos) -> f64 {
    nanos as f64 / (FREE_MINUTE_VCPU_MS * NANOS_PER_VCPU_MS) as f64
}

/// What one run costs at list price, for showing on it. The bill adds up vCPU time, not these.
pub fn price(millicpus: i64, ms: i64) -> Nanos {
    rate().amount(millicpus.max(0).saturating_mul(ms.max(0)))
}

/// Per thousandth of a vCPU-ms.
fn rate() -> Rate {
    Rate { num: NANOS_PER_VCPU_MS, den: 1000 }
}

/// One repo's time in one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub account: String,
    pub owner_id: String,
    pub repo_id: String,
    pub repo_name: String,
    /// When the block starts.
    pub at_ms: i64,
    /// Thousandths of a vCPU × milliseconds.
    pub millicpu_ms: i64,
}

impl Block {
    /// Its line item. The key is the block's (its roll code owner, repo and time), so a block sent
    /// twice is recorded once, whatever account the owner is by then.
    pub fn usage(&self) -> Usage {
        Usage {
            key: format!("ci:{}:{}:{}", self.owner_id, self.repo_id, self.at_ms),
            account: self.account.clone(),
            product: PRODUCT.into(),
            resource: self.repo_id.clone(),
            description: format!("checks of {}", self.repo_name),
            quantity: self.millicpu_ms as f64 / 1000.0 / FREE_MINUTE_VCPU_MS as f64,
            unit: UNIT.into(),
            amount_nanos: rate().amount(self.millicpu_ms),
            at_ms: self.at_ms,
            floor: None,
            asleep_gb_ms: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::money::usd;

    #[test]
    fn a_check_pays_for_its_cpus_or_the_ones_its_memory_comes_with() {
        let minute = |cpus, mb| usd(price(billed_millicpus(cpus, mb), 60_000));
        assert_eq!(minute(2.0, 8192), "0.001200000");
        assert_eq!(minute(2.0, 2048), "0.001200000", "less memory is no cheaper");
        assert_eq!(minute(1.0, 1024), "0.000600000");
        assert_eq!(minute(0.5, 1024), "0.000300000");
        assert_eq!(minute(1.0, 16384), "0.002400000", "16 GB comes with 4 vCPUs");
        assert_eq!(minute(16.0, 65536), "0.009600000", "the same rate at any size");
        assert_eq!(usd(price(billed_millicpus(2.0, 8192), 1000)), "0.000020000", "by the time it ran, no minimum");
    }

    #[test]
    fn a_block_is_what_its_runs_add_up_to() {
        let b = Block { account: "org_a".into(), owner_id: "own_a".into(), repo_id: "r1".into(), repo_name: "acme/api".into(), at_ms: 0, millicpu_ms: 3 * 2000 * 60_000 };
        let u = b.usage();
        assert_eq!((u.quantity, usd(u.amount_nanos)), (3.0, "0.003600000".into()));
        assert_eq!(usd(CiLimits { free_minutes: 3, vcpus: None }.free_nanos()), "0.003600000", "what three free minutes cover");
    }
}
