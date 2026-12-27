//! Which bucket another bucket's contents may be sent into: by a replication rule (its replicas)
//! or an inventory configuration (its reports). roll makes both itself, so nothing else asks
//! (docs/storage/architecture.md, "Which buckets may be sent to").
//!
//! **The destination** decides as for any other request, by its bucket policy ([`Way`], through
//! [`crate::policy::Policy::evaluate`]): a bucket of the source's account takes what its policy
//! doesn't deny, one of another account only what its policy allows. It's asked when a setting is
//! made and at every write, so a policy that changes counts from then on.
//!
//! - A replica comes as the source's account, with the configuration's role when that's a role of
//!   it (`s3:ReplicateObject`, `s3:ReplicateDelete`, `s3:ReplicateTags`). A later change of its
//!   metadata is both of an object and of its tags.
//! - A report comes as the service `s3.amazonaws.com` for the source (`aws:SourceArn`,
//!   `aws:SourceAccount`), as `s3:PutObject`.
//! - Neither has an address (`aws:SourceIp`): a `Deny` on addresses denies them, as on AWS.
//!
//! **Who sets it** ([`By`]) must be allowed to write there too, asked for each rule that sends
//! something it didn't before ([`ReplicationConfig::sends_anew`]), and is kept with it
//! (`s3_store::setters`). Another account's bucket whose policy names the role itself needs
//! `iam:PassRole` on the role instead, and one whose policy names the service nothing more, as on
//! AWS. Replicas need `admin` on the destination, as writing one through the S3 API does. A scoped
//! token is asked about by the gate that let it in ([`Caller::reach`]), guardrails included.
//!
//! Both are asked about every key under the setting's prefix ([`ANY`]): a `Deny` for one of them is
//! enough to refuse it. Who may read the destination's policy hears which statement it was.
//!
//! **Settings from before** this was asked have nobody kept. They go on where the destination takes
//! them, like any other. [`listed`] shows them, and the ones a destination refuses, to whoever runs
//! this roll.

use crate::access::{Access, Cond, Who, authorize, resource_arn};
use crate::auth::Need;
use crate::console::{Origin, Signed};
use crate::ctx::Ctx;
use crate::directory::is_directory;
use crate::policy::{ANY, Context, On, Policy, Principal, Requester, Verdict, Via};
use crate::replication::arn_bucket;
use crate::Server;
use roll_auth::scope::{Action, Outcome, Target};
use roll_auth::{Grant, Reach};
use s3_proto::xml::{self, Node};
use s3_proto::{Code, S3Error};
use s3_store::config::kind;
use s3_store::sends::{NotSent, Unsent};
use s3_store::setters::Sending;
use s3_store::validate::MAX_KEY_BYTES;
use s3_store::{Bucket, PendingEvent, ReplicateTask, ReplicationConfig, ReplicationRule, Setter, Store, StoreError, setters};
use serde::Serialize;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, OnceLock};

/// What writes reports, as bucket policies name it.
const SERVICE: &str = "s3.amazonaws.com";

const OBJECT: &str = "s3:ReplicateObject";
const TAGS: &str = "s3:ReplicateTags";
const MARKER: &str = "s3:ReplicateDelete";

/// What a replication rule does in its destination. Its replicas' tags may come later, so they're
/// always part of it.
fn actions(r: &ReplicationRule) -> &'static [&'static str] {
    if r.replicates_markers() { &[OBJECT, TAGS, MARKER] } else { &[OBJECT, TAGS] }
}

/// What's sent.
#[derive(Clone, Copy)]
enum What<'a> {
    /// A replica, made with the replication configuration's role.
    Replica { role: &'a str },
    Report,
}

/// A destination, with what it says about who writes there.
struct Dest {
    bucket: Bucket,
    /// `None`: its policy can't be read, so nothing is allowed.
    rules: Option<Access>,
}

impl Dest {
    fn load(store: &Store, bucket: Bucket) -> Result<Self, StoreError> {
        let rules = match Access::load_in(store, bucket.clone()) {
            Ok(a) => Some(a),
            Err(e) if e.code == Code::AccessDenied => None,
            Err(e) => return Err(StoreError::Unavailable(format!("the access rules of bucket {}: {}", bucket.name, e.message))),
        };
        Ok(Self { bucket, rules })
    }
}

/// The destinations one call asks about, each read once: a configuration may send into the same one
/// a thousand times.
#[derive(Default)]
struct Dests(HashMap<String, Option<Arc<Dest>>>);

impl Dests {
    /// How many are kept.
    const KEPT: usize = 64;

