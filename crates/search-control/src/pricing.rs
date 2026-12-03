//! The cost estimate: what a cluster's metered usage costs roll (AWS list prices for the
//! resources it actually used: roll's cost, not a price), next to what the same workload costs on
//! Elastic Cloud and on Amazon OpenSearch Service. The price customers pay is a separate decision
//! and isn't set here.
//!
//! roll meters:
//!
//! - **loaded GiB-hours**: memory while a cluster is loaded. A sleeping cluster costs nothing
//!   here;
//! - **request CPU**: the vCPU time each request took on the node, on every thread it ran on
//!   (`search_index::cpu`), so a 60-second ES|QL query costs what it used and a ping almost
//!   nothing;
//! - **requests**: a small flat part per request for the CPU the measurement doesn't see
//!   ([`UNMEASURED_CPU_SECONDS_PER_REQUEST`]);
//! - **inference CPU**: vCPU time the node's embedding pool spent on the cluster's inputs
//!   (E5, `semantic_text` and `_inference`), measured per job;
//! - **stored GiB-months**: segments and metadata on S3, which accrue whether the cluster is
//!   loaded or not.
//!
//! The comparisons price the hours the cluster existed in the window (an always-on service
//! bills from creation), with the provider's minimum size, except OpenSearch Serverless's
//! NextGen collections, which scale to zero: they're priced for the hours roll had the cluster
//! loaded. All prices are US East (N. Virginia) on-demand list prices, in USD, as the providers'
//! pages read on 2026-12-01. Every number is configurable ([`Pricing`] is part of `SearchConfig`)
//! so a deployment can use its own rates.

use crate::store::UsageTotals;
use serde::{Deserialize, Serialize};

/// A c7g vCPU-hour on demand: c7g.large is $0.0725/h for 2 vCPU
/// (<https://aws.amazon.com/ec2/pricing/on-demand/>).
pub const USD_PER_VCPU_HOUR: f64 = 0.03625;

/// The CPU a request costs that the per-request measurement doesn't see: reading and parsing the
/// HTTP request, authentication and admission, the runtime's wake-ups and thread hand-offs,
/// writing the answer (TLS and the front proxy come on top). Measured on `search-dev` over one
/// keep-alive connection (2026-12-01; docs/search/README.md, "Metering and pricing"): the process's
/// CPU less what was charged to the requests was 53-75 µs for `GET /` and 133-151 µs for a `term`
/// search; 100 µs is about their middle, so the flat part is about $0.001 a million.
pub const UNMEASURED_CPU_SECONDS_PER_REQUEST: f64 = 100e-6;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Pricing {
    /// Memory while loaded. An r7g.large (2 vCPU, 16 GiB) is $0.1071/h on demand, i.e.
    /// $0.0067 per GiB-hour (<https://aws.amazon.com/ec2/pricing/on-demand/>).
    pub usd_per_gib_hour: f64,
    /// The flat part of each request: [`UNMEASURED_CPU_SECONDS_PER_REQUEST`] of a vCPU at
    /// [`USD_PER_VCPU_HOUR`], per million requests. What a request computes is billed as
    /// request CPU at `usd_per_vcpu_hour`.
    pub usd_per_million_requests: f64,
    /// Request and inference CPU: [`USD_PER_VCPU_HOUR`].
    #[serde(default = "default_vcpu_hour")]
    pub usd_per_vcpu_hour: f64,
    /// S3 Standard, first 50 TB: $0.023 per GB-month (<https://aws.amazon.com/s3/pricing/>).
    pub usd_per_gb_month_s3: f64,
    /// Elastic Cloud Hosted, Standard: "as low as $99 per month", "based on cloud production
    /// config, 120 GB storage / 2 zones" (<https://www.elastic.co/pricing/cloud-hosted>): two
    /// zones, where a roll cluster runs on one owner node. Larger datasets need another such block
    /// per 120 GB.
    pub elastic_cloud_usd_per_month: f64,
    pub elastic_cloud_gb_per_block: f64,
    /// Elastic Cloud Serverless (Elasticsearch projects) bills VCU-hours, "as low as" $0.09 for
    /// search and $0.14 for ingest, with "a baseline of search resources … always provisioned"
    /// (<https://www.elastic.co/pricing/serverless-search>). Its usage can't be derived from
    /// roll's meters, so the comparison is the page's own examples, by searchable data size, at
    /// its On-demand Search Power: a dev project of 2 GB "with light ingest and search" is $24 a
    /// month, a production one of 20 GB $190 (its default, Performant, is $27 and $210; read
    /// 2026-12-02). Larger data has no published example: no comparison.
    #[serde(default = "default_elastic_serverless_examples")]
    pub elastic_serverless_examples: Vec<(f64, f64)>,
    #[serde(default = "default_elastic_serverless_vcu_hour")]
    pub elastic_serverless_usd_per_vcu_hour: (f64, f64),
    /// Amazon OpenSearch Service managed domain: the smallest current-generation instance,
    /// m7g.medium.search, is $0.068/h on demand; gp3 storage is $0.122 per GB-month with a 10 GB
    /// minimum volume (<https://aws.amazon.com/opensearch-service/pricing/>).
    pub opensearch_instance_usd_per_hour: f64,
    pub opensearch_gp3_usd_per_gb_month: f64,
    pub opensearch_min_storage_gb: f64,
    /// OpenSearch Serverless NextGen collections: "no minimum OCU requirement", indexing and
    /// search OCUs "scale to zero after 10 minutes of inactivity", billed per second. The page
    /// gives both prices only through its Example 10's arithmetic: $0.24 per OCU-hour (608 search
    /// OCU-hours for $145.92) and $0.30 per GB-month of hot storage (100 GB-months for $30.00). The page publishes no smallest active
    /// size, so the comparison takes `opensearch_serverless_active_ocu` (0.5 indexing + 0.5
    /// search, the smallest step OpenSearch Serverless documents) for the hours roll had the
    /// cluster loaded, which roll's own idle unload ends sooner than NextGen's 10 minutes.
    pub opensearch_serverless_usd_per_ocu_hour: f64,
    #[serde(default = "default_active_ocu")]
    pub opensearch_serverless_active_ocu: f64,
    pub opensearch_serverless_usd_per_gb_month: f64,
}

