//! Plans (docs/billing.md, "Plans"): a monthly price that comes back as included usage, and the
//! limits roll's machines hold the account to. The defaults are here; `ROLL_BILLING_PLANS` (a JSON
//! file of [`Plan`]s) replaces them.

use crate::ci::CiLimits;
use crate::machines::MAX_DISK_GB;
use crate::money::{NANOS_PER_USD, Nanos};
use serde::{Deserialize, Serialize};

/// The largest machine of a tier (machines' `MaxSize`).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaxSize {
    pub vcpus: u32,
    pub memory_gb: u64,
}

/// An account's limits on roll's machines, as `PUT /v1/accounts/{account}/quotas` takes them
/// (machines' `Quotas`): unset is unlimited, and a PUT replaces the whole set.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Quotas {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awake: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machines: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_memory_gb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_shared: Option<MaxSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_vm: Option<MaxSize>,
    /// The largest disk, in GB: at most [`MAX_DISK_GB`]. Under it, machines holds each machine
    /// to [`crate::machines::max_disk_gb`] (64 GB, or 16 GB per GB of its memory past 4 GB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_disk_gb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creates_per_minute: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creates_per_day: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_sleep_secs: Option<u64>,
}

/// A VM this large (memory, GB) or larger needs a paid invoice or the operator's approval.
pub const BIG_VM_GB: u64 = 64;
/// What an account that hasn't earned big VMs may have instead.
pub const UNEARNED_VM_GB: u64 = 32;

impl Quotas {
    /// These quotas for an account that hasn't earned big VMs: its largest VM held under
    /// [`BIG_VM_GB`].
    pub fn without_big_vms(mut self) -> Quotas {
        if let Some(m) = &mut self.max_vm
            && m.memory_gb >= BIG_VM_GB
        {
            m.memory_gb = UNEARNED_VM_GB;
        }
        if self.max_vm.is_none()
            && self
                .tiers
                .as_ref()
                .is_none_or(|t| t.iter().any(|t| t == "vm"))
        {
            // Unlimited VMs (a custom plan): held under the line all the same.
            self.max_vm = Some(MaxSize {
                vcpus: 16,
                memory_gb: UNEARNED_VM_GB,
            });
        }
        self
    }

    /// Refuses what machines would: a largest disk past [`MAX_DISK_GB`].
    pub fn check(&self) -> Result<(), String> {
        match self.max_disk_gb {
            Some(d) if d > MAX_DISK_GB => {
                Err(format!("max_disk_gb is at most {MAX_DISK_GB}, not {d}"))
            }
            _ => Ok(()),
        }
    }
}

/// What a plan's spend cap is when the account sets none.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CapDefault {
    /// Overage up to twice the plan's price.
    TwicePrice,
    /// No overage: the account stops at its included usage (`free`), and can't set a cap.
    Included,
    /// No cap unless one is set (`enterprise`: a contract).
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Plan {
    /// `free`, `pro`, `team`, `scale`, `enterprise`.
    pub id: String,
    pub name: String,
    /// Per month, in nano-dollars.
    pub price_nanos: Nanos,
    /// Usage at list prices included each month.
    pub included_nanos: Nanos,
    /// Disk asleep or stopped machines keep for free, in GB kept for a whole month: it's added up
    /// over the month, so twice as much for half of it is free too. Past it, list price.
    #[serde(default)]
    pub asleep_free_gb: u32,
    pub cap: CapDefault,
    /// Bought through Stripe Checkout (`ROLL_STRIPE_PRICE_<ID>`); the rest are the operator's to set.
    pub checkout: bool,
    pub quotas: Quotas,
    /// Free CI minutes and how much CI runs at once (docs/billing.md, "CI prices").
    #[serde(default)]
    pub ci: CiLimits,
    /// How many orgs may be affiliated with one on it (docs/orgs.md, "Affiliated organisations").
    #[serde(default = "affiliated_orgs")]
    pub affiliated_orgs: u32,
    /// roll's own use (`internal`): never charged, no cap, no plan limits. Billing gives it to
    /// roll's own accounts by itself ([`crate::Billing::internal`]); nobody buys or picks it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub internal: bool,
}

/// What every plan but `free` has: as many as an org ever has.
fn affiliated_orgs() -> u32 {
    50
}

#[derive(Clone, Debug)]
pub struct Plans(pub Vec<Plan>);

fn usd(d: i64) -> Nanos {
    d * NANOS_PER_USD
}

/// Free's included usage: 20 awake hours of a shared 2 vCPU / 4 GB machine with its 8 GB disk
/// ($0.0066 an hour).
pub const FREE_INCLUDED: Nanos = 132_000_000;

fn quotas(
    awake: u32,
    machines: u32,
    per_min: u32,
    per_day: u32,
    shared: (u32, u64),
    vm: Option<(u32, u64)>,
    vm_memory_gb: u64,
) -> Quotas {
    Quotas {
        awake: Some(awake),
        machines: Some(machines),
        vm_memory_gb: Some(vm_memory_gb),
        tiers: Some(if vm.is_some() {
            vec!["shared".into(), "vm".into()]
        } else {
            vec!["shared".into()]
        }),
        max_shared: Some(MaxSize {
            vcpus: shared.0,
            memory_gb: shared.1,
        }),
        max_vm: vm.map(|(vcpus, memory_gb)| MaxSize { vcpus, memory_gb }),
        max_disk_gb: None,
        creates_per_minute: Some(per_min),
        creates_per_day: Some(per_day),
        idle_sleep_secs: None,
    }
}

