//! Who pays for a sandbox on roll's machines, and what their plan lets it do (docs/billing.md;
//! docs/code/agents.md, "Billing on roll's machines"). Only backends whose machines are in a
//! billing account ([`SandboxBackend::bills_accounts`]: roll's machines) take part.
//!
//! - **The account** a sandbox's machine is in is a namespace's, from
//!   `roll_workspace::Namespace::of`: its workspace project's while it was made for one, else its
//!   owner's, where an org's roll code owner is the org's (`org_…`) and a person's own is theirs
//!   (`usr_…`). The operator's namespace is roll's own ([`ROLL_ACCOUNT`]), which isn't billed.
//!   rolld says whose namespace an owner or a project is ([`Namespaces`]); without it every
//!   sandbox is roll's.
//! - **Before each create** roll billing is asked: a reached spend cap answers the API's create
//!   402 `spend_cap_reached` and fails a create the reconciler still had to make; and
//!   `ensure_account` sets the account's quotas at machines before its machine is made there.
//! - **Moves.** Each look resolves the account again; when it's another than the one the machine
//!   is in (its project moved into an org), the new account is ensured and the machine moved
//!   (`PUT /v1/machines/{id}/account`). rolld kicks the looks of a project that moved.
//! - **Plan limits** ([`PlanLimit`]): machines' 429 `limit_reached` / `rate_limited` (tried again
//!   at the next look, no sooner than its `Retry-After`), 403 `size_not_allowed` /
//!   `account_suspended` and 402, and billing's spend cap, kept on the sandbox with the limit
//!   named, for the canvas to say and link to the account's billing.
//!
//! No price is kept in the machines backend: its list prices are roll billing's.
//!
//! [`SandboxBackend::bills_accounts`]: super::SandboxBackend::bills_accounts

use super::store::{self, SandboxRow};
use crate::Code;
use roll_billing::Terms;
use roll_billing::plans::Quotas;
use roll_workspace::Namespace;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

/// The account of what the operator's namespace makes on roll's machines: roll's own, not billed
/// (roll billing ignores an account that's neither `org_…` nor `usr_…`).
pub const ROLL_ACCOUNT: &str = "roll";

/// Whose namespace an owner or a project is, now (rolld answers from the workspace and accounts;
/// docs/orgs.md, "The billing seam"). Asked at each create and look, never cached.
pub trait Namespaces: Send + Sync {
    /// Roll code owner `owner_id`'s: the org's id (`org_…`) for an org's owner, the person's
    /// (`usr_…`) for their own, `""` (the operator's) for any other.
    fn owner(&self, owner_id: &str) -> Result<String, String>;
    /// Workspace project `project`'s (its `owner`); `None` when there's no such project.
    fn project(&self, project: &str) -> Result<Option<String>, String>;
    /// Whether billing account `account` (`org_…`, `usr_…`) is roll's own now (roll's org, an
    /// admin's, an org the operator made; docs/billing.md, "roll's own accounts"), asked when roll
    /// billing is off, which otherwise decides it with the operator's marks on top. Never cached.
    fn roll_own(&self, _account: &str) -> Result<bool, String> {
        Ok(false)
    }
}

/// The billing account a namespace's machines go in.
pub fn account_of(namespace: &str) -> String {
    match Namespace::of(namespace) {
        Namespace::Org(id) | Namespace::Person(id) => id,
        Namespace::Operator => ROLL_ACCOUNT.into(),
    }
}

/// A plan limit that refused a sandbox: machines' quota on its account, or roll billing's spend
/// cap. Kept on the sandbox (`plan_limit`) and in a 402's body, so the person is told which limit
/// it was and where to change the plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanLimit {
    /// `limit_reached`, `rate_limited` (429s: tried again), `size_not_allowed`,
    /// `account_suspended` (403s) or `spend_cap_reached` (402): permanent until the plan changes.
    pub code: String,
    /// The limit: machines' quota (`awake`, `machines`, `vm_memory_gb`, `tiers`, `max_shared`,
    /// `max_vm`, `max_disk_gb`, `creates_per_minute`, `creates_per_day`), or `spend_cap`.
    #[serde(default)]
    pub limit: Option<String>,
    /// Whose plan: the billing account (`org_…`, `usr_…`).
    #[serde(default)]
    pub account: Option<String>,
    /// A 429's `Retry-After`, in seconds.
    #[serde(default)]
    pub retry_after: Option<u64>,
}