impl Default for Pricing {
    fn default() -> Self {
        Pricing {
            usd_per_gib_hour: 0.0067,
            usd_per_million_requests: UNMEASURED_CPU_SECONDS_PER_REQUEST * 1e6 / 3600.0 * USD_PER_VCPU_HOUR,
            usd_per_vcpu_hour: default_vcpu_hour(),
            usd_per_gb_month_s3: 0.023,
            elastic_cloud_usd_per_month: 99.0,
            elastic_cloud_gb_per_block: 120.0,
            elastic_serverless_examples: default_elastic_serverless_examples(),
            elastic_serverless_usd_per_vcu_hour: default_elastic_serverless_vcu_hour(),
            opensearch_instance_usd_per_hour: 0.068,
            opensearch_gp3_usd_per_gb_month: 0.122,
            opensearch_min_storage_gb: 10.0,
            opensearch_serverless_usd_per_ocu_hour: 0.24,
            opensearch_serverless_active_ocu: default_active_ocu(),
            opensearch_serverless_usd_per_gb_month: 0.30,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Cost {
    pub memory_usd: f64,
    /// The flat part of its requests.
    pub requests_usd: f64,
    /// The CPU its requests took.
    pub request_cpu_usd: f64,
    pub inference_usd: f64,
    pub storage_usd: f64,
    pub total_usd: f64,
    /// The same workload on Elastic Cloud Hosted (always on, two zones).
    pub elastic_cloud_usd: f64,
    /// …on Elastic Cloud Serverless, as its published example of the same data size (`None`:
    /// larger than any example).
    pub elastic_serverless_usd: Option<f64>,
    /// …on an Amazon OpenSearch Service managed domain (one instance, always on).
    pub opensearch_service_usd: f64,
    /// …on Amazon OpenSearch Serverless's NextGen collections (scaling to zero).
    pub opensearch_serverless_usd: f64,
}

const GIB: f64 = (1u64 << 30) as f64;

fn default_vcpu_hour() -> f64 {
    USD_PER_VCPU_HOUR
}

fn default_active_ocu() -> f64 {
    1.0
}

fn default_elastic_serverless_examples() -> Vec<(f64, f64)> {
    vec![(2.0, 24.0), (20.0, 190.0)]
}

fn default_elastic_serverless_vcu_hour() -> (f64, f64) {
    (0.09, 0.14)
}

impl Pricing {
    /// The cost of `totals`, for a cluster that existed `hours` of the window and stores
    /// `stored_bytes` now.
    pub fn cost(&self, totals: &UsageTotals, hours: f64, stored_bytes: i64) -> Cost {
        let hours = hours.max(0.0);
        let months = hours / 720.0;
        let vcpu_usd = |seconds: f64| seconds.max(0.0) / 3600.0 * self.usd_per_vcpu_hour;
        let memory_usd = totals.loaded_gib_hours * self.usd_per_gib_hour;
        let requests_usd = totals.requests as f64 / 1e6 * self.usd_per_million_requests;
        let request_cpu_usd = vcpu_usd(totals.request_cpu_seconds);
        let inference_usd = vcpu_usd(totals.inference_cpu_seconds);
        let storage_usd = totals.stored_gib_months * self.usd_per_gb_month_s3;
        let gb = stored_bytes.max(0) as f64 / GIB;
        let blocks = (gb / self.elastic_cloud_gb_per_block).ceil().max(1.0);
        let elastic_cloud_usd = blocks * self.elastic_cloud_usd_per_month * months;
        let elastic_serverless_usd = self.elastic_serverless_examples.iter().find(|(up_to, _)| gb <= *up_to).map(|(_, usd)| usd * months);
        let opensearch_service_usd =
            hours * self.opensearch_instance_usd_per_hour + gb.max(self.opensearch_min_storage_gb) * self.opensearch_gp3_usd_per_gb_month * months;
        let loaded_hours = totals.loaded_seconds.max(0) as f64 / 3600.0;
        let opensearch_serverless_usd = loaded_hours * self.opensearch_serverless_active_ocu * self.opensearch_serverless_usd_per_ocu_hour
            + totals.stored_gib_months * self.opensearch_serverless_usd_per_gb_month;
        Cost {
            memory_usd,
            requests_usd,
            request_cpu_usd,
            inference_usd,
            storage_usd,
            total_usd: memory_usd + requests_usd + request_cpu_usd + inference_usd + storage_usd,
            elastic_cloud_usd,
            elastic_serverless_usd,
            opensearch_service_usd,
            opensearch_serverless_usd,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9 * b.abs().max(1.0)
    }

    #[test]
    fn idle_cluster_costs_only_its_storage() {
        let p = Pricing::default();
        let t = UsageTotals { stored_gib_months: 1.0, ..Default::default() };
        let c = p.cost(&t, 720.0, 1 << 30);
        assert!(close(c.total_usd, 0.023));
        assert_eq!((c.memory_usd, c.requests_usd, c.request_cpu_usd), (0.0, 0.0, 0.0));
        // A month of the always-on alternatives at their minimum sizes.
        assert!(close(c.elastic_cloud_usd, 99.0));
        assert_eq!(c.elastic_serverless_usd, Some(24.0));
        assert!(close(c.opensearch_service_usd, 720.0 * 0.068 + 10.0 * 0.122));
        // NextGen scales to zero too: its hot storage only.
        assert!(close(c.opensearch_serverless_usd, 0.30));
    }

    #[test]
    fn requests_cost_the_cpu_they_take() {
        let p = Pricing::default();
        // The flat part is the unmeasured CPU of each request at the same vCPU rate.
        assert!(close(p.usd_per_million_requests, UNMEASURED_CPU_SECONDS_PER_REQUEST * 1e6 / 3600.0 * USD_PER_VCPU_HOUR));
        let pings = UsageTotals { requests: 1_000_000, request_cpu_seconds: 10.0, ..Default::default() };
        let heavy = UsageTotals { requests: 1, request_cpu_seconds: 60.0, ..Default::default() };
        let (pings, heavy) = (p.cost(&pings, 0.0, 0), p.cost(&heavy, 0.0, 0));
        // A million cheap requests cost less than the flat $0.005 a million they used to.
        assert!(pings.total_usd < 0.005, "{pings:?}");
        assert!(close(pings.total_usd, p.usd_per_million_requests + 10.0 / 3600.0 * USD_PER_VCPU_HOUR));
        // One 60-second query costs its minute of a vCPU: as much as some 480,000 pings of 25 µs
        // (it was one ping's price before).
        assert!(close(heavy.request_cpu_usd, 60.0 / 3600.0 * USD_PER_VCPU_HOUR));
        let ping = p.cost(&UsageTotals { requests: 1, request_cpu_seconds: 25e-6, ..Default::default() }, 0.0, 0);
        assert!(heavy.total_usd > 400_000.0 * ping.total_usd, "{heavy:?} {ping:?}");
    }

    #[test]
    fn busy_cluster() {
        let p = Pricing::default();
        let t = UsageTotals {
            loaded_seconds: 3600 * 100,
            loaded_gib_hours: 50.0,
            requests: 3_000_000,
            request_cpu_seconds: 1800.0,
            stored_gib_months: 2.5,
            inference_cpu_seconds: 7200.0,
            ..Default::default()
        };
        let c = p.cost(&t, 720.0, 300 << 30);
        assert!(close(c.memory_usd, 50.0 * 0.0067));
        assert!(close(c.requests_usd, 3.0 * p.usd_per_million_requests));
        assert!(close(c.request_cpu_usd, 0.5 * 0.03625));
        assert!(close(c.storage_usd, 2.5 * 0.023));
        assert!(close(c.inference_usd, 2.0 * 0.03625));
        assert!(close(c.total_usd, c.memory_usd + c.requests_usd + c.request_cpu_usd + c.inference_usd + c.storage_usd));
        // 300 GiB needs three 120 GB blocks, and is past Elastic Serverless's examples.
        assert!(close(c.elastic_cloud_usd, 3.0 * 99.0));
        assert_eq!(c.elastic_serverless_usd, None);
        assert!(close(c.opensearch_service_usd, 720.0 * 0.068 + 300.0 * 0.122));
        // NextGen: one OCU for the 100 loaded hours, and the stored GiB-months hot.
        assert!(close(c.opensearch_serverless_usd, 100.0 * 0.24 + 2.5 * 0.30));
    }

    #[test]
    fn zero_hours() {
        let c = Pricing::default().cost(&UsageTotals::default(), -5.0, 0);
        assert_eq!(c, Cost { elastic_serverless_usd: Some(0.0), ..Cost::default() });
    }
}