    /// `None`: no such bucket.
    fn get(&mut self, store: &Store, name: &str) -> Result<Option<Arc<Dest>>, StoreError> {
        if let Some(d) = self.0.get(name) {
            return Ok(d.clone());
        }
        let d = match store.bucket(name) {
            Ok(b) => Some(Arc::new(Dest::load(store, b)?)),
            Err(StoreError::NoSuchBucket(_)) => None,
            Err(e) => return Err(e),
        };
        if self.0.len() >= Self::KEPT {
            self.0.clear();
        }
        self.0.insert(name.to_string(), d.clone());
        Ok(d)
    }
}

/// Whether no key is `key`, or starts with it when it ends in [`ANY`]: it's longer than one may be.
/// A setting put before that was checked may have such a prefix.
fn too_long(key: &str) -> bool {
    key.trim_end_matches(ANY).len() > MAX_KEY_BYTES
}

/// How many bytes the prefixes of one replication configuration's rules have together, at most, for a
/// rule to be set: each is held against every pattern of two policies.
const PREFIXES: usize = 64 << 10;

/// Whether `rules` stay within [`PREFIXES`].
fn few<'a>(rules: impl Iterator<Item = &'a ReplicationRule>) -> Result<(), Refused> {
    if rules.map(|r| r.prefix().len()).sum::<usize>() > PREFIXES {
        return Err(Refused::No("The prefixes of a bucket's replication rules can be 64 KiB together at most".into()));
    }
    Ok(())
}

/// Do what may take a while, policies asked about many rules, without holding up what else this
/// thread serves.
fn apart<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(rt) if rt.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// From one bucket into another.
struct Way<'a> {
    store: &'a Store,
    source: &'a Bucket,
    to: &'a Bucket,
    /// [`Dest::rules`].
    rules: Option<&'a Access>,
    what: What<'a>,
    who: Principal,
}

impl<'a> Way<'a> {
    fn new(store: &'a Store, source: &'a Bucket, dest: &'a Dest, what: What<'a>) -> Result<Self, StoreError> {
        let who = match what {
            What::Report => Requester { service: Some(SERVICE.into()), ..Default::default() },
            What::Replica { role } => Requester {
                account: source.account_id.clone(),
                account_canonical: store.account(&source.account_id)?.map(|a| a.canonical).unwrap_or_default(),
                role: own_role(source, role).map(str::to_string),
                ..Default::default()
            },
        };
        Ok(Self { store, source, to: &dest.bucket, rules: dest.rules.as_ref(), what, who: Principal::Known(Box::new(who)) })
    }

    fn same_account(&self) -> bool {
        self.source.account_id == self.to.account_id
    }

    /// The destination's policy, where it's about this. A directory bucket's is about sessions.
    fn policy(&self) -> Option<&Policy> {
        self.rules?.policy.as_ref().filter(|_| !is_directory(&self.to.name))
    }

    /// What the destination's policy says about `action` on `key`, which may end in [`ANY`]. No
    /// policy is asked about a key that can't be ([`too_long`]).
    fn says(&self, key: &str, action: &str) -> Verdict {
        if too_long(key) {
            return Verdict { deny: true, allow: None };
        }
        self.asked(|p, who| p.evaluate(who, action, &resource_arn(&self.to.name, Some(key)), self))
    }

    fn asked(&self, ask: impl FnOnce(&Policy, &Principal) -> Verdict) -> Verdict {
        let Some(a) = self.rules else { return Verdict { deny: true, allow: None } };
        let mut v = self.policy().map(|p| ask(p, &self.who)).unwrap_or_default();
        // RestrictPublicBuckets: a public policy only serves AWS's services and the own account.
        if a.policy_public && a.block.restrict_public_buckets && !self.same_account() && matches!(self.what, What::Replica { .. }) {
            v.allow = None;
        }
        v
    }

    fn passes(&self, v: Verdict) -> bool {
        !v.deny && (self.same_account() || v.allow.is_some())
    }

    fn takes(&self, key: &str, action: &str) -> bool {
        self.passes(self.says(key, action))
    }

    /// What the destination leaves out of a setting that sends what's under `prefix` with `actions`.
    fn lacks(&self, prefix: &str, actions: &[&str]) -> Option<Why> {
        if too_long(prefix) {
            return Some(Why::Unsent(Unsent::NotAllowed));
        }
        let every = format!("{prefix}{ANY}");
        if actions.iter().all(|a| self.takes(&every, a)) {
            return None;
        }
        let under = resource_arn(&self.to.name, Some(prefix));
        // Tags go with an object, never alone.
        let some = actions.iter().filter(|a| **a != TAGS).any(|a| self.passes(self.asked(|p, who| p.evaluate_on(who, a, On::Part(&under), self))));
        Some(if some { Why::PartlyAllowed } else { Why::Unsent(Unsent::NotAllowed) })
    }
}