impl Default for Plans {
    fn default() -> Plans {
        let plan = |id: &str,
                    name: &str,
                    price: Nanos,
                    included: Nanos,
                    asleep_free_gb: u32,
                    cap: CapDefault,
                    checkout: bool,
                    quotas: Quotas,
                    (free_minutes, vcpus): (u32, Option<u32>)| Plan {
            id: id.into(),
            name: name.into(),
            price_nanos: price,
            included_nanos: included,
            asleep_free_gb,
            cap,
            checkout,
            quotas,
            ci: CiLimits { free_minutes, vcpus },
            affiliated_orgs: if cap == CapDefault::Included { 2 } else { affiliated_orgs() },
            internal: false,
        };
        let disk = |gb: u32, q: Quotas| Quotas {
            max_disk_gb: Some(gb),
            ..q
        };
        // Free's idle machines sleep after five minutes.
        let free = Quotas {
            idle_sleep_secs: Some(300),
            max_disk_gb: Some(8),
            ..quotas(1, 2, 2, 20, (2, 4), None, 0)
        };
        Plans(vec![
            plan(
                "free",
                "Free",
                0,
                FREE_INCLUDED,
                // Both of its machines, asleep all month.
                16,
                CapDefault::Included,
                false,
                free,
                (2_000, Some(16)),
            ),
            plan(
                "pro",
                "Pro",
                usd(20),
                usd(20),
                40,
                CapDefault::TwicePrice,
                true,
                disk(64, quotas(25, 100, 10, 500, (4, 16), Some((4, 8)), 32)),
                (4_000, None),
            ),
            plan(
                "team",
                "Team",
                usd(100),
                usd(100),
                200,
                CapDefault::TwicePrice,
                true,
                disk(
                    256,
                    quotas(150, 1_000, 30, 3_000, (8, 32), Some((16, 64)), 512),
                ),
                (20_000, None),
            ),
            plan(
                "scale",
                "Scale",
                usd(500),
                usd(500),
                1_000,
                CapDefault::TwicePrice,
                true,
                disk(
                    256,
                    quotas(750, 10_000, 100, 20_000, (8, 32), Some((16, 64)), 2_048),
                ),
                (100_000, None),
            ),
            // Per contract: the operator sets its price, included usage and quotas per account. Its
            // disk is machines' largest.
            plan(
                "enterprise",
                "Enterprise",
                0,
                0,
                1_000,
                CapDefault::None,
                false,
                disk(MAX_DISK_GB, Quotas::default()),
                (0, None),
            ),
            internal_plan(),
        ])
    }
}

/// roll's own (docs/billing.md, "roll's own accounts"): free, with no cap and no plan limits:
/// unset quotas are unlimited at machines, which still holds every machine to its own largest
/// (16 vCPU / 64 GB, a 256 GB disk).
pub fn internal_plan() -> Plan {
    Plan {
        id: "internal".into(),
        name: "Internal".into(),
        price_nanos: 0,
        included_nanos: 0,
        asleep_free_gb: 0,
        cap: CapDefault::None,
        checkout: false,
        quotas: Quotas {
            max_disk_gb: Some(MAX_DISK_GB),
            ..Quotas::default()
        },
        ci: CiLimits::default(),
        affiliated_orgs: affiliated_orgs(),
        internal: true,
    }
}

impl Plans {
    pub fn get(&self, id: &str) -> Option<&Plan> {
        self.0.iter().find(|p| p.id == id)
    }

    /// The plan an account without one is on.
    pub fn free(&self) -> &Plan {
        self.get("free").unwrap_or(&self.0[0])
    }

    /// roll's own accounts' plan.
    pub fn internal(&self) -> &Plan {
        self.0.iter().find(|p| p.internal).unwrap_or(&self.0[0])
    }

    /// From `ROLL_BILLING_PLANS`' JSON: a list of plans, which must include `free`. roll's own
    /// plan ([`internal_plan`]) is added when the list has none; one plan at most is internal, and
    /// it's never sold.
    pub fn from_json(text: &str) -> Result<Plans, String> {
        let mut list: Vec<Plan> =
            serde_json::from_str(text).map_err(|e| format!("ROLL_BILLING_PLANS: {e}"))?;
        if !list.iter().any(|p| p.id == "free") {
            return Err("ROLL_BILLING_PLANS has no `free` plan".into());
        }
        if list
            .iter()
            .any(|p| p.price_nanos < 0 || p.included_nanos < 0)
        {
            return Err("ROLL_BILLING_PLANS: a price or included amount is negative".into());
        }
        for p in &list {
            p.quotas
                .check()
                .map_err(|e| format!("ROLL_BILLING_PLANS: plan {}: {e}", p.id))?;
            if p.internal && (p.checkout || p.price_nanos != 0 || p.id == "free") {
                return Err(format!(
                    "ROLL_BILLING_PLANS: plan {} is roll's own (internal): free, and never sold",
                    p.id
                ));
            }
        }
        match list.iter().filter(|p| p.internal).count() {
            0 if list.iter().any(|p| p.id == "internal") => {
                return Err(
                    "ROLL_BILLING_PLANS: plan internal is roll's own: give it `\"internal\": true`"
                        .into(),
                );
            }
            0 => list.push(internal_plan()),
            1 => {}
            _ => return Err("ROLL_BILLING_PLANS: one internal plan at most".into()),
        }
        Ok(Plans(list))
    }
}