impl PlanLimit {
    /// Roll billing's spend cap, reached this month.
    pub fn spend_cap(account: &str) -> PlanLimit {
        PlanLimit { code: "spend_cap_reached".into(), limit: Some("spend_cap".into()), account: Some(account.into()), retry_after: None }
    }

    /// A 429: tried again. A 403 or 402 holds until the plan (or the cap) changes.
    pub fn transient(&self) -> bool {
        matches!(self.code.as_str(), "limit_reached" | "rate_limited")
    }

    /// In the person's words, naming the limit and what to do.
    pub fn describe(&self) -> String {
        let what = self.what();
        let then = if self.transient() {
            match self.retry_after {
                Some(s) => format!("tried again in {s} s"),
                None => "tried again shortly".into(),
            }
        } else if self.limit.as_deref() == Some("spend_cap") {
            "raise the cap or wait for the month to turn".into()
        } else {
            "change the plan, then make it again".into()
        };
        match self.limit.as_deref() {
            Some(l) => format!("{what} ({l}); {then}"),
            None => format!("{what}; {then}"),
        }
    }

    /// Which limit, in the person's words.
    pub fn what(&self) -> &'static str {
        match self.limit.as_deref() {
            Some("awake") => "the plan's limit on machines awake at once is reached",
            Some("machines") => "the plan's limit on machines is reached",
            Some("vm_memory_gb") => "the plan's limit on VM memory awake at once is reached",
            Some("tiers") => "the plan doesn't include this tier (VMs)",
            Some("max_shared" | "max_vm") => "this size is larger than the plan allows",
            Some("max_disk_gb") => "this size's disk is larger than the plan allows",
            Some("creates_per_minute") => "the plan's limit on machines made a minute is reached",
            Some("creates_per_day") => "the plan's limit on machines made a day is reached",
            Some("spend_cap") => "this month's spend cap is reached",
            _ if self.code == "account_suspended" => "the account is suspended (its spend cap, or a payment that failed)",
            _ => "the plan refused it",
        }
    }
}

impl Code {
    /// Plug in whose namespace owners and projects are, and roll billing when it's on (rolld).
    pub fn set_sandbox_billing(&self, namespaces: Arc<dyn Namespaces>, billing: Option<Arc<roll_billing::Billing>>) {
        if let Some(b) = billing {
            let _ = self.sandboxes.billing.set(b);
        }
        let _ = self.sandboxes.namespaces.set(namespaces);
        self.sandboxes.namespaces_ready.notify_waiters();
    }

    /// roll billing, when it's on.
    pub(crate) fn roll_billing(&self) -> Option<&Arc<roll_billing::Billing>> {
        self.sandboxes.billing.get()
    }

    /// The account a sandbox of owner `owner_id` (made for `project`, if it was) bills now: the
    /// project's namespace while it has one, else the owner's.
    pub(crate) fn sandbox_account(&self, owner_id: &str, project: Option<&str>) -> Result<String, String> {
        let Some(ns) = self.sandboxes.namespaces.get() else { return Ok(ROLL_ACCOUNT.into()) };
        if let Some(p) = project
            && let Some(namespace) = ns.project(p)?
        {
            return Ok(account_of(&namespace));
        }
        Ok(account_of(&ns.owner(owner_id)?))
    }

    /// Whether a new sandbox of owner `owner_id` may go on workspace project `project`: only one
    /// of the owner's own namespace (an org's sandboxes on the org's projects, a person's on their
    /// own), so who manages the owner never bills a namespace they don't. A project that isn't
    /// there and one of another namespace answer the same.
    pub(crate) fn check_sandbox_project(&self, owner_id: &str, owner: &str, project: &str) -> crate::Result<()> {
        let ns = self.sandboxes.namespaces.get().ok_or_else(|| crate::Error::Unavailable("sandboxes go on projects only where the workspace is".into()))?;
        let theirs = ns.project(project).map_err(|e| crate::Error::Unavailable(format!("reading the project: {e}")))?;
        let mine = ns.owner(owner_id).map_err(|e| crate::Error::Unavailable(format!("reading {owner}'s namespace: {e}")))?;
        if theirs.as_deref() != Some(mine.as_str()) {
            return Err(crate::Error::Unprocessable(format!("project {project} isn't one of {owner}'s: a sandbox goes on a project of its owner's (an org's on the org's projects, a person's on their own)")));
        }
        Ok(())
    }