/// A role of the source's own account (another's can't act for it).
fn own_role<'a>(source: &Bucket, role: &'a str) -> Option<&'a str> {
    Some(role).filter(|r| r.strip_prefix("arn:aws:iam::").and_then(|r| r.strip_prefix(source.account_id.as_str())).is_some_and(|r| r.starts_with(":role/")))
}

impl Context for Way<'_> {
    fn values(&self, key: &str) -> Option<Vec<String>> {
        let report = matches!(self.what, What::Report);
        let role = match self.what {
            What::Replica { role } => own_role(self.source, role),
            What::Report => None,
        };
        let one = |v: String| Some(vec![v]);
        match key {
            "aws:sourcearn" if report => one(resource_arn(&self.source.name, None)),
            "aws:sourceaccount" if report => one(self.source.account_id.clone()),
            "aws:principalisawsservice" => one(report.to_string()),
            "aws:principalservicename" if report => one(SERVICE.into()),
            "s3:x-amz-acl" if report => one("bucket-owner-full-control".into()),
            "aws:principalaccount" if !report => one(self.source.account_id.clone()),
            "aws:principalarn" if !report => one(role.map_or_else(|| crate::identity::root_arn(&self.source.account_id), str::to_string)),
            "aws:principaltype" if !report => one(if role.is_some() { "AssumedRole" } else { "Account" }.into()),
            // It never leaves roll.
            "aws:securetransport" => one("true".into()),
            "aws:currenttime" => one(s3_proto::time::iso8601_ms(self.store.now())),
            "aws:epochtime" => one(self.store.now().div_euclid(1000).to_string()),
            "aws:resourceaccount" | "s3:resourceaccount" => one(self.to.account_id.clone()),
            _ => None,
        }
    }
}

// ---- At every write ----

/// What the destination of a replica says.
pub(crate) enum Takes {
    /// The bucket of this id takes it, and no other ([`Store::replicate`]).
    Yes(String),
    /// S3's failure reason, and what's missing.
    No(String),
    /// There was nothing to ask about: no such bucket, or nothing left to send.
    Nobody,
}

/// What the destination of `ev`, a replication row within roll, says to it.
pub(crate) fn takes_replica(store: &Store, ev: &PendingEvent) -> Result<Takes, StoreError> {
    let task: ReplicateTask = serde_json::from_str(&ev.body)?;
    let Some(source) = store.bucket_by_id(&ev.bucket_id)? else { return Ok(Takes::Nobody) };
    let to = match store.bucket(&task.destination) {
        Ok(b) => b,
        Err(StoreError::NoSuchBucket(_)) => return Ok(Takes::Nobody),
        Err(e) => return Err(e),
    };
    // What nearly every rule is.
    if source.account_id == to.account_id && !store.bucket_settings(&to.id)?.contains_key(kind::POLICY) {
        return Ok(Takes::Yes(to.id));
    }
    let needs: &[&str] = match store.get_object_version(&source.name, &ev.key, Some(&task.version_id)) {
        // Its ACL, retention and legal hold go with its tags.
        _ if task.metadata => &[OBJECT, TAGS],
        Ok(m) if !m.headers.tags.is_empty() => &[OBJECT, TAGS],
        Ok(_) => &[OBJECT],
        Err(StoreError::DeleteMarker { .. }) => &[MARKER],
        Err(StoreError::NoSuchKey(_) | StoreError::NoSuchVersion(..)) => return Ok(Takes::Nobody),
        Err(e) => return Err(e),
    };
    // A rule that's gone is nobody's: what it had queued goes where the policy still takes it.
    let cfg = store.replication(&source.name)?.unwrap_or_default();
    let dest = Dest::load(store, to)?;
    let way = Way::new(store, &source, &dest, What::Replica { role: &cfg.role })?;
    let Some(action) = needs.iter().find(|a| !way.takes(&ev.key, a)) else { return Ok(Takes::Yes(dest.bucket.id.clone())) };
    let reason = match *action {
        TAGS => "DstPutTaggingNotPermitted",
        MARKER => "DstDelObjNotPermitted",
        _ => "DstPutObjNotPermitted",
    };
    Ok(Takes::No(format!("{reason}: the policy of bucket {} doesn't let bucket {} write there ({action})", way.to.name, source.name)))
}

/// Whether bucket `to` takes the file `key` of an inventory report of `source` (`Err`: why not).
pub(crate) fn report_taken(store: &Store, source: &Bucket, to: &Bucket, key: &str) -> Result<(), String> {
    let dest = Dest::load(store, to.clone()).map_err(|e| e.to_string())?;
    if Way::new(store, source, &dest, What::Report).map_err(|e| e.to_string())?.takes(key, "s3:PutObject") {
        return Ok(());
    }
    Err(format!("the policy of bucket {} doesn't let bucket {} write its reports there (s3:PutObject)", to.name, source.name))
}

// ---- When it's set ----

/// Who sets it through the control plane.
pub enum By {
    /// Who came in through roll's gate.
    Gate(Caller),
    /// An IAM user signed in to the dashboard.
    Session { server: Arc<Server>, signed: Arc<Signed>, peer: Option<IpAddr>, user_agent: Option<String> },
}

impl By {
    fn ask<T>(&self, f: impl FnOnce(&Asker<'_>) -> T) -> T {
        match self {
            Self::Gate(c) => f(&Asker::Gate(c)),
            Self::Session { server, signed, peer, user_agent } => f(&Asker::Signed(&signed.ctx(server, Origin { peer: *peer, user_agent: user_agent.as_deref() }))),
        }
    }
}

/// A caller as roll's gate hands it on.
pub struct Caller {
    /// The person signed in, of whoever runs this roll.
    pub person: Option<String>,
    /// A scoped token's or a connection's, and the session of the person it's within, if any.
    pub grants: Vec<Grant>,
    /// What the gate says about a bucket that isn't the route's: about every one yes, for whoever
    /// runs this roll ([`roll_auth::Unheld`]). `None`: no gate said anything, so none is reached.
    pub reach: Option<Reach>,
}

impl Caller {
    /// Whether the gate lets them do `action` on bucket `to` as well.
    fn reaches(&self, store: &Store, to: &Bucket, action: Action) -> bool {
        // As it names a bucket (docs/permissions.md): `<account>/<bucket>`, the name alone in the
        // default account.
        self.reach.as_ref().is_some_and(|r| match to.account_id == store.default_account_id() {
            true => r.allows(&to.name, action),
            false => r.allows(&format!("{}/{}", to.account_id, to.name), action),
        })
    }
}

/// The same, with a session as the S3 request it stands for.
enum Asker<'a> {
    Gate(&'a Caller),
    Signed(&'a Ctx),
}

/// Why a setting isn't taken.
#[derive(Debug)]
pub enum Refused {
    /// In words for whoever asked.
    No(String),
    Store(StoreError),
}

impl From<StoreError> for Refused {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<Refused> for S3Error {
    fn from(e: Refused) -> Self {
        match e {
            Refused::No(why) => S3Error::msg(Code::InvalidRequest, why),
            Refused::Store(e) => crate::error::store_error(e),
        }
    }
}

/// For who comes with rules: one that asks a person first can't ask about a second bucket.
const ASKS: &str = "A rule that asks first doesn't count for a second bucket, it has to allow it";

/// `iam:PassRole` of a role to the service that replicates.
struct Passing<'a>(Cond<'a>);

impl Context for Passing<'_> {
    fn values(&self, key: &str) -> Option<Vec<String>> {
        if key == "iam:passedtoservice" { Some(vec![SERVICE.into()]) } else { self.0.values(key) }
    }
}

impl Asker<'_> {
    /// Whether this is whoever runs this roll, or acts for them on all of storage: they know its
    /// buckets, and only they send to a bucket outside it (the operator adds those, and no
    /// policy here speaks for them).
    fn runs_storage(&self, store: &Store) -> bool {
        match self {
            Asker::Gate(c) => c.reach.is_some() && c.grants.iter().all(|g| g.scope.outcome(&Target::Product { product: "storage".into() }, Action::Admin) == Outcome::Allow),
            Asker::Signed(ctx) => ctx.who().identity().is_some_and(|id| id.is_root() && !id.dead && id.account.id == store.default_account_id()),
        }
    }

    /// One answer for a bucket that isn't there and one that may not be sent to: which it is isn't
    /// said, since the asker may not be allowed to know.
    fn no(&self, source: &Bucket, to: &str) -> Refused {
        let asks = if self.has_rules() { format!(". {ASKS}") } else { String::new() };
        Refused::No(format!("Destination bucket must exist, and you and bucket {} must both be allowed to write to it: {to}{asks}", source.name))
    }

    /// Whether the rules of a token or a session decide what they may.
    fn has_rules(&self) -> bool {
        matches!(self, Asker::Gate(c) if !c.grants.is_empty())
    }