    /// Roll billing's spend cap for `account`: the limit when it's reached this month. Nothing
    /// without roll billing.
    pub(crate) fn spend_capped(&self, account: &str) -> Result<Option<PlanLimit>, String> {
        let Some(b) = self.sandboxes.billing.get() else { return Ok(None) };
        match b.check_spend(account) {
            Ok(()) => Ok(None),
            Err(roll_billing::Error::SpendCap(_)) => Ok(Some(PlanLimit::spend_cap(account))),
            Err(e) => Err(format!("asking roll billing about {account}: {e}")),
        }
    }

    /// [`Limits::sandboxes`], for a request that asks nothing else.
    pub(crate) fn sandbox_max(&self, owner_id: &str) -> u32 {
        Limits::new(self).sandboxes(owner_id)
    }

    /// [`Limits::asleep_free_gb`], for a request that asks nothing else.
    pub(crate) fn asleep_free_gb(&self, owner_id: &str) -> Option<u32> {
        Limits::new(self).asleep_free_gb(owner_id)
    }

    /// [`Limits::disk_gb`], for a request about one sandbox.
    pub(crate) fn sandbox_disk_limit(&self, s: &SandboxRow) -> u32 {
        Limits::new(self).disk_gb(s)
    }

    /// `disk` of sandbox `s` growing no further than its plan lets it: the fleet knows an account's
    /// quota, but says only what the machine itself may grow to.
    pub(crate) fn within_plan(&self, s: &SandboxRow, disk: super::Disk) -> super::Disk {
        super::Disk { max_gb: disk.max_gb.min(self.sandbox_disk_limit(s)).max(disk.gb), ..disk }
    }

    /// Roll billing makes `account` (on `free`) and sets its quotas at machines, if it hasn't yet:
    /// before a machine is made or moved there.
    pub(crate) async fn ensure_account(&self, account: &str) -> Result<(), String> {
        let Some(b) = self.sandboxes.billing.get() else { return Ok(()) };
        b.ensure_account(account).await.map_err(|e| format!("setting up {account} in roll billing: {e}"))
    }

    /// Whether a 429 still holds sandbox `id` back (its `Retry-After` hasn't passed).
    pub(crate) fn held_back(&self, id: &str) -> bool {
        let mut held = self.sandboxes.held.lock();
        match held.get(id) {
            Some(&until) if until > code_sql::now_ms() => true,
            Some(_) => {
                held.remove(id);
                false
            }
            None => false,
        }
    }

    /// A 429 refused sandbox `id`: hold it back for its `Retry-After`.
    pub(crate) fn hold_back(&self, id: &str, limit: &PlanLimit) {
        if let Some(secs) = limit.retry_after.filter(|_| limit.transient()) {
            self.sandboxes.held.lock().insert(id.to_string(), code_sql::now_ms() + secs.min(3600) as i64 * 1000);
        }
    }

    /// Workspace project `project` moved (into an org): the reconcilers of the owners with
    /// sandboxes on it look now, so their machines move to its new account.
    pub fn sandbox_project_moved(&self, project: &str) {
        match store::owners_on_project(self.db.sql(), project) {
            Ok(owners) => owners.iter().for_each(|o| self.kick_sandboxes(o)),
            Err(e) => tracing::warn!(project, error = %e, "finding the sandboxes of a project that moved"),
        }
    }
}

/// What plans allow the sandboxes of one request: each owner's and project's account, and each account's
/// limits, are asked once however many sandboxes there are. Kept for that request alone.
pub(crate) struct Limits<'a> {
    code: &'a Code,
    /// By owner and project.
    accounts: HashMap<(String, Option<String>), Result<String, String>>,
    of: HashMap<String, Result<(Terms, Quotas), String>>,
}