    /// Who it is, to be kept: an id, never a secret.
    fn id(&self) -> String {
        match self {
            Asker::Gate(c) => c.grants.first().map_or_else(|| c.person.clone().unwrap_or_else(|| setters::OPERATOR.into()), |g| match (g.kind, &g.user) {
                (roll_auth::GrantKind::Session, Some(u)) => u.to_string(),
                _ => g.id.to_string(),
            }),
            Asker::Signed(ctx) => match ctx.who() {
                Who::Anonymous => "anonymous".into(),
                Who::Key(k, id) if k.session.as_ref().is_some_and(|s| s.console) => id.caller_arn.clone(),
                Who::Key(k, id) => format!("{} {}", id.caller_arn, k.acting_key().unwrap_or(&k.id)),
            },
        }
    }

    /// Whether they may do `action` on `key` of bucket `to` themselves.
    fn may(&self, store: &Store, to: &Bucket, key: Option<&str>, action: &str, need: Need) -> bool {
        match self {
            Asker::Gate(c) => c.reaches(store, to, if need == Need::Admin { Action::Admin } else { Action::Write }),
            Asker::Signed(ctx) => authorize(ctx, ctx.who(), &to.name, key, action, need).is_ok(),
        }
    }

    /// Why `way` isn't theirs to make for every `key` ([`ANY`] at its end): what it is, for who may
    /// read the destination's policy anyway, and the one answer for everyone else.
    fn refused(&self, way: &Way<'_>, key: &str, action: &str) -> Refused {
        let (from, to) = (way.source, way.to);
        let reads = match self {
            Asker::Gate(c) => c.reaches(way.store, to, Action::Read),
            Asker::Signed(ctx) => authorize(ctx, ctx.who(), &to.name, None, "s3:GetBucketPolicy", Need::Admin).is_ok(),
        };
        if !reads {
            return self.no(from, &to.name);
        }
        let arn = resource_arn(&to.name, Some(key));
        let why = if !way.takes(key, action) {
            match way.policy().and_then(|p| p.denied_by(&way.who, action, &arn, way)) {
                Some(s) => format!("{s} of its policy denies it to bucket {}", from.name),
                None => format!("its policy doesn't allow it to bucket {}", from.name),
            }
        } else if let Some(s) = self.denied_by(way, key, action, &arn) {
            format!("{s} denies it to you")
        } else if self.has_rules() {
            format!("you aren't allowed it. {ASKS}")
        } else {
            "you aren't allowed it".into()
        };
        let which = match key.trim_end_matches(ANY) {
            "" => "every key".to_string(),
            prefix => format!("every key that starts with {prefix}"),
        };
        Refused::No(format!("Bucket {} has to take {action} for {which}: {why}", to.name))
    }

    /// The statement that denies them `action`.
    fn denied_by(&self, way: &Way<'_>, key: &str, action: &str, arn: &str) -> Option<String> {
        let Asker::Signed(ctx) = self else { return None };
        let cond = cond(ctx, &way.to.name, Some(key), &way.to.account_id);
        way.policy()
            .and_then(|p| p.denied_by(ctx.who().principal(), action, arn, &cond))
            .map(|s| format!("{s} of its policy"))
            .or_else(|| ctx.who().identity()?.denied_by(action, arn, &cond).map(|s| format!("{s} of your own policies")))
    }

    /// Whether they may have roll send as `role`.
    fn may_pass(&self, source: &Bucket, role: &str) -> bool {
        let Asker::Signed(ctx) = self else { return false };
        let Who::Key(_, id) = ctx.who() else { return false };
        id.account.id == source.account_id && id.verdict("iam:PassRole", role, &Passing(cond(ctx, "", None, &source.account_id)), false).allowed()
    }

    /// Whether `source` may be made to send `what` into bucket `to`, to every key under `prefix`,
    /// with `actions`.
    #[allow(clippy::too_many_arguments)]
    fn may_send(&self, store: &Store, dests: &mut Dests, source: &Bucket, to: &str, what: What<'_>, prefix: &str, actions: &[&str], need: Need) -> Result<(), Refused> {
        let every = format!("{prefix}{ANY}");
        if too_long(&every) {
            return Err(Refused::No(format!("What it writes starts with more than {MAX_KEY_BYTES} bytes, and no key is that long")));
        }
        let Some(dest) = dests.get(store, to)? else {
            // Whoever runs this roll is told so, by the checks after this one.
            return if self.runs_storage(store) { Ok(()) } else { Err(self.no(source, to)) };
        };
        let way = Way::new(store, source, &dest, what)?;
        for action in actions {
            let named = match what {
                // The policy names the role, so its owner said yes to it, whoever uses it.
                What::Replica { role } => way.says(&every, action).allow == Some(Via::Role) && self.may_pass(source, role),
                // It names the service. That's for who comes over S3, as on AWS: a token's rules and
                // the guardrails are roll's own, and always asked.
                What::Report => matches!(self, Asker::Signed(_)) && way.says(&every, action).allow == Some(Via::Direct),
            };
            if !way.takes(&every, action) || !(self.may(store, way.to, Some(&every), action, need) || (named && !way.same_account())) {
                return Err(self.refused(&way, &every, action));
            }
        }
        Ok(())
    }
}

/// The conditions of a request about something else than what it's for.
fn cond<'a>(ctx: &'a Ctx, bucket: &'a str, key: Option<&'a str>, account: &str) -> Cond<'a> {
    Cond { ctx, who: ctx.who(), bucket, key, resource_account: account.into(), tags: OnceLock::new(), owner: OnceLock::new(), prefix: None, ap: None, mode: None }
}

/// Whether `by` may give `source` the replication `cfg` (checked, its targets filled in). `Ok`:
/// what [`Store::set_replication_by`] keeps.
fn replication(store: &Store, source: &Bucket, cfg: &ReplicationConfig, by: &Asker<'_>) -> Result<Setter, Refused> {
    let seen = store.bucket_config(&source.name, kind::REPLICATION, "")?;
    let was: Option<ReplicationConfig> = seen.as_deref().and_then(|v| serde_json::from_str(v).ok());
    let anew: Vec<&ReplicationRule> = cfg.sends_anew(was.as_ref()).collect();
    // One from before that has more is still saved as it is, or with less.
    if !anew.is_empty() {
        few(cfg.rules.iter())?;
    }
    apart(|| {
        let mut dests = Dests::default();
        for r in anew {
            if r.target.is_some() {
                if !by.runs_storage(store) {
                    return Err(by.no(source, &r.destination));
                }
                continue;
            }
            rule(store, &mut dests, source, &cfg.role, r, by)?;
        }
        Ok(())
    })?;
    Ok(Setter { by: by.id(), seen })
}

/// Whether `by` may give `source` the rule `r` to another bucket of roll.
fn rule(store: &Store, dests: &mut Dests, source: &Bucket, role: &str, r: &ReplicationRule, by: &Asker<'_>) -> Result<(), Refused> {
    by.may_send(store, dests, source, &r.destination, What::Replica { role }, r.prefix(), actions(r), Need::Admin)
}

/// [`replication`] for PutBucketReplication.
pub(crate) fn put_replication(ctx: &Ctx, source: &Bucket, cfg: &ReplicationConfig) -> Result<Setter, Refused> {
    replication(ctx.store(), source, cfg, &Asker::Signed(ctx))
}

/// [`replication`] for the control plane.
pub fn may_replicate(store: &Store, source: &Bucket, cfg: &ReplicationConfig, by: &By) -> Result<Setter, Refused> {
    by.ask(|by| replication(store, source, cfg, by))
}

/// Whether `by` may have `source`'s setting `config` of `kind` send to the bucket `now` (its id) that
/// has the name `to` now, as if they set it anew. `Ok`: what [`Store::send_to_new`] keeps.
pub fn may_send_to_new(store: &Store, source: &Bucket, kind: &str, config: &str, to: &str, now: &str, by: &By) -> Result<Setter, Refused> {
    let seen = store.bucket_config(&source.name, kind, config)?;
    let gone = || Refused::No(format!("bucket {} has no such setting that sends to {to}", source.name));
    let stored = seen.as_deref().ok_or_else(gone)?;
    let d = match store.bucket(to) {
        Ok(d) if d.id == now => d,
        Ok(_) | Err(StoreError::NoSuchBucket(_)) => return Err(Refused::Store(StoreError::Conflict(format!("the bucket {to} isn't the one it was when you looked. Look again")))),
        Err(e) => return Err(e.into()),
    };
    let ask = |by: &Asker<'_>| {
        match kind {
            // As PutBucketLogging asks.
            kind::LOGGING => {
                if d.account_id != source.account_id || !by.may(store, &d, None, "s3:PutObject", Need::Write) {
                    return Err(by.no(source, to));
                }
            }
            kind::REPLICATION => {
                let cfg: ReplicationConfig = serde_json::from_str(stored).map_err(|_| gone())?;
                let mut dests = Dests::default();
                let there = || cfg.rules.iter().filter(|r| r.target.is_none() && r.destination == to);
                few(there())?;
                for r in there() {
                    rule(store, &mut dests, source, &cfg.role, r, by)?;
                }
            }
            kind::INVENTORY => {
                let (named, base) = xml::parse(stored.as_bytes()).ok().and_then(|n| report_to(&source.name, config, &n)).ok_or_else(gone)?;
                if named != to {
                    return Err(gone());
                }
                by.may_send(store, &mut Dests::default(), source, to, What::Report, &format!("{base}/"), &["s3:PutObject"], Need::Write)?;
            }
            _ => return Err(gone()),
        }
        Ok(Setter { by: by.id(), seen: seen.clone() })
    };
    apart(|| by.ask(ask))
}