impl<'a> Limits<'a> {
    pub(crate) fn new(code: &'a Code) -> Limits<'a> {
        Limits { code, accounts: HashMap::new(), of: HashMap::new() }
    }

    fn account(&mut self, owner_id: &str, project: Option<&str>) -> Result<String, String> {
        let code = self.code;
        self.accounts.entry((owner_id.into(), project.map(str::to_string))).or_insert_with(|| code.sandbox_account(owner_id, project)).clone()
    }

    fn of(&mut self, billing: &roll_billing::Billing, account: &str) -> Result<&(Terms, Quotas), String> {
        self.of.entry(account.into()).or_insert_with(|| billing.limits_of(account).map_err(|e| e.to_string())).as_ref().map_err(String::clone)
    }

    /// Sandboxes owner `owner_id` may have: the server's limit (`ROLL_SANDBOX_MAX_PER_OWNER`), or
    /// as many as an owner may have machines when roll billing says its account is held to no
    /// plan (roll's own: docs/billing.md, "roll's own accounts"). Without roll billing, the
    /// server's limit; a question it can't answer keeps it too.
    pub(crate) fn sandboxes(&mut self, owner_id: &str) -> u32 {
        let max = self.code.config.sandboxes.max_per_owner;
        let unlimited = self.account(owner_id, None).and_then(|a| match self.code.sandboxes.billing.get() {
            // (roll's own namespace isn't billed: `Billing::unlimited` says so without a read.)
            Some(_) if roll_billing::kind_of(&a) == "other" => Ok(true),
            Some(b) => self.of(b, &a).map(|(terms, _)| terms.internal.is_some()),
            // Without roll billing (no Stripe) nothing is charged, and roll's own still has no limit.
            // Without namespaces (no workspace) every owner reads as roll's account: the server's limit holds.
            None => match self.code.sandboxes.namespaces.get() {
                Some(_) if a == ROLL_ACCOUNT => Ok(true),
                Some(ns) => ns.roll_own(&a),
                None => Ok(false),
            },
        });
        match unlimited {
            Ok(true) => max.max(crate::agents::store::MAX_MACHINES as u32),
            Ok(false) => max,
            Err(e) => {
                tracing::warn!(owner = owner_id, error = %e, "asking roll billing whether an owner's sandboxes are held to a plan");
                max
            }
        }
    }

    /// The sleeping disk owner `owner_id`'s plan has for free, in GB kept all month (roll billing's
    /// `asleep_free_gb`). `None` where roll billing doesn't charge for sandboxes (another backend,
    /// no billing, roll's own account), or the plan has none.
    pub(crate) fn asleep_free_gb(&mut self, owner_id: &str) -> Option<u32> {
        let billing = self.code.sandboxes.billing.get()?;
        if !self.code.sandboxes.backend.as_ref()?.bills_accounts() {
            return None;
        }
        let free = self.account(owner_id, None).and_then(|a| self.of(billing, &a).map(|(terms, _)| terms.asleep_free_gb));
        match free {
            Ok(gb) => Some(gb).filter(|gb| *gb > 0),
            Err(e) => {
                tracing::warn!(owner = owner_id, error = %e, "asking roll billing for a plan's free sleeping disk");
                None
            }
        }
    }

    /// The largest disk sandbox `s` may have: its memory's, and its plan's where roll billing
    /// charges for it.
    pub(crate) fn disk_gb(&mut self, s: &SandboxRow) -> u32 {
        let most = s.size.max_disk_gb();
        let Some(billing) = self.code.sandboxes.billing.get() else { return most };
        let account = match &s.account {
            Some(a) => Ok(a.clone()),
            None => self.account(&s.owner_id, s.project.as_deref()),
        };
        match account.and_then(|a| self.of(billing, &a).map(|(_, quotas)| quotas.max_disk_gb)) {
            Ok(plan) => plan.map_or(most, |gb| gb.min(most)).max(s.size.disk_gb),
            Err(e) => {
                tracing::warn!(sandbox = %s.id, error = %e, "asking roll billing for a plan's largest disk");
                most
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespaces_are_accounts_and_limits_say_which() {
        assert_eq!((account_of("org_acme").as_str(), account_of("usr_ada").as_str(), account_of("")), ("org_acme", "usr_ada", ROLL_ACCOUNT.to_string()));
        let awake = PlanLimit { code: "limit_reached".into(), limit: Some("awake".into()), account: Some("org_acme".into()), retry_after: Some(30) };
        assert!(awake.transient());
        assert_eq!(awake.describe(), "the plan's limit on machines awake at once is reached (awake); tried again in 30 s");
        let cap = PlanLimit::spend_cap("usr_ada");
        assert!(!cap.transient());
        assert!(cap.describe().contains("spend cap"), "{}", cap.describe());
        let vm = PlanLimit { code: "size_not_allowed".into(), limit: Some("tiers".into()), account: None, retry_after: None };
        assert!(!vm.transient() && vm.describe().contains("VMs"));
    }
}