/// An inventory configuration's destination bucket, and the key its reports start with.
fn report_to(source: &str, id: &str, cfg: &Node) -> Option<(String, String)> {
    let d = cfg.child("Destination")?.child("S3BucketDestination")?;
    let base = crate::inventory::base(source, id, d);
    Some((arn_bucket(d.text_of("Bucket")?)?.to_string(), base))
}

/// An inventory configuration to save.
pub(crate) struct Report {
    pub to: String,
    pub by: Setter,
    /// It sends something it didn't.
    pub anew: bool,
}

/// Whether the requester may give `source` the inventory configuration `n` (`v` as it's stored).
pub(crate) fn put_inventory(ctx: &Ctx, source: &Bucket, id: &str, n: &Node, v: &str) -> Result<Report, Refused> {
    let (store, by) = (ctx.store(), Asker::Signed(ctx));
    let seen = store.bucket_config(&source.name, kind::INVENTORY, id)?;
    let (to, base) = report_to(&source.name, id, n).ok_or_else(|| by.no(source, n.child("Destination").and_then(|d| d.child("S3BucketDestination")).and_then(|d| d.text_of("Bucket")).unwrap_or_default()))?;
    // Unchanged, or only turned off. (A `<` in a value is stored escaped.)
    let off = |s: &str| s.replacen("<IsEnabled>true</IsEnabled>", "<IsEnabled>false</IsEnabled>", 1);
    let anew = !seen.as_deref().is_some_and(|s| s == v || off(s) == v);
    if anew {
        store.bucket(&to).map(|_| ()).map_err(|e| if matches!(e, StoreError::NoSuchBucket(_)) { by.no(source, &to) } else { e.into() })?;
        by.may_send(store, &mut Dests::default(), source, &to, What::Report, &format!("{base}/"), &["s3:PutObject"], Need::Write)?;
    }
    Ok(Report { to, by: Setter { by: by.id(), seen }, anew })
}

// ---- What there is to look at ----

/// How many buckets' settings one call of [`listed`] reads, at most.
const PAGE: usize = 500;

/// It ends with the setting this much is reached in: 1 for each rule, and 1 for every 64 bytes of its
/// prefix, since each asks a policy ([`PREFIXES`]).
const WORK: usize = 1000;

/// Why a setting is in [`listed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// The destination's policy takes part of it: some keys, or no delete markers or tags.
    PartlyAllowed,
    /// It's from before roll asked whoever sets one. It goes on.
    Before,
    /// It sends nothing.
    #[serde(untagged)]
    Unsent(Unsent),
}

/// A setting that sends one bucket's contents into another, and that somebody should look at.
#[derive(Clone, Debug, Serialize)]
pub struct Listed {
    /// `logging`, `replication` or `inventory`.
    pub kind: String,
    /// The rule's or the configuration's id (logging has none).
    pub id: String,
    pub from: String,
    pub from_account: String,
    pub to: String,
    /// `None`: a bucket outside roll, on `target`, or none of that name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub why: Why,
}

/// What's to be looked at in one setting.
#[derive(Default)]
struct Looked {
    found: Vec<Listed>,
    /// As [`WORK`] counts it.
    work: usize,
    /// It's one from before that has more than [`PREFIXES`]: no policy was asked about the rest.
    cut: bool,
}

fn look(store: &Store, dests: &mut Dests, source: &Bucket, s: &Sending) -> Result<Looked, StoreError> {
    let (mut out, mut prefixes) = (Looked::default(), 0);
    let mut add = |id: &str, to: &str, target: Option<&str>, sent: Option<(What<'_>, &str, &[&str])>| -> Result<(), StoreError> {
        let prefix = sent.map_or("", |(_, p, _)| p);
        out.work += 1 + prefix.len() / 64;
        prefixes += prefix.len();
        let dest = if target.is_some() { None } else { dests.get(store, to)? };
        let mut why = if target.is_some() { None } else { store.unsent(&source.id, &s.kind, &s.id, to)?.map(Why::Unsent) };
        if why.is_none()
            && let Some((what, _, actions)) = sent
        {
            if prefixes > PREFIXES {
                out.cut = true;
            } else if let Some(d) = &dest {
                why = Way::new(store, source, d, what)?.lacks(prefix, actions);
            }
            if why.is_none() && store.set_by(&source.id, &s.kind, id, to, target)?.is_none() {
                why = Some(Why::Before);
            }
        }
        if let Some(why) = why {
            out.found.push(Listed { kind: s.kind.clone(), id: id.into(), from: source.name.clone(), from_account: source.account_id.clone(), to: to.into(), to_account: dest.map(|d| d.bucket.account_id.clone()), target: target.map(str::to_string), why });
        }
        Ok(())
    };
    match s.kind.as_str() {
        kind::REPLICATION => {
            let cfg: ReplicationConfig = serde_json::from_str(&s.value).unwrap_or_default();
            for r in cfg.rules.iter().filter(|r| r.enabled) {
                add(&r.id, &r.destination, r.target.as_deref(), Some((What::Replica { role: &cfg.role }, r.prefix(), actions(r))))?;
            }
        }
        kind::INVENTORY => {
            if let Ok(n) = xml::parse(s.value.as_bytes())
                && crate::inventory::enabled(&n)
                && let Some((to, base)) = report_to(&source.name, &s.id, &n)
            {
                let prefix = format!("{base}/");
                add(&s.id, &to, None, Some((What::Report, prefix.as_str(), &["s3:PutObject"][..])))?;
            }
        }
        // Whoever sets logging was always asked.
        _ => {
            if let Some(to) = serde_json::from_str::<serde_json::Value>(&s.value).ok().as_ref().and_then(|v| v["target_bucket"].as_str()) {
                add("", to, None, None)?;
            }
        }
    }
    Ok(out)
}

/// The settings that are on and send nothing ([`Why::Unsent`]) or less than they say
/// ([`Why::PartlyAllowed`]), or are from before whoever sets one was asked ([`Why::Before`]), of the
/// settings after `after`, and where the next call goes on (`None`: that was all). A page may be empty
/// with more to come. For whoever runs this roll: it names every account's buckets.
pub fn listed(store: &Store, after: Option<&str>) -> Result<(Vec<Listed>, Option<String>), StoreError> {
    let after = match after {
        None => None,
        Some(a) => {
            let mut p = a.splitn(3, ':');
            Some((p.next().unwrap_or_default(), p.next().ok_or_else(|| StoreError::InvalidArgument("invalid cursor".into()))?, p.next().unwrap_or_default()))
        }
    };
    apart(|| page(store, after))
}

fn page(store: &Store, after: Option<(&str, &str, &str)>) -> Result<(Vec<Listed>, Option<String>), StoreError> {
    let page = store.sending(after, PAGE)?;
    let cursor = |s: &Sending| format!("{}:{}:{}", s.bucket_id, s.kind, s.id);
    let mut next = page.last().filter(|_| page.len() == PAGE).map(cursor);
    let (mut out, mut dests, mut work) = (Vec::new(), Dests::default(), 0);
    for (i, s) in page.iter().enumerate() {
        if work >= WORK {
            next = Some(cursor(&page[i - 1]));
            break;
        }
        if let Some(source) = store.bucket_by_id(&s.bucket_id)? {
            let l = look(store, &mut dests, &source, s)?;
            work += l.work;
            out.extend(l.found);
        }
    }
    Ok((out, next))
}

/// `source`'s settings that send nothing, for whoever looks at the bucket: each bucket a setting names once.
/// It asks the destinations' policies, as many as a page of [`listed`], so a list of buckets takes the
/// store's own (`Store::not_sent`). With more than that, only what the store knows, or an error when
/// that's nothing.
pub fn not_sent(store: &Store, source: &Bucket) -> Result<Vec<NotSent>, StoreError> {
    apart(|| refused(store, source))
}

fn refused(store: &Store, source: &Bucket) -> Result<Vec<NotSent>, StoreError> {
    let mut out = store.not_sent(source)?;
    let (mut dests, mut work, mut cut) = (Dests::default(), 0, false);
    // One the store has no complaint about may still be refused by its destination.
    for (kind, id, value) in store.sending_of(source)? {
        if work >= WORK {
            cut = true;
            break;
        }
        let s = Sending { bucket_id: source.id.clone(), kind, id, value };
        let looked = look(store, &mut dests, source, &s)?;
        (work, cut) = (work + looked.work, cut || looked.cut);
        for l in looked.found {
            if l.why == Why::Unsent(Unsent::NotAllowed) && !out.iter().any(|n| (&n.kind, &n.id, &n.bucket) == (&s.kind, &s.id, &l.to)) {
                out.push(NotSent { kind: s.kind.clone(), id: s.id.clone(), bucket: l.to, why: Unsent::NotAllowed, now: None });
            }
        }
    }
    if cut && out.is_empty() {
        return Err(StoreError::Unavailable(format!("bucket {} has more settings that send than are asked about in one go", source.name)));
    }
    Ok(out)
}
