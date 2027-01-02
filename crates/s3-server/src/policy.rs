//! Bucket policies: parsing, validation (`MalformedPolicy`), evaluation and "is it public".
//!
//! A policy is the IAM JSON document S3 takes: `Version` (`2012-10-17` or `2008-10-17`), and
//! `Statement` as one object or an array of them, each with an optional `Sid`, `Effect`
//! (`Allow`/`Deny`), `Principal` or `NotPrincipal`, `Action` or `NotAction`, `Resource` or
//! `NotResource`, and an optional `Condition`.
//!
//! **Principals.** A principal matches a request when it is:
//!
//! - `"*"` or `{"AWS": "*"}`: anyone, including anonymous requests;
//! - the requester itself: an IAM user's ARN (`arn:aws:iam::<account>:user/<path><name>`), a
//!   roll account key's id (`{"AWS": "RK…"}`) or `arn:aws:iam::<account>:user/<key id>`, a role
//!   session's `arn:aws:sts::<account>:assumed-role/<role>/<session>`, a federated user's
//!   `arn:aws:sts::<account>:federated-user/<name>`, a key's canonical user id;
//! - the requester's role, `arn:aws:iam::<account>:role/<path><name>` (any session of it);
//! - the requester's account, `<account>`, `arn:aws:iam::<account>:root` or the account's
//!   canonical user id: as on AWS this *delegates* to the account (its root user, and whoever
//!   its own policies allow).
//!
//! [`Policy::evaluate`] says which of these matched ([`Via`]), since AWS treats them
//! differently: an allow naming the requester itself isn't bounded by its session policies or
//! permissions boundary, one naming its role is, and one naming its account needs the account's
//! identity policies to allow too (unless the requester is the account's root).
//! `Service` principals match only what roll writes itself as that service (an inventory report,
//! as `s3.amazonaws.com`: `sends.rs`); neither they nor `Federated` ones match an S3 request.
//!
//! **Evaluation**: a matching `Deny` wins; otherwise a matching `Allow` allows; otherwise the
//! policy has no say. Missing condition keys make a condition false, except for the negated
//! operators, `…IfExists` and `Null`, as in IAM. In a session policy, a condition on something roll
//! can't answer never makes an `Allow` match, and never keeps a `Deny` from matching
//! ([`Policy::decide_session`]).

use s3_proto::{Code, S3Error};
use serde_json::Value;
use std::collections::HashMap;
use std::net::IpAddr;

/// As a resource's last character: every key that goes on from there. An `Allow` is about it only
/// when it's about all of them, a `Deny` when it's about one. (A real key that ends in it is held to
/// the same, so it's never allowed more.)
pub(crate) const ANY: char = char::MAX;

/// What a policy is asked about.
#[derive(Clone, Copy, Debug)]
pub(crate) enum On<'a> {
    One(&'a str),
    /// Everything that starts so ([`ANY`]).
    All(&'a str),
    /// Some of what starts so: an `Allow` needs to be about one, a `Deny` about all.
    Part(&'a str),
    /// An access point, whose settings an action is about, and the bucket it's on, as ARNs. A statement that names the action itself is
    /// about the access point, as on AWS. One that reaches it through a wildcard is about the bucket, and a `Deny` whose `Resource` is
    /// the access point holds too.
    Point { point: &'a str, bucket: &'a str },
}

impl<'a> On<'a> {
    fn of(resource: &'a str) -> Self {
        resource.strip_suffix(ANY).map_or(On::One(resource), On::All)
    }
}

impl<'a> From<&'a str> for On<'a> {
    fn from(resource: &'a str) -> Self {
        On::of(resource)
    }
}

impl<'a> From<&'a String> for On<'a> {
    fn from(resource: &'a String) -> Self {
        On::of(resource)
    }
}

/// Largest policy document S3 accepts.
pub(crate) const MAX_POLICY_BYTES: usize = 20 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// No statement applies.
    None,
    Allow,
    Deny,
}

/// What a document is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// A bucket policy (principals, S3 actions and resources).
    Resource,
    /// An identity policy (no principals; any service's actions).
    Identity,
    /// A trust policy (principals, any service's actions, no resources).
    Trust,
    /// Any service's resource policy (the policy simulator's `ResourcePolicy`).
    AnyResource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    Allow,
    Deny,
}

#[derive(Clone, Debug, PartialEq)]
enum Principals {
    /// `"*"` or `{"AWS": "*"}`.
    Anyone,
    /// `app`: roles of the storage developer API's callers (`{"App": "authenticated"}`, `anon`,
    /// a JWT's own `role`, or `*` for any of them; `s3-api`).
    Some { aws: Vec<String>, canonical: Vec<String>, service: Vec<String>, federated: Vec<String>, app: Vec<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    StringEquals,
    StringNotEquals,
    StringEqualsIgnoreCase,
    StringNotEqualsIgnoreCase,
    StringLike,
    StringNotLike,
    NumericEquals,
    NumericNotEquals,
    NumericLessThan,
    NumericLessThanEquals,
    NumericGreaterThan,
    NumericGreaterThanEquals,
    DateEquals,
    DateNotEquals,
    DateLessThan,
    DateLessThanEquals,
    DateGreaterThan,
    DateGreaterThanEquals,
    Bool,
    IpAddress,
    NotIpAddress,
    ArnEquals,
    ArnLike,
    ArnNotEquals,
    ArnNotLike,
    Null,
}

impl Op {
    fn parse(s: &str) -> Option<Self> {
        use Op::*;
        Some(match s {
            "StringEquals" => StringEquals,
            "StringNotEquals" => StringNotEquals,
            "StringEqualsIgnoreCase" => StringEqualsIgnoreCase,
            "StringNotEqualsIgnoreCase" => StringNotEqualsIgnoreCase,
            "StringLike" => StringLike,
            "StringNotLike" => StringNotLike,
            "NumericEquals" => NumericEquals,
            "NumericNotEquals" => NumericNotEquals,
            "NumericLessThan" => NumericLessThan,
            "NumericLessThanEquals" => NumericLessThanEquals,
            "NumericGreaterThan" => NumericGreaterThan,
            "NumericGreaterThanEquals" => NumericGreaterThanEquals,
            "DateEquals" => DateEquals,
            "DateNotEquals" => DateNotEquals,
            "DateLessThan" => DateLessThan,
            "DateLessThanEquals" => DateLessThanEquals,
            "DateGreaterThan" => DateGreaterThan,
            "DateGreaterThanEquals" => DateGreaterThanEquals,
            "Bool" => Bool,
            "IpAddress" => IpAddress,
            "NotIpAddress" => NotIpAddress,
            "ArnEquals" => ArnEquals,
            "ArnLike" => ArnLike,
            "ArnNotEquals" => ArnNotEquals,
            "ArnNotLike" => ArnNotLike,
            "Null" => Null,
            _ => return None,
        })
    }

    /// Negated operators are true when the key is missing.
    fn negated(self) -> bool {
        use Op::*;
        matches!(self, StringNotEquals | StringNotEqualsIgnoreCase | StringNotLike | NumericNotEquals | DateNotEquals | NotIpAddress | ArnNotEquals | ArnNotLike)
    }

    /// How it compares, when its values are patterns.
    fn pattern(self) -> Option<fn(&[Place], &str) -> bool> {
        match self {
            Op::StringLike | Op::StringNotLike => Some(matches),
            // IAM: `ArnEquals` and `ArnLike` behave identically, and so do their opposites.
            Op::ArnEquals | Op::ArnLike | Op::ArnNotEquals | Op::ArnNotLike => Some(arn_matches),
            _ => None,
        }
    }

    /// One request value against one policy value (before negation).
    fn test(self, have: &str, want: &str) -> bool {
        use Op::*;
        if let Some(matches) = self.pattern() {
            return matches(&places(want).collect::<Vec<_>>(), have);
        }
        match self {
            StringEquals | StringNotEquals => have == want,
            StringEqualsIgnoreCase | StringNotEqualsIgnoreCase => have.eq_ignore_ascii_case(want),
            NumericEquals | NumericNotEquals | NumericLessThan | NumericLessThanEquals | NumericGreaterThan | NumericGreaterThanEquals => {
                let (Ok(h), Ok(w)) = (have.trim().parse::<f64>(), want.trim().parse::<f64>()) else { return false };
                match self {
                    NumericEquals | NumericNotEquals => h == w,
                    NumericLessThan => h < w,
                    NumericLessThanEquals => h <= w,
                    NumericGreaterThan => h > w,
                    _ => h >= w,
                }
            }
            DateEquals | DateNotEquals | DateLessThan | DateLessThanEquals | DateGreaterThan | DateGreaterThanEquals => {
                let (Some(h), Some(w)) = (parse_date(have), parse_date(want)) else { return false };
                match self {
                    DateEquals | DateNotEquals => h == w,
                    DateLessThan => h < w,
                    DateLessThanEquals => h <= w,
                    DateGreaterThan => h > w,
                    _ => h >= w,
                }
            }
            Bool => have.eq_ignore_ascii_case(want),
            IpAddress | NotIpAddress => ip_in(have, want),
            StringLike | StringNotLike | ArnEquals | ArnLike | ArnNotEquals | ArnNotLike => unreachable!("compared as patterns"),
            Null => unreachable!("Null is decided on presence"),
        }
    }
}

/// An ISO 8601 date-time or Unix seconds, as Unix ms.
fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Ok(n) = s.parse::<i64>() {
        return Some(n * 1000);
    }
    if let Some(ms) = s3_proto::time::parse_iso8601(s) {
        return Some(ms);
    }
    // A bare date.
    s3_proto::time::parse_iso8601(&format!("{s}T00:00:00Z"))
}

fn ip_in(have: &str, want: &str) -> bool {
    let Ok(ip) = have.parse::<IpAddr>() else { return false };
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    };
    match want.parse::<ipnet::IpNet>() {
        Ok(net) => net.contains(&ip),
        Err(_) => want.parse::<IpAddr>().is_ok_and(|w| w == ip),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetOp {
    Single,
    ForAnyValue,
    ForAllValues,
}

#[derive(Clone, Debug, PartialEq)]
struct Condition {
    op: Op,
    set: SetOp,
    if_exists: bool,
    /// Lowercase (condition keys are case-insensitive).
    key: String,
    /// As the policy spells it (what the policy simulator reports).
    name: String,
    values: Vec<String>,
    /// Policy variables (`${aws:username}`) are substituted (`Version` 2012-10-17).
    vars: bool,
}

/// One place of a pattern. A `*` or `?` stands for others only where the policy itself has it: what a
/// variable brings in is the caller's, and only ever itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// `*`: any run of characters.
    Run,
    /// `?`: any one.
    One,
    Is(char),
}

/// A pattern as the policy has it.
fn places(s: &str) -> impl Iterator<Item = Place> + '_ {
    s.chars().map(|c| match c {
        '*' => Place::Run,
        '?' => Place::One,
        c => Place::Is(c),
    })
}

/// What a pattern reads as, for the operators that know no wildcards.
fn text(p: &[Place]) -> String {
    let of = |p: &Place| match p {
        Place::Run => '*',
        Place::One => '?',
        Place::Is(c) => *c,
    };
    p.iter().map(of).collect()
}

/// Substitute IAM policy variables: `${key}` with the request's value of the condition key,
/// `${key, 'default'}` with a default (a pattern of the policy's own), `${*}`, `${?}` and `${$}` with
/// those characters. `None` when a variable has no value (what it's in then matches nothing, as in
/// IAM).
fn expand(s: &str, ctx: &dyn Context) -> Option<Vec<Place>> {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.extend(places(&rest[..i]));
        let after = &rest[i + 2..];
        let Some(j) = after.find('}') else {
            out.extend(places(&rest[i..]));
            return Some(out);
        };
        let inner = &after[..j];
        let (key, default) = match inner.split_once(',') {
            Some((k, d)) => (k.trim(), Some(d.trim().trim_matches('\''))),
            None => (inner.trim(), None),
        };
        let v = match key {
            "*" | "?" | "$" => Some(key.to_string()),
            k => ctx.values(&k.to_ascii_lowercase()).and_then(|v| v.into_iter().next()),
        };
        match v {
            Some(v) => out.extend(v.chars().map(Place::Is)),
            None => out.extend(places(default?)),
        }
        rest = &after[j + 1..];
    }
    out.extend(places(rest));
    Some(out)
}

/// The condition keys `${…}` policy variables in `s` name (not `${*}`, `${?}`, `${$}`).
fn variables(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        let after = &rest[i + 2..];
        let Some(j) = after.find('}') else { break };
        let key = after[..j].split(',').next().unwrap_or_default().trim();
        if !matches!(key, "*" | "?" | "$") && !key.is_empty() {
            out.push(key.to_string());
        }
        rest = &after[j + 1..];
    }
    out
}

impl Condition {
    fn holds(&self, ctx: &dyn Context) -> bool {
        let have = ctx.values(&self.key);
        if self.op == Op::Null {
            let missing = have.as_ref().is_none_or(|v| v.is_empty());
            return self.values.iter().any(|w| w.eq_ignore_ascii_case(if missing { "true" } else { "false" }));
        }
        let Some(have) = have else {
            return self.if_exists || self.op.negated() || self.set == SetOp::ForAllValues;
        };
        // Policy variables in the values (a value whose variable is missing matches nothing).
        let expanded: Option<Vec<Vec<Place>>> = (self.vars && self.values.iter().any(|v| v.contains("${"))).then(|| self.values.iter().filter_map(|v| expand(v, ctx)).collect());
        let matches_one = |h: &str| match (&expanded, self.op.pattern()) {
            (Some(all), Some(matches)) => all.iter().any(|w| matches(w, h)),
            (Some(all), None) => all.iter().any(|w| self.op.test(h, &text(w))),
            (None, _) => self.values.iter().any(|w| self.op.test(h, w)),
        };
        let positive = |h: &str| if self.op.negated() { !matches_one(h) } else { matches_one(h) };
        match self.set {
            SetOp::Single => have.first().is_some_and(|h| positive(h)),
            SetOp::ForAnyValue => have.iter().any(|h| positive(h)),
            SetOp::ForAllValues => have.iter().all(|h| positive(h)),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Statement {
    sid: Option<String>,
    effect: Effect,
    principal: Option<Principals>,
    not_principal: Option<Principals>,
    action: Option<Vec<String>>,
    not_action: Option<Vec<String>>,
    resource: Option<Vec<String>>,
    not_resource: Option<Vec<String>>,
    conditions: Vec<Condition>,
    /// Policy variables are substituted in resources and condition values.
    vars: bool,
}

/// Who's asking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Principal {
    Anonymous,
    /// An authenticated requester.
    Known(Box<Requester>),
}

/// An authenticated requester, as resource policies and ACLs see it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Requester {
    /// Its account's 12-digit id and canonical user id.
    pub account: String,
    pub account_canonical: String,
    /// The account's root user (or a session of it).
    pub root: bool,
    /// Ids and ARNs naming exactly this requester.
    pub direct: Vec<String>,
    /// Canonical user ids naming exactly this requester (a roll key's).
    pub direct_canonical: Vec<String>,
    /// Its role's ARN (role sessions).
    pub role: Option<String>,
    /// The OIDC provider ARN of a web identity (`AssumeRoleWithWebIdentity` trust policies'
    /// `Federated` principals).
    pub federated: Option<String>,
    /// A storage developer API caller's role (`anon`, `authenticated`, or its JWT's `role`):
    /// what `App` principals name.
    pub app_role: Option<String>,
    /// roll itself, writing as this AWS service (it has no account): what `Service` principals
    /// name.
    pub service: Option<String>,
}

impl Principal {
    pub fn requester(&self) -> Option<&Requester> {
        match self {
            Principal::Known(r) => Some(r),
            Principal::Anonymous => None,
        }
    }
}

/// How an `Allow` named the requester (AWS evaluates them differently).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Via {
    /// Its account (`<account>`, `arn:aws:iam::<account>:root`, the account's canonical id):
    /// delegated to the account's own policies.
    Account,
    /// Its role (bounded by its session policies and permissions boundary).
    Role,
    /// Itself, or anyone (`*`).
    Direct,
}

/// A policy's say on a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub deny: bool,
    /// The most direct way a matching `Allow` named the requester.
    pub allow: Option<Via>,
}

impl Verdict {
    pub fn decision(self) -> Decision {
        if self.deny {
            Decision::Deny
        } else if self.allow.is_some() {
            Decision::Allow
        } else {
            Decision::None
        }
    }
}

/// Condition values of the request.
pub(crate) trait Context {
    /// The values of a condition key (lowercase), `None` when the request doesn't have it.
    fn values(&self, key: &str) -> Option<Vec<String>>;

    /// Whether a condition key's value is another one for each object, where many are asked about
    /// at once ([`On::All`]): a `Deny` that depends on it may then hold, an `Allow` may not.
    fn varies(&self, _key: &str) -> bool {
        false
    }
}

impl Principals {
    fn matches(&self, who: &Principal) -> Option<Via> {
        let Principals::Some { aws, canonical, service, federated, app } = self else { return Some(Via::Direct) };
        let r = match who {
            Principal::Known(r) => r,
            Principal::Anonymous => return aws.iter().any(|a| a == "*").then_some(Via::Direct),
        };
        let account = if r.root { Via::Direct } else { Via::Account };
        let root_arn = format!("arn:aws:iam::{}:root", r.account);
        let mut best: Option<Via> = None;
        let mut see = |v: Via| best = best.max(Some(v));
        for a in aws {
            if a == "*" || r.direct.iter().any(|d| d == a) {
                see(Via::Direct);
            } else if r.role.as_deref() == Some(a.as_str()) {
                see(Via::Role);
            } else if !r.account.is_empty() && (*a == r.account || *a == root_arn) {
                see(account);
            }
        }
        for c in canonical {
            if r.direct_canonical.iter().any(|d| d == c) {
                see(Via::Direct);
            } else if *c == r.account_canonical {
                see(account);
            }
        }
        if r.federated.as_ref().is_some_and(|f| federated.contains(f)) {
            see(Via::Direct);
        }
        if r.service.as_ref().is_some_and(|s| service.contains(s)) {
            see(Via::Direct);
        }
        if r.app_role.as_ref().is_some_and(|role| app.iter().any(|a| a == "*" || a == role)) {
            see(Via::Direct);
        }
        best
    }

    fn anyone(&self) -> bool {
        match self {
            Principals::Anyone => true,
            // The developer API's anonymous role is anyone holding the (public) anon key.
            Principals::Some { aws, app, .. } => aws.iter().any(|a| a == "*") || app.iter().any(|a| a == "*" || a == "anon"),
        }
    }
}

/// A name an `Allow`'s principals give ([`Policy::allows_others`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Named<'a> {
    /// An `AWS` principal: an account id, an IAM or STS ARN, a roll access key id (`*` too).
    Aws(&'a str),
    /// A `CanonicalUser` principal (lowercase hex).
    Canonical(&'a str),
}

/// A parsed bucket policy.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Policy {
    statements: Vec<Statement>,
}

fn malformed(why: impl Into<String>) -> S3Error {
    S3Error::msg(Code::MalformedPolicy, why)
}

/// A string or an array of strings.
fn strings(v: &Value, what: &str) -> Result<Vec<String>, S3Error> {
    match v {
        Value::String(s) => Ok(vec![s.clone()]),
        Value::Array(a) if !a.is_empty() => a.iter().map(|x| x.as_str().map(str::to_string).ok_or_else(|| malformed(format!("{what} values must be strings")))).collect(),
        _ => Err(malformed(format!("{what} must be a string or a non-empty array of strings"))),
    }
}

/// Condition values: strings, numbers or booleans, alone or in an array.
fn condition_values(v: &Value) -> Result<Vec<String>, S3Error> {
    let one = |x: &Value| match x {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        _ => Err(malformed("Condition values must be strings, numbers or booleans")),
    };
    match v {
        Value::Array(a) if !a.is_empty() => a.iter().map(one).collect(),
        Value::Array(_) => Err(malformed("Condition values can't be empty")),
        x => Ok(vec![one(x)?]),
    }
}

fn principals(v: &Value) -> Result<Principals, S3Error> {
    match v {
        Value::String(s) if s == "*" => Ok(Principals::Anyone),
        Value::Object(m) if !m.is_empty() => {
            let mut aws = Vec::new();
            let mut canonical = Vec::new();
            let mut service = Vec::new();
            let mut federated = Vec::new();
            let mut app = Vec::new();
            for (k, v) in m {
                let vals = strings(v, "Principal")?;
                match k.as_str() {
                    "AWS" => {
                        for a in &vals {
                            if !valid_aws_principal(a) {
                                return Err(malformed("Invalid principal in policy"));
                            }
                        }
                        aws.extend(vals);
                    }
                    "CanonicalUser" => {
                        if vals.iter().any(|c| c.len() != 64 || !c.bytes().all(|b| b.is_ascii_hexdigit())) {
                            return Err(malformed("Invalid principal in policy"));
                        }
                        canonical.extend(vals.into_iter().map(|c| c.to_ascii_lowercase()));
                    }
                    // What roll writes as an AWS service; never an S3 request.
                    "Service" => service.extend(vals),
                    // OIDC providers (web identities in trust policies).
                    "Federated" => federated.extend(vals),
                    // Developer API roles (`s3-api`); they never match an S3 request.
                    "App" => {
                        if vals.iter().any(|r| r.is_empty() || r.len() > 64 || !r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'*')) {
                            return Err(malformed("Invalid principal in policy"));
                        }
                        app.extend(vals);
                    }
                    _ => return Err(malformed("Invalid principal in policy")),
                }
            }
            Ok(Principals::Some { aws, canonical, service, federated, app })
        }
        _ => Err(malformed("Invalid principal in policy")),
    }
}

/// `*`, an account id, an IAM ARN, or a roll access key id.
fn valid_aws_principal(a: &str) -> bool {
    a == "*"
        || (a.len() == 12 && a.bytes().all(|b| b.is_ascii_digit()))
        || ((a.starts_with("arn:aws:iam::") || a.starts_with("arn:aws:sts::")) && a.len() > 13 && !a.contains('*'))
        || (!a.is_empty() && a.len() <= 128 && a.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// `identity`: in an identity policy, which may name what is done to access points too. A bucket's or an access point's own policy can't,
/// as on AWS.
fn validate_action(a: &str, identity: bool) -> Result<(), S3Error> {
    if a == "*" {
        return Ok(());
    }
    let invalid = || malformed("Policy has invalid action");
    // `s3express:` for directory buckets (S3 Express One Zone).
    let (name, known) = match a.split_once(':') {
        Some((service, name)) if service.eq_ignore_ascii_case("s3") => (name, ACTIONS),
        Some((service, name)) if service.eq_ignore_ascii_case("s3express") => (name, crate::directory::ACTIONS),
        _ => return Err(invalid()),
    };
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'*' || b == b'?') {
        return Err(invalid());
    }
    if !name.contains(['*', '?']) && !known.iter().any(|k| k.eq_ignore_ascii_case(name)) && !(identity && is_point_action(a)) {
        return Err(invalid());
    }
    Ok(())
}

/// `*`, or an S3 ARN of this bucket (`arn:aws:s3:::bucket` or `arn:aws:s3:::bucket/key…`,
/// with wildcards).
fn validate_resource(r: &str, bucket: &str) -> Result<(), S3Error> {
    if r == "*" {
        return Ok(());
    }
    let invalid = || malformed("Policy has invalid resource");
    let rest = r.strip_prefix("arn:").ok_or_else(invalid)?;
    let (partition, rest) = rest.split_once(':').ok_or_else(invalid)?;
    if partition.is_empty() || !partition.bytes().all(|b| b.is_ascii_lowercase() || b == b'-' || b == b'*') {
        return Err(invalid());
    }
    // A directory bucket: `arn:aws:s3express:<region>:<account>:bucket/<bucket>`.
    let b = match rest.strip_prefix("s3express:") {
        Some(express) => {
            let (_region, rest) = express.split_once(':').ok_or_else(invalid)?;
            let (_account, rest) = rest.split_once(':').ok_or_else(invalid)?;
            let name = rest.strip_prefix("bucket/").ok_or_else(invalid)?;
            name.split('/').next().unwrap_or_default()
        }
        None => rest.strip_prefix("s3:::").ok_or_else(invalid)?.split('/').next().unwrap_or_default(),
    };
    // The resource must be (able to be) this bucket.
    if b.is_empty() || !wildcard(b, bucket, false) {
        return Err(invalid());
    }
    Ok(())
}

/// The resource patterns that mean on `branch` what `r` means on `parent`: between them they match
/// `<branch>…` where `r` matches `<parent>…`. None, if `r` isn't about `parent`.
fn resources_of_branch(r: &str, parent: &str, branch: &str) -> Vec<String> {
    if r == "*" {
        return vec![r.into()];
    }
    let Some(at) = r.find(":s3:::").map(|i| i + 6).or_else(|| r.find(":bucket/").map(|i| i + 8)) else { return Vec::new() };
    let (head, tail) = r.split_at(at);
    // Several `*` in a row say what one says.
    let mut tail: Vec<char> = tail.chars().collect();
    tail.dedup_by(|b, a| *a == '*' && *b == '*');
    // The name has no `/`, so the pattern has come to its end before its own first one. It may do so in
    // more than one place (`a*b*`), and a `*` that took the last of the name goes on taking.
    let name = tail.iter().position(|c| *c == '/').unwrap_or(tail.len());
    let mut out = Vec::new();
    // A longer one has more to say than the name has characters.
    for i in 1..=name.min(2 * parent.len() + 1) {
        if tail.get(i) == Some(&'*') || !wildcard(&tail[..i].iter().collect::<String>(), parent, false) {
            continue;
        }
        let rest: String = tail[if tail[i - 1] == '*' { i - 1 } else { i }..].iter().collect();
        let said = format!("{head}{branch}{rest}");
        if !out.contains(&said) {
            out.push(said);
        }
    }
    out
}

impl Policy {
    /// The policy `doc` of bucket `parent` as it reads for its branch `branch`, and whether it's public;
    /// with `denies`, only what it denies. `Some(None)`: there's nothing of it left. `None`: it can't be
    /// said of the branch (a resource that isn't about `parent`, or more than a policy may have).
    pub(crate) fn of_branch(doc: &str, parent: &str, branch: &str, denies: bool) -> Option<Option<(String, bool)>> {
        fn one(s: &mut Value, parent: &str, branch: &str) -> Option<()> {
            for field in ["Resource", "NotResource"] {
                let Some(r) = s.get_mut(field) else { continue };
                let mut now = Vec::new();
                for r in r.as_array().map_or_else(|| std::slice::from_ref(&*r), Vec::as_slice) {
                    let of = resources_of_branch(r.as_str()?, parent, branch);
                    if of.is_empty() {
                        return None;
                    }
                    now.extend(of.into_iter().map(Value::String));
                }
                *r = Value::Array(now);
            }
            Some(())
        }
        let mut v: Value = serde_json::from_str(doc).ok()?;
        let statements = v.get_mut("Statement")?;
        let mut now = match statements.take() {
            Value::Array(all) => all,
            s => vec![s],
        };
        if denies {
            now.retain(|s| s["Effect"] != "Allow");
        }
        if now.is_empty() {
            return Some(None);
        }
        now.iter_mut().try_for_each(|s| one(s, parent, branch))?;
        *statements = Value::Array(now);
        let doc = v.to_string();
        let public = Self::parse(doc.as_bytes(), branch).ok()?.is_public();
        Some(Some((doc, public)))
    }

    /// Parse and validate a policy document for `bucket` (`PutBucketPolicy`).
    pub(crate) fn parse(doc: &[u8], bucket: &str) -> Result<Self, S3Error> {
        Self::parse_for(doc, Some(bucket))
    }

    /// Parse a stored policy (validated when it was put; its resources aren't checked again).
    pub(crate) fn load(doc: &[u8]) -> Result<Self, S3Error> {
        Self::parse_for(doc, None)
    }

    /// Parse an identity policy: a role's inline policy or a session policy (no `Principal`;
    /// any resource; other services' actions are accepted and never match). At most `max`
    /// bytes.
    pub(crate) fn parse_identity(doc: &[u8], max: usize) -> Result<Self, S3Error> {
        Self::parse_as(doc, None, Mode::Identity, max)
    }

    /// Parse a role's trust policy (`AssumeRolePolicyDocument`): principals, `sts:` actions,
    /// no resources.
    pub(crate) fn parse_trust(doc: &[u8], max: usize) -> Result<Self, S3Error> {
        Self::parse_as(doc, None, Mode::Trust, max)
    }

    /// Parse any service's resource policy (principals, any actions and resources): what the
    /// policy simulator takes as `ResourcePolicy`.
    pub(crate) fn parse_resource_any(doc: &[u8], max: usize) -> Result<Self, S3Error> {
        Self::parse_as(doc, None, Mode::AnyResource, max)
    }

    fn parse_for(doc: &[u8], bucket: Option<&str>) -> Result<Self, S3Error> {
        Self::parse_as(doc, bucket, Mode::Resource, MAX_POLICY_BYTES)
    }

    fn parse_as(doc: &[u8], bucket: Option<&str>, mode: Mode, max: usize) -> Result<Self, S3Error> {
        let identity = mode == Mode::Identity;
        let any_service = mode != Mode::Resource;
        if doc.len() > max {
            return Err(malformed("Policy exceeds the maximum allowed document size."));
        }
        let text = std::str::from_utf8(doc).map_err(|_| malformed("Policies must be valid JSON"))?;
        if !text.trim_start().starts_with('{') {
            return Err(S3Error::new(Code::MalformedPolicy));
        }
        let v: Value = serde_json::from_str(text).map_err(|e| malformed(format!("Policies must be valid JSON: {e}")))?;
        let top = v.as_object().ok_or_else(|| S3Error::new(Code::MalformedPolicy))?;
        for k in top.keys() {
            if !matches!(k.as_str(), "Version" | "Id" | "Statement") {
                return Err(malformed(format!("Unknown field {k}")));
            }
        }
        // Policy variables only exist in 2012-10-17 policies, as in IAM.
        let vars = match top.get("Version") {
            None => false,
            Some(Value::String(s)) if s == "2012-10-17" => true,
            Some(Value::String(s)) if s == "2008-10-17" => false,
            Some(_) => return Err(malformed("Invalid policy version")),
        };
        let stmts: Vec<&Value> = match top.get("Statement") {
            Some(Value::Array(a)) if !a.is_empty() => a.iter().collect(),
            Some(o @ Value::Object(_)) => vec![o],
            _ => return Err(malformed("Missing required field Statement")),
        };
        let mut sids = std::collections::HashSet::new();
        let mut statements = Vec::with_capacity(stmts.len());
        for s in stmts {
            let m = s.as_object().ok_or_else(|| malformed("Statements must be objects"))?;
            for k in m.keys() {
                if !matches!(k.as_str(), "Sid" | "Effect" | "Principal" | "NotPrincipal" | "Action" | "NotAction" | "Resource" | "NotResource" | "Condition") {
                    return Err(malformed(format!("Unknown field {k}")));
                }
            }
            let mut named = None;
            if let Some(sid) = m.get("Sid") {
                let sid = sid.as_str().ok_or_else(|| malformed("Sid must be a string"))?;
                if !sid.is_empty() && !sids.insert(sid.to_string()) {
                    return Err(malformed("Statement IDs (SID) in a single policy must be unique"));
                }
                named = Some(sid.to_string()).filter(|s| !s.is_empty());
            }
            let effect = match m.get("Effect").and_then(Value::as_str) {
                Some("Allow") => Effect::Allow,
                Some("Deny") => Effect::Deny,
                Some(e) => return Err(malformed(format!("Invalid effect: {e}"))),
                None => return Err(malformed("Missing required field Effect")),
            };
            let (principal, not_principal) = if identity {
                if m.contains_key("Principal") || m.contains_key("NotPrincipal") {
                    return Err(malformed("Policy document should not specify a principal."));
                }
                (Some(Principals::Anyone), None)
            } else {
                (m.get("Principal").map(principals).transpose()?, m.get("NotPrincipal").map(principals).transpose()?)
            };
            if principal.is_some() == not_principal.is_some() {
                return Err(malformed("Missing required field Principal"));
            }
            // AWS only supports `NotPrincipal` with Deny. Refused on a new policy; a stored one
            // (from before this check) still loads as it was.
            if bucket.is_some() && effect == Effect::Allow && not_principal.is_some() {
                return Err(malformed("NotPrincipal is only supported with Effect Deny"));
            }
            let action = m.get("Action").map(|v| strings(v, "Action")).transpose()?;
            let not_action = m.get("NotAction").map(|v| strings(v, "NotAction")).transpose()?;
            if action.is_some() == not_action.is_some() {
                return Err(malformed("Missing required field Action"));
            }
            for a in action.iter().chain(not_action.iter()).flatten() {
                match a.split_once(':') {
                    // Another service's action in an identity or trust policy (`sts:…`, `kms:…`).
                    Some((svc, name)) if any_service && !svc.eq_ignore_ascii_case("s3") => {
                        if svc.is_empty() || !svc.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') || name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'*' || b == b'?') {
                            return Err(malformed("Policy has invalid action"));
                        }
                    }
                    _ => validate_action(a, identity)?,
                }
            }
            let mut resource = m.get("Resource").map(|v| strings(v, "Resource")).transpose()?;
            let not_resource = m.get("NotResource").map(|v| strings(v, "NotResource")).transpose()?;
            if mode == Mode::Trust {
                // The role is the resource of a trust policy.
                if resource.is_some() || not_resource.is_some() {
                    return Err(malformed("Has prohibited field Resource"));
                }
                resource = Some(vec!["*".into()]);
            }
            if resource.is_some() == not_resource.is_some() {
                return Err(malformed("Missing required field Resource"));
            }
            if let Some(bucket) = bucket {
                for r in resource.iter().chain(not_resource.iter()).flatten() {
                    validate_resource(r, bucket)?;
                }
            }
            let mut conditions = Vec::new();
            if let Some(c) = m.get("Condition") {
                let c = c.as_object().ok_or_else(|| malformed("Condition must be an object"))?;
                for (op_name, block) in c {
                    let (set, rest) = if let Some(r) = op_name.strip_prefix("ForAnyValue:") {
                        (SetOp::ForAnyValue, r)
                    } else if let Some(r) = op_name.strip_prefix("ForAllValues:") {
                        (SetOp::ForAllValues, r)
                    } else {
                        (SetOp::Single, op_name.as_str())
                    };
                    let (base, if_exists) = match rest.strip_suffix("IfExists") {
                        Some(b) if b != "Null" => (b, true),
                        _ => (rest, false),
                    };
                    let op = Op::parse(base).ok_or_else(|| malformed(format!("Invalid Condition type : {op_name}")))?;
                    let block = block.as_object().filter(|b| !b.is_empty()).ok_or_else(|| malformed(format!("Invalid Condition block for {op_name}")))?;
                    for (key, vals) in block {
                        let mut values = condition_values(vals)?;
                        // AWS's own examples write `REST-query-string`.
                        if key.eq_ignore_ascii_case("s3:authType") {
                            values.iter_mut().filter(|v| !v.contains("${")).for_each(|v| v.make_ascii_uppercase());
                        }
                        if op == Op::IpAddress || op == Op::NotIpAddress {
                            for v in &values {
                                if v.parse::<ipnet::IpNet>().is_err() && v.parse::<IpAddr>().is_err() {
                                    return Err(malformed(format!("Invalid IP address: {v}")));
                                }
                            }
                        }
                        if matches!(op, Op::Bool | Op::Null) && values.iter().any(|v| !v.eq_ignore_ascii_case("true") && !v.eq_ignore_ascii_case("false")) {
                            return Err(malformed(format!("{op_name} takes true or false")));
                        }
                        conditions.push(Condition { op, set, if_exists, key: key.to_ascii_lowercase(), name: key.clone(), values, vars });
                    }
                }
            }
            statements.push(Statement { sid: named, effect, principal, not_principal, action, not_action, resource, not_resource, conditions, vars });
        }
        Ok(Self { statements })
    }

    /// Whether roll can decide everything the policy asks, checked as one is saved: a condition on
    /// something roll never knows would be false (or true) for every request, and nobody would see.
    /// A stored policy is read as it is.
    pub(crate) fn decidable(&self) -> Result<(), S3Error> {
        self.decidable_for(|_| vec![Asked::Bucket])
    }

    /// [`Policy::decidable`] for an identity policy: what a statement asks of the services roll
    /// serves. One only about other services' actions decides nothing here.
    pub(crate) fn decidable_identity(&self) -> Result<(), S3Error> {
        self.decidable_for(Statement::asked)
    }

    /// Whether an identity policy may be saved, or sent with a call for a session: with a name of [`POINT_ACTIONS`] not yet. This version
    /// reads them and decides by them; the next one takes them.
    pub(crate) fn storable(&self) -> Result<(), S3Error> {
        let names = self.statements.iter().flat_map(|s| s.action.iter().chain(&s.not_action)).flatten();
        match names.into_iter().find(|a| is_point_action(a)) {
            Some(a) => Err(malformed(format!("{a} can't be named in a policy yet, but will be soon. Until then a wildcard like s3:* covers it."))),
            None => Ok(()),
        }
    }

    /// [`Policy::decidable`] for a role's trust policy, which only STS reads.
    pub(crate) fn decidable_trust(&self) -> Result<(), S3Error> {
        self.decidable_for(|_| vec![Asked::Sts])
    }

    fn decidable_for(&self, asked: impl Fn(&Statement) -> Vec<Asked>) -> Result<(), S3Error> {
        for s in &self.statements {
            // Only for AWS's services, which never ask roll for anything.
            if matches!(&s.principal, Some(Principals::Some { aws, canonical, federated, app, .. }) if [aws, canonical, federated, app].iter().all(|p| p.is_empty())) {
                continue;
            }
            for by in asked(s) {
                for c in &s.conditions {
                    c.decidable(by)?;
                }
                let texts = s.resource.iter().chain(&s.not_resource).flatten().chain(s.conditions.iter().flat_map(|c| &c.values));
                if let Some(k) = texts.filter(|_| s.vars).flat_map(|t| variables(t)).find(|k| !by.knows(&k.to_ascii_lowercase())) {
                    return Err(by.unknown(&k));
                }
            }
        }
        Ok(())
    }

    /// The policy's say on `who` doing `action` on `resource` (an ARN, which may end in [`ANY`]).
    pub(crate) fn evaluate(&self, who: &Principal, action: &str, resource: &str, ctx: &dyn Context) -> Verdict {
        self.evaluate_on(who, action, On::of(resource), ctx)
    }

    pub(crate) fn evaluate_on(&self, who: &Principal, action: &str, on: On<'_>, ctx: &dyn Context) -> Verdict {
        self.evaluate_as(who, action, on, ctx, None)
    }

    fn evaluate_as(&self, who: &Principal, action: &str, on: On<'_>, ctx: &dyn Context, strict: Option<Asked>) -> Verdict {
        let mut v = Verdict::default();
        for s in &self.statements {
            let Some(via) = s.applies(who, action, on, ctx, strict) else { continue };
            match s.effect {
                Effect::Deny => {
                    v.deny = true;
                    return v;
                }
                Effect::Allow => v.allow = v.allow.max(Some(via)),
            }
        }
        v
    }

    /// The statement [`Policy::evaluate`] refuses for, as a person finds it in the document: its
    /// `Sid`, else which one it is.
    pub(crate) fn denied_by(&self, who: &Principal, action: &str, resource: &str, ctx: &dyn Context) -> Option<String> {
        let (i, s) = self.statements.iter().enumerate().find(|(_, s)| s.effect == Effect::Deny && s.applies(who, action, On::of(resource), ctx, None).is_some())?;
        Some(s.sid.as_ref().map_or_else(|| format!("statement {}", i + 1), |sid| format!("statement \"{sid}\"")))
    }

    /// An identity policy's say (no principals): Deny, Allow or nothing.
    pub(crate) fn decide<'a>(&self, action: &str, on: impl Into<On<'a>>, ctx: &dyn Context) -> Decision {
        self.evaluate_on(&Principal::Anonymous, action, on.into(), ctx).decision()
    }

    /// [`Policy::decide`] for a session policy. Apps send those themselves, so one that asks
    /// something roll can't answer isn't refused: its `Allow` doesn't match then, and its `Deny`
    /// does, as if the answer were the strictest one.
    pub(crate) fn decide_session<'a>(&self, action: &str, on: impl Into<On<'a>>, ctx: &dyn Context) -> Decision {
        self.evaluate_as(&Principal::Anonymous, action, on.into(), ctx, Some(Asked::by(action))).decision()
    }

    /// The statements (by index, in document order) that apply to `who` doing `action` on
    /// `resource`, and whether each is a `Deny`: what [`Policy::evaluate`] decided from (the
    /// policy simulator's `MatchedStatements`).
    pub(crate) fn matching<'a>(&self, who: &Principal, action: &str, on: impl Into<On<'a>>, ctx: &dyn Context) -> Vec<(usize, bool)> {
        let on = on.into();
        self.statements.iter().enumerate().filter(|(_, s)| s.applies(who, action, on, ctx, None).is_some()).map(|(i, s)| (i, s.effect == Effect::Deny)).collect()
    }

    /// The condition keys (as spelled) of the statements about `action` on `resource`, and the
    /// keys their policy variables use: what a request must supply for them to be decided (the
    /// policy simulator's `MissingContextValues`). Without an action, every statement's.
    pub(crate) fn condition_keys<'a>(&self, action: Option<&str>, on: impl Into<On<'a>>, ctx: &dyn Context) -> Vec<String> {
        let on = on.into();
        let mut out: Vec<String> = Vec::new();
        for s in &self.statements {
            if let Some(a) = action {
                let action_ok = match (&s.action, &s.not_action) {
                    (Some(x), _) => x.iter().any(|p| wildcard(p, a, true)),
                    (None, Some(nx)) => !nx.iter().any(|p| wildcard(p, a, true)),
                    _ => false,
                };
                let resource_ok = s.about(a, on, |resource| match (&s.resource, &s.not_resource) {
                    (Some(r), _) => r.iter().any(|p| p.contains("${") || s.resource_matches(p, resource, None, ctx)),
                    (None, Some(nr)) => !nr.iter().any(|p| !p.contains("${") && s.resource_matches(p, resource, None, ctx)),
                    _ => false,
                });
                if !action_ok || !resource_ok {
                    continue;
                }
            }
            let mut keys: Vec<String> = s.conditions.iter().map(|c| c.name.clone()).collect();
            if s.vars {
                for text in s.resource.iter().chain(s.not_resource.iter()).flatten().chain(s.conditions.iter().flat_map(|c| c.values.iter())) {
                    keys.extend(variables(text));
                }
            }
            for k in keys {
                if !out.iter().any(|o| o.eq_ignore_ascii_case(&k)) {
                    out.push(k);
                }
            }
        }
        out
    }

    /// The OIDC provider ARNs `Federated` principals name (a trust policy's web identities).
    pub(crate) fn federated_principals(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for s in &self.statements {
            if let Some(Principals::Some { federated, .. }) = &s.principal {
                for f in federated {
                    if !out.contains(f) {
                        out.push(f.clone());
                    }
                }
            }
        }
        out
    }

    /// Whether an `Allow` reaches past the bucket's own account (roll's flow guard: what's
    /// written there is theirs to read): anyone (`*`, a stored `NotPrincipal`, the developer API's
    /// anonymous role), or an `AWS` or `CanonicalUser` principal `own` doesn't vouch for as the
    /// bucket's account's own. Conditions aren't weighed (fail closed). Other developer API roles
    /// are the bucket's own app's callers, and `Federated` principals never match an S3 request.
    pub(crate) fn allows_others(&self, own: impl Fn(Named<'_>) -> bool) -> bool {
        self.statements.iter().filter(|s| s.effect == Effect::Allow).any(|s| match (&s.principal, &s.not_principal) {
            (Some(p @ Principals::Some { aws, canonical, .. }), _) => p.anyone() || aws.iter().any(|a| !own(Named::Aws(a))) || canonical.iter().any(|c| !own(Named::Canonical(c))),
            (Some(Principals::Anyone), _) | (None, Some(_)) => true,
            (None, None) => false,
        })
    }

    /// S3's rule: a policy is public if it allows anyone without pinning the request to fixed
    /// values of certain keys (source IPs, VPCs, accounts, ARNs).
    pub(crate) fn is_public(&self) -> bool {
        self.statements.iter().any(|s| {
            let anyone = match (&s.principal, &s.not_principal) {
                (Some(p), _) => p.anyone(),
                // `NotPrincipal` with Allow: everyone but a few.
                (None, Some(_)) => true,
                _ => false,
            };
            s.effect == Effect::Allow && anyone && !s.conditions.iter().any(Condition::restricts)
        })
    }
}

/// What a condition is asked about: roll's services answer different keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    /// A bucket's or an access point's own policy.
    Bucket,
    /// An identity's policy, on S3 requests, IAM calls and STS calls.
    S3,
    Iam,
    Sts,
}

impl Asked {
    /// Whose request `action` is.
    fn by(action: &str) -> Self {
        let service = action.split(':').next().unwrap_or_default();
        [Self::Iam, Self::Sts].into_iter().find(|by| by.services().iter().any(|s| service.eq_ignore_ascii_case(s))).unwrap_or(Self::S3)
    }

    fn services(self) -> &'static [&'static str] {
        match self {
            Self::Bucket | Self::S3 => &["s3", "s3express"],
            Self::Iam => &["iam"],
            Self::Sts => &["sts"],
        }
    }

    /// Whether a request here has `key` (lowercase), or rightly doesn't, as on AWS.
    fn knows(self, key: &str) -> bool {
        // An STS call's own, which no other request has.
        let call = matches!(key, "sts:externalid" | "sts:rolesessionname" | "sts:sourceidentity");
        match self {
            Self::Bucket => known(key),
            Self::S3 => known(key) || call,
            // `iam:PassRole`'s, asked when a bucket is made to send into another (`sends.rs`).
            Self::Iam => (known(key) || call || key == "iam:passedtoservice") && key != "aws:referer",
            Self::Sts => {
                (known(key) || call) && key != "aws:referer"
                    || key == "aws:tagkeys"
                    || key.strip_prefix("aws:requesttag/").is_some_and(|tag| !tag.is_empty())
                    || crate::sts::saml::ATTRIBUTE_KEYS.iter().any(|(_, k)| *k == key)
            }
        }
    }

    fn unknown(self, key: &str) -> S3Error {
        let of = match self {
            Self::Bucket => "",
            Self::S3 => " for S3 requests",
            Self::Iam => " for IAM calls",
            Self::Sts => " for STS calls",
        };
        malformed(format!("Policy has an invalid condition key: roll can't check {key}{of}, so the policy wouldn't do what it says. Leave that condition out, or use one of the keys in roll's S3 compatibility page."))
    }
}

/// The condition keys (lowercase) a request here has, or rightly doesn't have, as on AWS: what a
/// policy can ask. The values are `access.rs`'s (`Cond`), `identity.rs`'s and the access points'.
fn known(key: &str) -> bool {
    const KEYS: &[&str] = &[
        "aws:currenttime",
        "aws:epochtime",
        "aws:federatedprovider",
        "aws:multifactorauthage",
        "aws:multifactorauthpresent",
        "aws:principalaccount",
        "aws:principalarn",
        "aws:principalisawsservice",
        "aws:principaltype",
        "aws:referer",
        "aws:resourceaccount",
        "aws:securetransport",
        "aws:sourceidentity",
        "aws:sourceip",
        "aws:tokenissuetime",
        "aws:useragent",
        "aws:userid",
        "aws:username",
        "roll:objectowner",
        "s3:accesspointnetworkorigin",
        "s3:authtype",
        "s3:dataaccesspointaccount",
        "s3:dataaccesspointarn",
        "s3:delimiter",
        "s3:max-keys",
        "s3:prefix",
        "s3:requestobjecttagkeys",
        "s3:resourceaccount",
        "s3:signatureage",
        "s3:signatureversion",
        "s3:versionid",
        "s3express:sessionmode",
        "saml:aud",
        "saml:iss",
        "saml:namequalifier",
        "saml:sub",
        "saml:sub_type",
        // Never there, as on AWS for a request that comes from no VPC, no AWS service and no
        // organization.
        "aws:calledvia",
        "aws:calledviafirst",
        "aws:calledvialast",
        "aws:principalorgid",
        "aws:principalorgpaths",
        "aws:principalservicename",
        "aws:principalservicenameslist",
        "aws:resourceorgid",
        "aws:resourceorgpaths",
        "aws:sourceaccount",
        "aws:sourcearn",
        "aws:sourceorgid",
        "aws:sourceorgpaths",
        "aws:sourceowner",
        "aws:sourcevpc",
        "aws:sourcevpce",
        "aws:vpcsourceip",
    ];
    const NAMED: [&str; 5] = ["aws:principaltag/", "jwt:", "s3:existingobjecttag/", "s3:requestobjecttag/", "s3:x-amz-"];
    KEYS.contains(&key)
        || NAMED.iter().any(|p| key.strip_prefix(p).is_some_and(|name| !name.is_empty()))
        // A web identity's: `<provider>:sub`, the provider a host, maybe with a port and a path.
        || key.rsplit_once(':').is_some_and(|(provider, claim)| matches!(claim, "sub" | "aud") && provider.contains(['.', ':', '/']))
}

impl Condition {
    /// See [`Policy::decidable`].
    fn decidable(&self, by: Asked) -> Result<(), S3Error> {
        if !by.knows(&self.key) {
            return Err(by.unknown(&self.name));
        }
        let fixed = crate::auth::Signature::values_of(&self.key);
        for v in self.given() {
            let why = match (self.misfit(v), fixed) {
                (_, Some(can)) if !can.iter().any(|have| self.op.test(have, v)) => format!("it can only be {}", can.join(" or ")),
                (Some(why), _) => why.into(),
                _ => continue,
            };
            return Err(malformed(format!("Policy has an invalid condition value: {} can't be compared with {v:?}, {why}.", self.name)));
        }
        Ok(())
    }

    /// The values written out in the policy, to compare the request's with.
    fn given(&self) -> impl Iterator<Item = &String> {
        self.values.iter().filter(|v| self.op != Op::Null && !(self.vars && v.contains("${")))
    }

    /// What `v` would have to be for the operator to compare it, when it isn't.
    fn misfit(&self, v: &str) -> Option<&'static str> {
        use Op::*;
        match self.op {
            NumericEquals | NumericNotEquals | NumericLessThan | NumericLessThanEquals | NumericGreaterThan | NumericGreaterThanEquals if v.trim().parse::<f64>().is_err() => Some("it must be a number"),
            DateEquals | DateNotEquals | DateLessThan | DateLessThanEquals | DateGreaterThan | DateGreaterThanEquals if parse_date(v).is_none() => Some("it must be a date like 2026-01-31T00:00:00Z"),
            _ => None,
        }
    }

    /// Whether roll has no answer to it: a key or a variable it doesn't know, or a value it can't
    /// compare with.
    fn unanswered(&self, by: Asked) -> bool {
        !by.knows(&self.key) || (self.vars && self.values.iter().any(|v| asks_unknown(v, by))) || self.given().any(|v| self.misfit(v).is_some())
    }

    /// Whether the condition limits a statement to fixed principals or networks.
    fn restricts(&self) -> bool {
        const FIXED: [&str; 11] = [
            "aws:sourcearn",
            "aws:sourcevpc",
            "aws:sourcevpce",
            "aws:sourceowner",
            "aws:sourceaccount",
            "aws:principalaccount",
            "aws:principalarn",
            "aws:principalorgid",
            "aws:userid",
            "aws:username",
            "s3:dataaccesspointaccount",
        ];
        if self.if_exists || self.set == SetOp::ForAllValues {
            return false;
        }
        match self.op {
            Op::IpAddress => self.key == "aws:sourceip" && self.values.iter().all(|v| v.parse::<ipnet::IpNet>().map_or(true, |n| n.prefix_len() >= if n.addr().is_ipv4() { 8 } else { 32 })),
            Op::StringEquals | Op::StringEqualsIgnoreCase => FIXED.contains(&self.key.as_str()),
            Op::StringLike | Op::ArnEquals | Op::ArnLike => FIXED.contains(&self.key.as_str()) && self.values.iter().all(|v| !v.contains(['*', '?'])),
            _ => false,
        }
    }
}

/// Whether a policy variable in `text` stands for something roll doesn't know.
fn asks_unknown(text: &str, by: Asked) -> bool {
    variables(text).iter().any(|k| !by.knows(&k.to_ascii_lowercase()))
}

impl Statement {
    /// The services of roll's whose requests the statement can be about.
    fn asked(&self) -> Vec<Asked> {
        // Mostly about services that aren't roll's, by keys of theirs, so what they ask isn't
        // checked. `sends.rs` asks for the first; roll has no call for the second.
        const NEVER: [&str; 2] = ["iam:PassRole", "iam:CreateServiceLinkedRole"];
        let about = |by: &Asked| match (&self.action, &self.not_action) {
            (Some(a), _) => a.iter().any(|p| {
                let service = p.split(':').next().unwrap_or_default();
                p == "*" || !NEVER.iter().any(|n| p.eq_ignore_ascii_case(n)) && by.services().iter().any(|s| service.eq_ignore_ascii_case(s))
            }),
            (None, Some(na)) => !na.iter().any(|p| p == "*") && !by.services().iter().all(|s| na.iter().any(|p| p.eq_ignore_ascii_case(&format!("{s}:*")))),
            _ => false,
        };
        [Asked::S3, Asked::Iam, Asked::Sts].into_iter().filter(about).collect()
    }

    /// `strict`: what roll can't answer counts against the requester ([`Policy::decide_session`]).
    fn applies(&self, who: &Principal, action: &str, on: On<'_>, ctx: &dyn Context, strict: Option<Asked>) -> Option<Via> {
        // Of many keys: whether it's enough that it's about one of them.
        let one = match on {
            On::One(_) | On::Point { .. } => None,
            On::All(_) => Some(self.effect == Effect::Deny),
            On::Part(_) => Some(self.effect == Effect::Allow),
        };
        let via = match (&self.principal, &self.not_principal) {
            (Some(p), _) => p.matches(who),
            (None, Some(np)) => np.matches(who).is_none().then_some(Via::Direct),
            _ => None,
        }?;
        let action_ok = match (&self.action, &self.not_action) {
            (Some(a), _) => a.iter().any(|p| wildcard(p, action, true)),
            (None, Some(na)) => !na.iter().any(|p| wildcard(p, action, true)),
            _ => false,
        };
        if !action_ok {
            return None;
        }
        let deny = self.effect == Effect::Deny;
        let unknown = |p: &str| self.vars && strict.is_some_and(|by| asks_unknown(p, by));
        let resource_ok = self.about(action, on, |resource| match (&self.resource, &self.not_resource) {
            (Some(r), _) => r.iter().any(|p| if unknown(p) { deny } else { self.resource_matches(p, resource, one, ctx) }),
            // It's about what these leave: about one key unless they take all, about all unless
            // they take one.
            (None, Some(nr)) => !nr.iter().any(|p| if unknown(p) { !deny } else { self.resource_matches(p, resource, one.map(|o| !o), ctx) }),
            _ => false,
        });
        let holds = |c: &Condition| {
            if strict.is_some_and(|by| c.unanswered(by)) { deny } else { one.filter(|_| ctx.varies(&c.key)).unwrap_or_else(|| c.holds(ctx)) }
        };
        (resource_ok && self.conditions.iter().all(holds)).then_some(via)
    }
}

impl Statement {
    /// Whether the statement is about `action` by its name, and whether through a wildcard, as what `NotAction` leaves is.
    fn reaches(&self, action: &str) -> (bool, bool) {
        match (&self.action, &self.not_action) {
            (Some(a), _) => a.iter().filter(|p| wildcard(p, action, true)).fold((false, false), |(n, w), p| if p.contains(['*', '?']) { (n, true) } else { (true, w) }),
            (None, Some(na)) => (false, !na.iter().any(|p| wildcard(p, action, true))),
            _ => (false, false),
        }
    }

    /// Whether the statement, which is about `action`, is about it `on` that: `matches` says whether its resources are about one.
    fn about(&self, action: &str, on: On<'_>, matches: impl Fn(&str) -> bool) -> bool {
        match on {
            On::One(r) | On::All(r) | On::Part(r) => matches(r),
            On::Point { point, bucket } => {
                let (named, reached) = self.reaches(action);
                // (Not `NotResource`: "everything but this bucket" leaves what is done to the bucket's access points in it.)
                let either = self.effect == Effect::Deny && self.resource.is_some();
                (named || either) && matches(point) || reached && matches(bucket)
            }
        }
    }

    /// A resource pattern, its policy variables substituted. `one`: as [`resource_matches`].
    fn resource_matches(&self, pattern: &str, resource: &str, one: Option<bool>, ctx: &dyn Context) -> bool {
        if self.vars && pattern.contains("${") {
            return expand(pattern, ctx).is_some_and(|p| resource_matches(&p, resource, one));
        }
        resource_matches(&places(pattern).collect::<Vec<_>>(), resource, one)
    }
}

/// Whether `pattern` is about `resource`; with `one`, about what starts with it: one such name
/// (`true`), or every one.
fn resource_matches(pattern: &[Place], resource: &str, one: Option<bool>) -> bool {
    if pattern == [Place::Run] {
        return true;
    }
    // The partition is whatever the client wrote; ours is always `aws`.
    let colon = pattern.iter().enumerate().filter(|(_, p)| **p == Place::Is(':')).nth(1);
    let pattern = &pattern[colon.map_or(0, |(i, _)| i + 1)..];
    let resource = resource.splitn(3, ':').nth(2).unwrap_or(resource);
    match one {
        None => matches(pattern, resource),
        Some(one) => matches_from(pattern, resource, one),
    }
}

/// [`matches`] for the names that start with `stem`: whether `pattern` matches one of them, or
/// (without `one`) all.
///
/// Every place in the pattern a name read so far can have come to is one bit, so a pattern full of `*`
/// costs no more than another of its length: a replication configuration asks this for a thousand rules.
fn matches_from(pattern: &[Place], stem: &str, one: bool) -> bool {
    let mut p = Reached::new(pattern, stem);
    if !p.read(stem) {
        return false;
    }
    if one {
        return true;
    }
    // Every length, as far as a pattern can tell them apart or a key can go.
    (0..=p.len.clamp(1, 1024)).all(|_| {
        let ends = p.ends();
        p.step(None);
        ends
    })
}

/// The places of a pattern that a name read so far can have come to: 0 to `len`, its end, a bit each.
struct Reached {
    len: usize,
    at: Vec<u64>,
    /// The places with a `*`, with a `?`, and with each character of the name that the pattern has.
    stars: Vec<u64>,
    any: Vec<u64>,
    of: Vec<Vec<u64>>,
    /// Which of `of` is a character's, and one more: 0 is none.
    ascii: [u8; 128],
    others: HashMap<char, usize>,
}

impl Reached {
    /// Before the first character of a `name`.
    fn new(pattern: &[Place], name: &str) -> Self {
        let mut p = pattern.to_vec();
        // Several `*` in a row say what one says.
        p.dedup_by(|b, a| *a == Place::Run && *b == Place::Run);
        let words = p.len() / 64 + 1;
        let set = |bits: &mut [u64], i: usize| bits[i / 64] |= 1 << (i % 64);
        let (mut stars, mut any) = (vec![0u64; words], vec![0u64; words]);
        let mut of: HashMap<char, Vec<u64>> = name.chars().map(|c| (c, Vec::new())).collect();
        for (i, c) in p.iter().enumerate() {
            match c {
                Place::Run => set(&mut stars, i),
                Place::One => set(&mut any, i),
                Place::Is(c) => {
                    if let Some(bits) = of.get_mut(c) {
                        if bits.is_empty() {
                            bits.resize(words, 0);
                        }
                        set(bits, i);
                    }
                }
            }
        }
        let mut at = vec![0u64; words];
        // (A `*` at the beginning may take nothing.)
        at[0] = 1 | (stars[0] & 1) << 1;
        let mut r = Self { len: p.len(), at, stars, any, of: Vec::new(), ascii: [0; 128], others: HashMap::new() };
        for (c, bits) in of.into_iter().filter(|(_, bits)| !bits.is_empty()) {
            r.of.push(bits);
            // (At most 128 of them are ASCII, but others may come first.)
            match (r.ascii.get_mut(c as usize), u8::try_from(r.of.len())) {
                (Some(n), Ok(which)) => *n = which,
                _ => drop(r.others.insert(c, r.of.len())),
            }
        }
        r
    }

    /// One more character: a `*` stays where it is, `?` and the character itself go on. `None`: a
    /// character that only `*` and `?` take. False: nothing is reached any more.
    fn step(&mut self, c: Option<char>) -> bool {
        let which = c.map_or(0, |c| match self.ascii.get(c as usize) {
            Some(n) if *n > 0 => usize::from(*n),
            _ if self.others.is_empty() => 0,
            _ => self.others.get(&c).copied().unwrap_or(0),
        });
        let (mut went, mut passed, mut some) = (0, 0, 0);
        let places = self.at.iter_mut().zip(&self.stars).zip(&self.any);
        let mut go = |at: &mut u64, stars: u64, takes: u64| {
            let on = *at & takes;
            let now = *at & stars | on << 1 | went;
            went = on >> 63;
            // A `*` may take nothing, so its place is also the next one.
            let on = now & stars;
            *at = now | on << 1 | passed;
            passed = on >> 63;
            some |= *at;
        };
        match which.checked_sub(1) {
            Some(n) => places.zip(&self.of[n]).for_each(|(((at, stars), any), is)| go(at, *stars, any | is)),
            None => places.for_each(|((at, stars), any)| go(at, *stars, *any)),
        }
        some != 0
    }

    /// False: no name that begins so matches.
    fn read(&mut self, name: &str) -> bool {
        name.chars().all(|c| self.step(Some(c)))
    }

    /// Whether the name that was read matches.
    fn ends(&self) -> bool {
        self.at[self.len / 64] >> (self.len % 64) & 1 == 1
    }
}

/// An ARN against a condition's, as IAM compares them: each of the six parts between the colons by
/// itself (the last one may hold more colons), so a wildcard stays within its part. What isn't written
/// in six parts (`*`, `arn:aws:iam::*`) is compared as a whole.
fn arn_matches(pattern: &[Place], arn: &str) -> bool {
    let p: Vec<&[Place]> = pattern.splitn(6, |c| *c == Place::Is(':')).collect();
    if p.len() < 6 {
        return matches(pattern, arn);
    }
    let a: Vec<&str> = arn.splitn(6, ':').collect();
    a.len() == 6 && p.iter().zip(&a).all(|(p, a)| matches(p, a))
}

/// IAM wildcards: `*` any run of characters, `?` any one.
pub(crate) fn wildcard(pattern: &str, value: &str, ignore_case: bool) -> bool {
    if ignore_case {
        return wildcard(&pattern.to_lowercase(), &value.to_lowercase(), false);
    }
    matches(&places(pattern).collect::<Vec<_>>(), value)
}

fn matches(p: &[Place], value: &str) -> bool {
    let v: Vec<char> = value.chars().collect();
    // Iterative matching with backtracking to the last `*` (linear in practice).
    let (mut i, mut j) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    let mut left = 4 * (p.len() + v.len());
    while j < v.len() {
        // (A pattern and a name can be made for each other so that it goes back again and again: that other way doesn't.)
        if left == 0 {
            let mut r = Reached::new(p, value);
            return r.read(value) && r.ends();
        }
        left -= 1;
        match p.get(i) {
            Some(Place::Run) => {
                star = Some(i);
                mark = j;
                i += 1;
            }
            Some(w) if *w == Place::One || *w == Place::Is(v[j]) => {
                i += 1;
                j += 1;
            }
            _ => {
                let Some(s) = star else { return false };
                i = s + 1;
                mark += 1;
                j = mark;
            }
        }
    }
    p[i..].iter().all(|w| *w == Place::Run)
}

/// What is done to access points and to Object Lambda ones, as roll asks for it: AWS's names, without those roll has no call for.
const POINT_ACTIONS: &[&str] = &[
    "CreateAccessPoint",
    "CreateAccessPointForObjectLambda",
    "DeleteAccessPoint",
    "DeleteAccessPointForObjectLambda",
    "DeleteAccessPointPolicy",
    "DeleteAccessPointPolicyForObjectLambda",
    "GetAccessPoint",
    "GetAccessPointConfigurationForObjectLambda",
    "GetAccessPointForObjectLambda",
    "GetAccessPointPolicy",
    "GetAccessPointPolicyForObjectLambda",
    "GetAccessPointPolicyStatus",
    "GetAccessPointPolicyStatusForObjectLambda",
    "ListAccessPoints",
    "ListAccessPointsForObjectLambda",
    "PutAccessPointConfigurationForObjectLambda",
    "PutAccessPointPolicy",
    "PutAccessPointPolicyForObjectLambda",
];

/// Whether `action` (`s3:…`) is one of [`POINT_ACTIONS`].
pub(crate) fn is_point_action(action: &str) -> bool {
    action.split_once(':').is_some_and(|(service, name)| service.eq_ignore_ascii_case("s3") && POINT_ACTIONS.iter().any(|k| k.eq_ignore_ascii_case(name)))
}

/// The S3 actions policies may name (IAM's list for the `s3` service), but for [`POINT_ACTIONS`].
const ACTIONS: &[&str] = &[
    "AbortMultipartUpload",
    "BypassGovernanceRetention",
    "CreateBucket",
    "CreateJob",
    "DeleteBucket",
    "DeleteBucketOwnershipControls",
    "DeleteBucketPolicy",
    "DeleteBucketWebsite",
    "DeleteObject",
    "DeleteObjectTagging",
    "DeleteObjectVersion",
    "DeleteObjectVersionTagging",
    "GetAccelerateConfiguration",
    "GetAnalyticsConfiguration",
    "GetBucketAcl",
    "GetBucketCORS",
    "GetBucketLocation",
    "GetBucketLogging",
    "GetBucketNotification",
    "GetBucketObjectLockConfiguration",
    "GetBucketOwnershipControls",
    "GetBucketPolicy",
    "GetBucketPolicyStatus",
    "GetBucketPublicAccessBlock",
    "GetBucketRequestPayment",
    "GetBucketTagging",
    "GetBucketVersioning",
    "GetBucketWebsite",
    "GetEncryptionConfiguration",
    "GetIntelligentTieringConfiguration",
    "GetInventoryConfiguration",
    "GetLifecycleConfiguration",
    "GetMetricsConfiguration",
    "GetObject",
    "GetObjectAcl",
    "GetObjectAttributes",
    "GetObjectLegalHold",
    "GetObjectRetention",
    "GetObjectTagging",
    "GetObjectTorrent",
    "GetObjectVersion",
    "GetObjectVersionAcl",
    "GetObjectVersionAttributes",
    "GetObjectVersionForReplication",
    "GetObjectVersionTagging",
    "GetObjectVersionTorrent",
    "GetReplicationConfiguration",
    "ListAllMyBuckets",
    "ListBucket",
    "ListBucketMultipartUploads",
    "ListBucketVersions",
    "ListMultipartUploadParts",
    "ObjectOwnerOverrideToBucketOwner",
    "PutAccelerateConfiguration",
    "PutAnalyticsConfiguration",
    "PutBucketAcl",
    "PutBucketCORS",
    "PutBucketLogging",
    "PutBucketNotification",
    "PutBucketObjectLockConfiguration",
    "PutBucketOwnershipControls",
    "PutBucketPolicy",
    "PutBucketPublicAccessBlock",
    "PutBucketRequestPayment",
    "PutBucketTagging",
    "PutBucketVersioning",
    "PutBucketWebsite",
    "PutEncryptionConfiguration",
    "PutIntelligentTieringConfiguration",
    "PutInventoryConfiguration",
    "PutLifecycleConfiguration",
    "PutMetricsConfiguration",
    "PutObject",
    "PutObjectAcl",
    "PutObjectLegalHold",
    "PutObjectRetention",
    "PutObjectTagging",
    "PutObjectVersionAcl",
    "PutObjectVersionTagging",
    "PutReplicationConfiguration",
    "ReplicateDelete",
    "ReplicateObject",
    "ReplicateTags",
    "RestoreObject",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Req(HashMap<&'static str, Vec<String>>);

    impl Context for Req {
        fn values(&self, key: &str) -> Option<Vec<String>> {
            self.0.get(key).cloned()
        }
    }

    fn req(pairs: &[(&'static str, &str)]) -> Req {
        let mut m: HashMap<&'static str, Vec<String>> = HashMap::new();
        for (k, v) in pairs {
            m.entry(k).or_default().push(v.to_string());
        }
        Req(m)
    }

    /// The account the test principals belong to.
    struct Account;

    fn acct() -> Account {
        Account
    }

    impl Policy {
        /// [`Policy::evaluate`] as a decision.
        fn eval(&self, who: &Principal, _: &Account, action: &str, resource: &str, ctx: &dyn Context) -> Decision {
            self.evaluate(who, action, resource, ctx).decision()
        }
    }

    /// About every key under a prefix: an `Allow` must cover them all, a `Deny` only touch one.
    #[test]
    fn every_key_under_a_prefix() {
        for (pattern, stem, one, all) in [
            ("b/*", "b/logs/", true, true),
            ("b/logs/*", "b/logs/", true, true),
            ("b/logs/a*", "b/logs/", true, false),
            ("b/logs/*.gz", "b/logs/", true, false),
            ("b/logs/?*", "b/logs/", true, false),
            ("b/logs/??", "b/logs/", true, false),
            ("b/lo?s*", "b/logs/", true, true),
            ("b/*s/*?", "b/logs/x", true, true),
            ("b/other/*", "b/logs/", false, false),
            ("b", "b/logs/", false, false),
            ("b/logs/2026", "b/logs/", true, false),
            ("b/**", "b/logs/", true, true),
            ("b/l**s/*", "b/logs/", true, true),
            ("*", "b/logs/", true, true),
            ("b/logs/", "b/logs/", true, false),
            ("b/logs", "b/logs/", false, false),
            ("", "", true, false),
        ] {
            let p: Vec<Place> = places(pattern).collect();
            assert_eq!((matches_from(&p, stem, true), matches_from(&p, stem, false)), (one, all), "{pattern} {stem}");
        }

        let p = |s: serde_json::Value| Policy::parse_identity(serde_json::json!({"Version": "2012-10-17", "Statement": s}).to_string().as_bytes(), 4096).unwrap();
        let every = format!("arn:aws:s3:::b/logs/{ANY}");
        let says = |p: &Policy| p.decide("s3:PutObject", &every, &req(&[]));
        let allow = serde_json::json!({"Effect": "Allow", "Action": "s3:*", "Resource": "arn:aws:s3:::b/*"});
        assert_eq!(says(&p(allow.clone())), Decision::Allow);
        assert_eq!(says(&p(serde_json::json!({"Effect": "Allow", "Action": "s3:*", "Resource": "arn:aws:s3:::b/logs/a*"}))), Decision::None);
        assert_eq!(says(&p(serde_json::json!({"Effect": "Allow", "Action": "s3:*", "NotResource": "arn:aws:s3:::b/logs/a*"}))), Decision::None);
        let denied = p(serde_json::json!([allow, {"Sid": "Keep", "Effect": "Deny", "Action": "s3:*", "Resource": "arn:aws:s3:::b/logs/2025/*"}]));
        assert_eq!(says(&denied), Decision::Deny);
        assert_eq!(denied.denied_by(&Principal::Anonymous, "s3:PutObject", &every, &req(&[])).as_deref(), Some("statement \"Keep\""));
        assert_eq!(denied.evaluate_on(&Principal::Anonymous, "s3:PutObject", On::Part("arn:aws:s3:::b/logs/"), &req(&[])).decision(), Decision::Allow, "the rest of them");
        let elsewhere = p(serde_json::json!([allow, {"Effect": "Deny", "Action": "s3:*", "NotResource": "arn:aws:s3:::b/logs/*"}]));
        assert_eq!(says(&elsewhere), Decision::Allow);

        // One that depends on the object may be about some of them.
        struct Tagged;
        impl Context for Tagged {
            fn values(&self, _: &str) -> Option<Vec<String>> {
                None
            }
            fn varies(&self, key: &str) -> bool {
                key.starts_with("s3:existingobjecttag/")
            }
        }
        let locked = p(serde_json::json!([allow, {"Effect": "Deny", "Action": "s3:*", "Resource": "*", "Condition": {"StringEquals": {"s3:ExistingObjectTag/locked": "yes"}}}]));
        assert_eq!(locked.decide("s3:PutObject", &every, &Tagged), Decision::Deny);
        assert_eq!(locked.decide("s3:PutObject", "arn:aws:s3:::b/logs/x", &req(&[])), Decision::Allow);
    }

    const ACCOUNT: &str = "123456789012";

    fn key_c(id: &str, canonical: &str) -> Principal {
        Principal::Known(Box::new(Requester {
            account: ACCOUNT.into(),
            account_canonical: "a".repeat(64),
            direct: vec![id.into(), format!("arn:aws:iam::{ACCOUNT}:user/{id}")],
            direct_canonical: vec![canonical.into()],
            ..Default::default()
        }))
    }

    fn key(id: &str) -> Principal {
        key_c(id, &"b".repeat(64))
    }

    fn session_principal(role: &str, session: &str) -> Principal {
        Principal::Known(Box::new(Requester { account: ACCOUNT.into(), account_canonical: "a".repeat(64), direct: vec![session.into()], role: Some(role.into()), ..Default::default() }))
    }

    /// What roll can't answer in a session policy opens nothing, and stops no Deny.
    #[test]
    fn session_policies_are_strict() {
        let policy = |effect: &str, resource: &str, condition: serde_json::Value| {
            let all = serde_json::json!({"Effect": "Allow", "Action": "*", "Resource": "*"});
            let one = serde_json::json!({"Effect": effect, "Action": "*", "Resource": resource, "Condition": condition});
            let statements = if effect == "Deny" { vec![all, one] } else { vec![one] };
            Policy::parse_identity(serde_json::json!({"Version": "2012-10-17", "Statement": statements}).to_string().as_bytes(), 2048).unwrap()
        };
        let r = req(&[("aws:username", "alice"), ("s3:prefix", "a/"), ("aws:sourceip", "203.0.113.9")]);
        let get = |p: &Policy| p.decide_session("s3:GetObject", "arn:aws:s3:::home/alice/a.txt", &r);
        for unanswered in [
            serde_json::json!({"StringNotEquals": {"aws:RequestedRegion": "eu-west-1"}}),
            serde_json::json!({"StringEqualsIfExists": {"aws:RequestedRegion": "eu-west-1"}}),
            serde_json::json!({"ForAllValues:StringEquals": {"aws:TagKeys": "team"}}),
            serde_json::json!({"Null": {"aws:RequestTag/team": "true"}}),
            serde_json::json!({"Bool": {"aws:ViaAWSService": "false"}, "NotIpAddress": {"aws:SourceIp": "10.0.0.0/8"}}),
            serde_json::json!({"StringNotEquals": {"aws:username": "${aws:RequestedRegion}"}}),
            serde_json::json!({"NumericNotEquals": {"s3:max-keys": "many"}}),
        ] {
            assert_eq!(get(&policy("Allow", "*", unanswered.clone())), Decision::None, "{unanswered}");
            assert_eq!(get(&policy("Deny", "*", unanswered.clone())), Decision::Deny, "{unanswered}");
        }
        let anywhere = "arn:aws:s3:::home/${aws:RequestedRegion, 'alice'}/*";
        let any = serde_json::json!({"Null": {"aws:username": "false"}});
        assert_eq!(get(&policy("Allow", anywhere, any.clone())), Decision::None);
        assert_eq!(get(&policy("Deny", anywhere, any)), Decision::Deny);
        // What it can answer decides as ever, a key the request doesn't have too.
        for (holds, condition) in [
            (true, serde_json::json!({"StringNotEquals": {"aws:PrincipalTag/team": "red"}})),
            (true, serde_json::json!({"StringEquals": {"aws:username": "alice"}})),
            (false, serde_json::json!({"StringEquals": {"aws:SourceVpce": "vpce-1"}})),
            // Another condition says no already.
            (false, serde_json::json!({"Bool": {"aws:ViaAWSService": "false"}, "NotIpAddress": {"aws:SourceIp": "203.0.113.0/24"}})),
        ] {
            assert_eq!(get(&policy("Deny", "*", condition.clone())), if holds { Decision::Deny } else { Decision::Allow }, "{condition}");
        }
        // Tags are asked of STS calls only.
        let tagged = policy("Allow", "*", serde_json::json!({"StringEquals": {"aws:RequestTag/team": "red"}}));
        let call = req(&[("aws:requesttag/team", "red")]);
        assert_eq!(tagged.decide_session("sts:AssumeRole", "arn:aws:iam::123456789012:role/r", &call), Decision::Allow);
        assert_eq!(tagged.decide_session("iam:CreateUser", "arn:aws:iam::123456789012:user/u", &call), Decision::None);
    }

    #[test]
    fn policy_variables() {
        let p = Policy::parse_identity(
            br#"{"Version":"2012-10-17","Statement":[
                {"Effect":"Allow","Action":"s3:*","Resource":"arn:aws:s3:::home/${aws:username}/*"},
                {"Effect":"Allow","Action":"s3:ListBucket","Resource":"arn:aws:s3:::home","Condition":{"StringLike":{"s3:prefix":["${aws:username}/*", "${aws:PrincipalTag/team, 'none'}/*"]}}}]}"#,
            4096,
        )
        .unwrap();
        let alice = req(&[("aws:username", "alice"), ("s3:prefix", "alice/docs/")]);
        assert_eq!(p.decide("s3:GetObject", "arn:aws:s3:::home/alice/a.txt", &alice), Decision::Allow);
        assert_eq!(p.decide("s3:GetObject", "arn:aws:s3:::home/bob/a.txt", &alice), Decision::None);
        assert_eq!(p.decide("s3:ListBucket", "arn:aws:s3:::home", &alice), Decision::Allow);
        assert_eq!(p.decide("s3:ListBucket", "arn:aws:s3:::home", &req(&[("aws:username", "alice"), ("s3:prefix", "bob/")])), Decision::None);
        assert_eq!(p.decide("s3:ListBucket", "arn:aws:s3:::home", &req(&[("s3:prefix", "none/x")])), Decision::Allow, "the default");
        assert_eq!(p.decide("s3:GetObject", "arn:aws:s3:::home/x/a.txt", &req(&[])), Decision::None, "no username: no match");
        // A `*` or `?` the request brings, or `${*}` and `${?}`, is the character and no wildcard.
        for (named, open) in [("*", "home/bob/a.txt"), ("b?b", "home/bob/a.txt"), ("*", "home//a.txt")] {
            let who = req(&[("aws:username", named), ("s3:prefix", "bob/")]);
            assert_eq!(p.decide("s3:GetObject", &format!("arn:aws:s3:::{open}"), &who), Decision::None, "{named}");
            assert_eq!(p.decide("s3:GetObject", &format!("arn:aws:s3:::home/{named}/a.txt"), &who), Decision::Allow, "its own");
            assert_eq!(p.decide("s3:ListBucket", "arn:aws:s3:::home", &who), Decision::None, "{named}");
            // About every key under a folder too.
            assert_eq!(p.decide("s3:GetObject", &format!("arn:aws:s3:::home/bob/{ANY}"), &who), Decision::None, "{named}");
        }
        let only = Policy::parse_identity(
            br#"{"Version":"2012-10-17","Statement":[
                {"Effect":"Allow","Action":"s3:GetObject","Resource":"arn:aws:s3:::home/${*}/${?}*"},
                {"Effect":"Allow","Action":"s3:ListBucket","Resource":"*","Condition":{"StringEquals":{"s3:prefix":"a${*}${?}${$}"}}}]}"#,
            4096,
        )
        .unwrap();
        for (key, says) in [("*/?x", Decision::Allow), ("*/?", Decision::Allow), ("bob/?x", Decision::None), ("*/bx", Decision::None)] {
            assert_eq!(only.decide("s3:GetObject", &format!("arn:aws:s3:::home/{key}"), &req(&[])), says, "{key}");
        }
        assert_eq!(only.decide("s3:ListBucket", "arn:aws:s3:::home", &req(&[("s3:prefix", "a*?$")])), Decision::Allow);
        for op in ["ArnEquals", "ArnLike"] {
            let own = Policy::parse_identity(
                serde_json::json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "s3:ListBucket", "Resource": "*", "Condition": {op: {"aws:PrincipalArn": "arn:aws:iam::*:user/${aws:username}"}}}]}).to_string().as_bytes(),
                4096,
            )
            .unwrap();
            let says = |named: &str| own.decide("s3:ListBucket", "arn:aws:s3:::home", &req(&[("aws:username", named), ("aws:principalarn", "arn:aws:iam::111122223333:user/alice")]));
            assert_eq!((says("alice"), says("ali*"), says("bob")), (Decision::Allow, Decision::None, Decision::None), "{op}");
        }
        // 2008-10-17 policies have no variables.
        let old = Policy::parse_identity(br#"{"Version":"2008-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","Resource":"arn:aws:s3:::home/${aws:username}/*"}]}"#, 4096).unwrap();
        assert_eq!(old.decide("s3:GetObject", "arn:aws:s3:::home/alice/a.txt", &alice), Decision::None);
    }

    #[test]
    fn how_principals_match() {
        let r = req(&[]);
        let allow = |p: serde_json::Value| policy(serde_json::json!({"Statement": [{"Effect": "Allow", "Principal": p, "Action": "s3:GetObject", "Resource": "arn:aws:s3:::bkt/*"}]}));
        let via = |p: serde_json::Value, who: &Principal| allow(p).evaluate(who, "s3:GetObject", OBJ, &r).allow;
        let user = key("RK1");
        assert_eq!(via(serde_json::json!("*"), &user), Some(Via::Direct));
        assert_eq!(via(serde_json::json!({"AWS": "RK1"}), &user), Some(Via::Direct));
        assert_eq!(via(serde_json::json!({"AWS": ACCOUNT}), &user), Some(Via::Account), "the account delegates");
        assert_eq!(via(serde_json::json!({"AWS": format!("arn:aws:iam::{ACCOUNT}:root")}), &user), Some(Via::Account));
        assert_eq!(via(serde_json::json!({"AWS": "999999999999"}), &user), None, "another account");
        let root = Principal::Known(Box::new(Requester { account: ACCOUNT.into(), root: true, ..Default::default() }));
        assert_eq!(via(serde_json::json!({"AWS": ACCOUNT}), &root), Some(Via::Direct), "the root user is the account");
        let s = session_principal("arn:aws:iam::123456789012:role/r", "arn:aws:sts::123456789012:assumed-role/r/s");
        assert_eq!(via(serde_json::json!({"AWS": "arn:aws:iam::123456789012:role/r"}), &s), Some(Via::Role));
        assert_eq!(via(serde_json::json!({"AWS": ["arn:aws:iam::123456789012:role/r", "arn:aws:sts::123456789012:assumed-role/r/s"]}), &s), Some(Via::Direct), "the most direct wins");
        // Trust policies: Federated principals, no Resource.
        let t = Policy::parse_trust(br#"{"Statement":[{"Effect":"Allow","Principal":{"Federated":"arn:aws:iam::123456789012:oidc-provider/x.example"},"Action":"sts:AssumeRoleWithWebIdentity"}]}"#, 4096).unwrap();
        assert_eq!(t.federated_principals(), vec!["arn:aws:iam::123456789012:oidc-provider/x.example".to_string()]);
        let web = Principal::Known(Box::new(Requester { account: ACCOUNT.into(), federated: Some("arn:aws:iam::123456789012:oidc-provider/x.example".into()), ..Default::default() }));
        assert_eq!(t.evaluate(&web, "sts:AssumeRoleWithWebIdentity", "arn:aws:iam::123456789012:role/r", &r).allow, Some(Via::Direct));
        assert_eq!(t.evaluate(&user, "sts:AssumeRoleWithWebIdentity", "arn:aws:iam::123456789012:role/r", &r).allow, None);
        // What roll writes as an AWS service: its own name, and no account's.
        let service = Principal::Known(Box::new(Requester { service: Some("s3.amazonaws.com".into()), ..Default::default() }));
        assert_eq!(via(serde_json::json!({"Service": "s3.amazonaws.com"}), &service), Some(Via::Direct));
        assert_eq!(via(serde_json::json!({"Service": "logging.s3.amazonaws.com"}), &service), None);
        assert_eq!(via(serde_json::json!({"AWS": [ACCOUNT, "arn:aws:iam:::root"]}), &service), None);
        assert_eq!(via(serde_json::json!({"Service": "s3.amazonaws.com"}), &user), None, "nobody asks as a service");
        assert!(Policy::parse_trust(br#"{"Statement":[{"Effect":"Allow","Principal":"*","Action":"sts:AssumeRole","Resource":"*"}]}"#, 4096).is_err(), "no Resource in a trust policy");
        assert!(Policy::parse_trust(br#"{"Statement":[{"Effect":"Allow","Action":"sts:AssumeRole"}]}"#, 4096).is_err(), "a principal is required");
    }

    fn policy(v: serde_json::Value) -> Policy {
        Policy::parse(v.to_string().as_bytes(), "bkt").unwrap()
    }

    fn err(v: serde_json::Value) -> String {
        let e = Policy::parse(v.to_string().as_bytes(), "bkt").unwrap_err();
        assert_eq!(e.code, Code::MalformedPolicy);
        e.message
    }

    const OBJ: &str = "arn:aws:s3:::bkt/a/b.txt";

    /// What is done to access points: by its name a statement is about the access point, through a wildcard about its bucket, and a `Deny`
    /// whose `Resource` it is holds too. `NotResource` goes by the bucket there, as it always did.
    #[test]
    fn access_points_and_their_bucket() {
        use Decision::{Allow, Deny, None as Nothing};
        const DELETE: &str = "s3:DeleteAccessPoint";
        let (point, other, bucket) = ("arn:aws:s3:us-east-1:123456789012:accesspoint/reader", "arn:aws:s3:us-east-1:123456789012:accesspoint/other", "arn:aws:s3:::b");
        let on = On::Point { point, bucket };
        let decide = |effect: &str, action: serde_json::Value, resource: serde_json::Value| {
            let mut s = serde_json::json!({ "Effect": effect });
            for part in [action, resource] {
                s.as_object_mut().unwrap().extend(part.as_object().unwrap().clone());
            }
            let doc = serde_json::json!({ "Version": "2012-10-17", "Statement": s }).to_string();
            let p = Policy::parse_identity(doc.as_bytes(), 2048).unwrap();
            let v = p.decide(DELETE, on, &req(&[]));
            assert_eq!(p.decide_session(DELETE, on, &req(&[])), v, "a session's: {doc}");
            assert_eq!(!p.matching(&Principal::Anonymous, DELETE, on, &req(&[])).is_empty(), v != Nothing, "the simulator's statements: {doc}");
            v
        };
        let act = |a: &str| serde_json::json!({ "Action": a });
        let not_act = |a: &str| serde_json::json!({ "NotAction": a });
        let res = |r: &str| serde_json::json!({ "Resource": r });
        let not_res = |r: &str| serde_json::json!({ "NotResource": r });
        for (action, resource, allow, deny) in [
            // By its name, as on AWS.
            (act(DELETE), res(point), Allow, Deny),
            (act("s3:deleteaccesspoint"), res(point), Allow, Deny),
            (act(DELETE), res(other), Nothing, Nothing),
            (act(DELETE), res(bucket), Nothing, Nothing),
            (act(DELETE), res("*"), Allow, Deny),
            (act(DELETE), not_res(bucket), Allow, Deny),
            (act(DELETE), not_res(point), Nothing, Nothing),
            // Through a wildcard: an `Allow` as it always was, a `Deny` on the access point too.
            (act("s3:*"), res(bucket), Allow, Deny),
            (act("s3:*"), res(point), Nothing, Deny),
            (act("s3:Delete*"), res(point), Nothing, Deny),
            (act("s3:*AccessPoint"), res(point), Nothing, Deny),
            (act("*"), res(other), Nothing, Nothing),
            (act("s3:*"), not_res(bucket), Nothing, Nothing),
            (act("s3:*"), not_res(point), Allow, Deny),
            (act("s3:*"), not_res("*"), Nothing, Nothing),
            // What `NotAction` leaves is reached as through a wildcard.
            (not_act("s3:GetObject"), res(bucket), Allow, Deny),
            (not_act("s3:GetObject"), res(point), Nothing, Deny),
            (not_act("s3:GetObject"), not_res(bucket), Nothing, Nothing),
            (not_act(DELETE), res("*"), Nothing, Nothing),
            // Another action's name isn't about it.
            (act("s3:GetAccessPoint"), res("*"), Nothing, Nothing),
        ] {
            assert_eq!(decide("Allow", action.clone(), resource.clone()), allow, "Allow {action} {resource}");
            assert_eq!(decide("Deny", action.clone(), resource.clone()), deny, "Deny {action} {resource}");
        }
        // Both ways in one statement: either is enough.
        let both = serde_json::json!({ "Action": [DELETE, "s3:Get*"] });
        assert_eq!(decide("Allow", both, res(point)), Allow);
    }

    /// Only identity policies name what is done to access points; everything roll asks for has its name.
    #[test]
    fn who_may_name_access_point_actions() {
        for name in POINT_ACTIONS {
            let identity = serde_json::json!({ "Statement": { "Effect": "Allow", "Action": format!("s3:{name}"), "Resource": "*" } }).to_string();
            assert!(Policy::parse_identity(identity.as_bytes(), 2048).and_then(|p| p.decidable_identity()).is_ok(), "{name}");
            let bucket = serde_json::json!({ "Statement": { "Effect": "Allow", "Principal": "*", "Action": format!("s3:{name}"), "Resource": "arn:aws:s3:::bkt" } }).to_string();
            assert!(Policy::parse(bucket.as_bytes(), "bkt").is_err(), "{name} in a bucket policy");
            let point = serde_json::json!({ "Statement": { "Effect": "Allow", "Principal": "*", "Action": format!("s3:{name}"), "Resource": "arn:aws:s3:us-east-1:123456789012:accesspoint/reader" } }).to_string();
            assert!(crate::accesspoint::load_policy(Some(&point)).is_err(), "{name} in an access point's own");
            // Read, and not saved yet.
            for refused in [crate::check_new_identity_policy(&identity, 2048).unwrap_err(), crate::validate_identity_policy(&identity, 2048).unwrap_err()] {
                assert!(refused.contains(name) && refused.contains("soon"), "{name}: {refused}");
            }
        }
        let control = include_str!("accesspoint/control.rs");
        let mut asked = 0;
        for (at, _) in control.match_indices("AccessPoint") {
            let (Some(from), Some(len)) = (control[..at].rfind('"'), control[at..].find('"')) else { continue };
            let text = &control[from + 1..at + len];
            let line = &control[control[..at].rfind('\n').unwrap_or(0)..at];
            if !(line.contains("permit(") || line.contains("require_identity(")) {
                continue;
            }
            let base = text.strip_prefix("s3:").unwrap_or(text);
            for name in if text.starts_with("s3:") { vec![base.to_string()] } else { vec![base.to_string(), format!("{base}ForObjectLambda")] } {
                assert!(is_point_action(&format!("s3:{name}")), "{name} is asked for and can't be named");
                asked += 1;
            }
        }
        assert_eq!(asked, POINT_ACTIONS.len());
    }

    #[test]
    fn wildcards() {
        assert!(wildcard("*", "", false));
        assert!(wildcard("a*c", "abbbc", false));
        assert!(wildcard("a?c", "abc", false));
        assert!(!wildcard("a?c", "ac", false));
        assert!(wildcard("s3:Get*", "s3:getobject", true));
        assert!(!wildcard("s3:Get*", "s3:getobject", false));
        assert!(wildcard("arn:aws:s3:::bkt/*", OBJ, false));
        assert!(!wildcard("arn:aws:s3:::bkt/*", "arn:aws:s3:::bkt", false));
        assert!(wildcard("*a*b*", "xxaxxbxx", false));
        assert!(!wildcard("*a*b", "xxaxxbxxc", false));
    }

    /// Both ways of matching say the same as the plain definition, on many random patterns and names.
    #[test]
    fn all_ways_of_matching_agree() {
        fn plain(p: &[Place], v: &[char]) -> bool {
            let mut row = vec![false; v.len() + 1];
            row[0] = true;
            for c in p {
                let was = row.clone();
                for n in 0..=v.len() {
                    row[n] = match c {
                        Place::Run => was[..=n].contains(&true),
                        Place::One => n > 0 && was[n - 1],
                        Place::Is(c) => n > 0 && was[n - 1] && v[n - 1] == *c,
                    };
                }
            }
            row[v.len()]
        }
        let mut x = 42u64;
        let mut below = |n: u64| {
            x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (x >> 33) % n
        };
        let (mut yes, mut long) = (0, 0);
        for round in 0..20_000 {
            // Few characters, so that much fits nearly; some longer than a word of bits.
            let most = if round % 10 == 0 { 200 } else { 12 };
            let mut p: Vec<Place> = (0..below(most)).map(|_| [Place::Run, Place::One, Place::Is('a'), Place::Is('b'), Place::Is('é')][below(5) as usize]).collect();
            let mut v: String = (0..below(most)).map(|_| ['a', 'a', 'b', 'é', '*'][below(5) as usize]).collect();
            if round % 3 == 0 {
                // A name made of the pattern.
                v = p.iter().map(|c| match c { Place::Run => "ab".repeat(below(3) as usize), Place::One => "b".into(), Place::Is(c) => c.to_string() }).collect();
            }
            if round % 7 == 0 {
                // One that goes back again and again.
                p = [vec![Place::Run], vec![Place::Is('a'); below(70) as usize], vec![Place::Is('b')]].concat().repeat(1 + below(3) as usize);
                v = "a".repeat(below(300) as usize) + ["", "b", "ab"][below(3) as usize];
            }
            let want = plain(&p, &v.chars().collect::<Vec<_>>());
            let mut r = Reached::new(&p, &v);
            assert_eq!((matches(&p, &v), r.read(&v) && r.ends()), (want, want), "{p:?} {v}");
            yes += u32::from(want);
            long += u32::from(p.len() > 64);
        }
        assert!(yes > 2000 && long > 500, "{yes} match, {long} are long");
        // The names that begin with a stem, by every short ending: whether one matches, or all do ('x' stands for what no pattern has).
        let mut endings = vec![String::new()];
        let mut from = 0;
        for _ in 0..5 {
            let to = endings.len();
            for n in from..to {
                endings.extend(['a', 'b', 'é', 'x'].map(|c| format!("{}{c}", endings[n])));
            }
            from = to;
        }
        let (mut ones, mut alls) = (0, 0);
        for _ in 0..1000 {
            let p: Vec<Place> = (0..below(5)).map(|_| [Place::Run, Place::Run, Place::One, Place::Is('a'), Place::Is('b'), Place::Is('é')][below(6) as usize]).collect();
            let stem: String = (0..below(5)).map(|_| ['a', 'b', 'é', 'x'][below(4) as usize]).collect();
            let mut fit = endings.iter().map(|e| plain(&p, &format!("{stem}{e}").chars().collect::<Vec<_>>()));
            let (one, all) = (fit.clone().any(|m| m), fit.all(|m| m));
            assert_eq!((matches_from(&p, &stem, true), matches_from(&p, &stem, false)), (one, all), "{p:?} {stem}");
            ones += u32::from(one && !all);
            alls += u32::from(all);
        }
        assert!(ones > 50 && alls > 50, "{ones} have one, {alls} have all");
        // More characters than a byte numbers, ASCII among them.
        let all: Vec<char> = ('!'..='~').filter(|c| !"*?".contains(*c)).chain('\u{4e00}'..'\u{5000}').collect();
        for (from, to) in [(0, all.len()), (80, 400), (0, 90)] {
            let p: Vec<Place> = all[from..to].iter().flat_map(|c| [Place::Run, Place::Is(*c)]).collect();
            let name: String = all[from..to].iter().flat_map(|c| ['x', *c]).collect();
            let mut r = Reached::new(&p, &name);
            assert!(r.read(&name) && r.ends());
            let mut r = Reached::new(&p, &name[1..]);
            assert!(!(r.read(name.trim_end_matches(all[to - 1])) && r.ends()));
        }
    }

    /// A key may hold any character: a pattern covers what's under it whatever the names are.
    #[test]
    fn patterns_cover_every_name() {
        for (pattern, value, says) in [
            ("private/*", "private/*x", true),
            ("private/*", "private/**", true),
            ("private/*", "private/a*b", true),
            ("private/*", "private/*", true),
            ("*/x", "*a/x", true),
            ("private/?*", "private/**x", true),
            ("private/a?c*", "private/a*c*d", true),
            ("private/*?", "private/*", true),
            ("private/*.gz", "private/*x", false),
            ("private/?", "private/*x", false),
            ("private/*", "public/*x", false),
        ] {
            assert_eq!(wildcard(pattern, value, false), says, "{pattern} {value}");
            assert_eq!(wildcard(&pattern.to_uppercase(), value, true), says, "{pattern} {value}");
        }

        let bucket = policy(serde_json::json!({"Statement": [
            {"Effect": "Allow", "Principal": "*", "Action": "s3:*", "Resource": ["arn:aws:s3:::bkt", "arn:aws:s3:::bkt/*"]},
            {"Effect": "Deny", "Principal": "*", "Action": "s3:*", "Resource": ["arn:aws:s3:::bkt/private/*", "arn:aws:s3:::bkt/key?/*"]},
        ]}));
        let user = Policy::parse_identity(
            br#"{"Version":"2012-10-17","Statement":[
                {"Effect":"Allow","Action":"s3:*","Resource":"*"},
                {"Effect":"Deny","Action":"s3:*","Resource":["arn:aws:s3:::bkt/private/*","arn:aws:s3:::bkt/key?/*"]},
                {"Effect":"Deny","Action":"s3:ListBucket","Resource":"arn:aws:s3:::bkt","Condition":{"StringNotLike":{"s3:prefix":"open/*"}}},
                {"Effect":"Deny","Action":"s3:ListBucketVersions","Resource":"arn:aws:s3:::bkt","Condition":{"StringLike":{"s3:prefix":"private/*"}}}]}"#,
            4096,
        )
        .unwrap();
        for (key, says) in [("private/x", Decision::Deny), ("private/*x", Decision::Deny), ("private/**", Decision::Deny), ("private/a*b", Decision::Deny), ("key1/*x", Decision::Deny), ("open/*x", Decision::Allow)] {
            let on = format!("arn:aws:s3:::bkt/{key}");
            assert_eq!(bucket.eval(&Principal::Anonymous, &acct(), "s3:GetObject", &on, &req(&[])), says, "{key}");
            assert_eq!(user.decide("s3:GetObject", &on, &req(&[])), says, "{key}");
        }
        for (prefix, one, other) in [("open/x", Decision::Allow, Decision::Allow), ("open/*x", Decision::Allow, Decision::Allow), ("private/*x", Decision::Deny, Decision::Deny)] {
            let asked = req(&[("s3:prefix", prefix)]);
            assert_eq!(user.decide("s3:ListBucket", "arn:aws:s3:::bkt", &asked), one, "{prefix}");
            assert_eq!(user.decide("s3:ListBucketVersions", "arn:aws:s3:::bkt", &asked), other, "{prefix}");
        }
    }

    /// `ArnEquals` and `ArnLike` say the same, and so do their opposites.
    #[test]
    fn arns_in_conditions() {
        let app = "arn:aws:iam::111122223333:role/app-one";
        for (want, have, says) in [
            (app, app, true),
            ("arn:aws:iam::111122223333:role/App-one", app, false),
            ("arn:aws:iam::111122223333:role/app-*", app, true),
            ("arn:aws:iam::111122223333:role/app-on?", app, true),
            ("arn:aws:iam::111122223333:role/app-?", app, false),
            ("arn:aws:iam::*:role/app-one", app, true),
            ("arn:aws:iam::444455556666:*", app, false),
            // Each part by itself; the last may hold colons.
            ("arn:aws:*::111122223333:role/app-one", app, true),
            ("arn:aws:iam:*:111122223333:role/app-one", app, true),
            ("arn:aws:iam::*:two", "arn:aws:iam::111122223333:one:two", false),
            ("arn:aws:iam::111122223333:*", "arn:aws:iam::111122223333:one:two", true),
            // Not written in six parts.
            ("*", app, true),
            ("arn:aws:iam::*", app, true),
            ("arn:aws:s3::*", app, false),
        ] {
            for op in [Op::ArnEquals, Op::ArnLike, Op::ArnNotEquals, Op::ArnNotLike] {
                assert_eq!(op.test(have, want), says, "{op:?} {want} {have}");
            }
        }

        let role = |name: &str| req(&[("aws:principalarn", &format!("arn:aws:iam::111122223333:role/{name}"))]);
        for (is, isnt) in [("ArnEquals", "ArnNotEquals"), ("ArnLike", "ArnNotLike")] {
            let p = policy(serde_json::json!({"Statement": [
                {"Effect": "Allow", "Principal": "*", "Action": "s3:*", "Resource": "arn:aws:s3:::bkt/*"},
                {"Effect": "Deny", "Principal": "*", "Action": "s3:PutObject", "Resource": "arn:aws:s3:::bkt/*", "Condition": {is: {"aws:PrincipalArn": "arn:aws:iam::111122223333:role/temp-*"}}},
                {"Effect": "Deny", "Principal": "*", "Action": "s3:DeleteObject", "Resource": "arn:aws:s3:::bkt/*", "Condition": {isnt: {"aws:PrincipalArn": "arn:aws:iam::111122223333:role/ops-*"}}},
            ]}));
            let says = |action: &str, name: &str| p.eval(&Principal::Anonymous, &acct(), action, OBJ, &role(name));
            assert_eq!((says("s3:PutObject", "temp-1"), says("s3:PutObject", "ops-1")), (Decision::Deny, Decision::Allow), "{is}");
            assert_eq!((says("s3:DeleteObject", "temp-1"), says("s3:DeleteObject", "ops-1")), (Decision::Deny, Decision::Allow), "{isnt}");
        }
    }

    #[test]
    fn public_read() {
        let p = policy(serde_json::json!({
            "Version": "2012-10-17",
            "Statement": {"Sid": "PublicRead", "Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::bkt/*"}
        }));
        let r = req(&[]);
        assert_eq!(p.eval(&Principal::Anonymous, &acct(), "s3:GetObject", OBJ, &r), Decision::Allow);
        assert_eq!(p.eval(&key("RK1"), &acct(), "s3:GetObject", OBJ, &r), Decision::Allow);
        assert_eq!(p.eval(&Principal::Anonymous, &acct(), "s3:PutObject", OBJ, &r), Decision::None);
        assert_eq!(p.eval(&Principal::Anonymous, &acct(), "s3:ListBucket", "arn:aws:s3:::bkt", &r), Decision::None);
        assert!(p.is_public());
    }

    #[test]
    fn deny_wins_and_principals() {
        let p = policy(serde_json::json!({
            "Statement": [
                {"Effect": "Allow", "Principal": {"AWS": "*"}, "Action": ["s3:*"], "Resource": ["arn:aws:s3:::bkt", "arn:aws:s3:::bkt/*"]},
                {"Effect": "Deny", "Principal": {"AWS": ["RKBAD", "arn:aws:iam::123456789012:user/RKWORSE"]}, "Action": "s3:*", "Resource": "arn:aws:s3:::bkt/*"}
            ]
        }));
        let r = req(&[]);
        assert_eq!(p.eval(&key("RKGOOD"), &acct(), "s3:PutObject", OBJ, &r), Decision::Allow);
        assert_eq!(p.eval(&key("RKBAD"), &acct(), "s3:GetObject", OBJ, &r), Decision::Deny);
        assert_eq!(p.eval(&key("RKWORSE"), &acct(), "s3:GetObject", OBJ, &r), Decision::Deny);
        assert_eq!(p.eval(&key("RKBAD"), &acct(), "s3:ListBucket", "arn:aws:s3:::bkt", &r), Decision::Allow, "the Deny names objects only");
        // Account-wide and canonical principals.
        let p = policy(serde_json::json!({"Statement": [
            {"Effect": "Allow", "Principal": {"AWS": "arn:aws:iam::123456789012:root"}, "Action": "s3:GetObject", "Resource": "arn:aws:s3:::bkt/*"},
            {"Effect": "Allow", "Principal": {"CanonicalUser": "b".repeat(64)}, "Action": "s3:PutObject", "Resource": "arn:aws:s3:::bkt/*"}
        ]}));
        assert_eq!(p.eval(&key("RKANY"), &acct(), "s3:GetObject", OBJ, &r), Decision::Allow);
        assert_eq!(p.eval(&Principal::Anonymous, &acct(), "s3:GetObject", OBJ, &r), Decision::None);
        assert_eq!(p.eval(&key("RKANY"), &acct(), "s3:PutObject", OBJ, &r), Decision::Allow);
        assert_eq!(p.eval(&key_c("RKX", &"c".repeat(64)), &acct(), "s3:PutObject", OBJ, &r), Decision::None);
        assert!(!p.is_public());
    }

    #[test]
    fn not_forms() {
        let p = policy(serde_json::json!({"Statement": [
            {"Effect": "Deny", "NotPrincipal": {"AWS": "RKADMIN"}, "NotAction": ["s3:Get*", "s3:List*"], "Resource": "arn:aws:s3:::bkt/*"},
            {"Effect": "Allow", "Principal": "*", "Action": "s3:*", "NotResource": "arn:aws:s3:::bkt/private/*"}
        ]}));
        let r = req(&[]);
        assert_eq!(p.eval(&key("RKADMIN"), &acct(), "s3:PutObject", OBJ, &r), Decision::Allow);
        assert_eq!(p.eval(&key("RKOTHER"), &acct(), "s3:PutObject", OBJ, &r), Decision::Deny);
        assert_eq!(p.eval(&key("RKOTHER"), &acct(), "s3:GetObject", OBJ, &r), Decision::Allow);
        assert_eq!(p.eval(&key("RKOTHER"), &acct(), "s3:GetObject", "arn:aws:s3:::bkt/private/x", &r), Decision::None);
    }

    #[test]
    fn conditions() {
        let p = policy(serde_json::json!({"Statement": [
            {"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::bkt/*",
             "Condition": {"IpAddress": {"aws:SourceIp": ["10.0.0.0/8", "192.168.1.7"]}, "Bool": {"aws:SecureTransport": "true"}}},
            {"Effect": "Deny", "Principal": "*", "Action": "s3:*", "Resource": "arn:aws:s3:::bkt/*",
             "Condition": {"DateGreaterThan": {"aws:CurrentTime": "2030-01-01T00:00:00Z"}}},
            {"Effect": "Allow", "Principal": "*", "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::bkt",
             "Condition": {"StringLike": {"s3:prefix": ["home/*", ""]}, "NumericLessThanEquals": {"s3:max-keys": 100}, "StringEqualsIfExists": {"s3:delimiter": "/"}}},
            {"Effect": "Deny", "Principal": "*", "Action": "s3:PutObject", "Resource": "arn:aws:s3:::bkt/*",
             "Condition": {"StringNotEquals": {"s3:x-amz-acl": ["private", "bucket-owner-full-control"]}}},
            {"Effect": "Deny", "Principal": "*", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::bkt/*",
             "Condition": {"StringEqualsIgnoreCase": {"s3:ExistingObjectTag/class": "SECRET"}}}
        ]}));
        let anon = Principal::Anonymous;
        let get = |pairs: &[(&'static str, &str)]| p.eval(&anon, &acct(), "s3:GetObject", OBJ, &req(pairs));
        assert_eq!(get(&[("aws:sourceip", "10.1.2.3"), ("aws:securetransport", "true"), ("aws:currenttime", "2026-01-01T00:00:00Z")]), Decision::Allow);
        assert_eq!(get(&[("aws:sourceip", "192.168.1.7"), ("aws:securetransport", "true")]), Decision::Allow);
        assert_eq!(get(&[("aws:sourceip", "8.8.8.8"), ("aws:securetransport", "true")]), Decision::None);
        assert_eq!(get(&[("aws:sourceip", "10.1.2.3"), ("aws:securetransport", "false")]), Decision::None);
        assert_eq!(get(&[("aws:sourceip", "::ffff:10.1.2.3"), ("aws:securetransport", "true")]), Decision::Allow, "v4-mapped addresses");
        assert_eq!(get(&[("aws:sourceip", "10.1.2.3"), ("aws:securetransport", "true"), ("aws:currenttime", "2031-01-01T00:00:00Z")]), Decision::Deny);
        assert_eq!(get(&[("aws:sourceip", "10.1.2.3"), ("aws:securetransport", "true"), ("s3:existingobjecttag/class", "secret")]), Decision::Deny);
        let list = |pairs: &[(&'static str, &str)]| p.eval(&anon, &acct(), "s3:ListBucket", "arn:aws:s3:::bkt", &req(pairs));
        assert_eq!(list(&[("s3:prefix", "home/x/"), ("s3:max-keys", "50")]), Decision::Allow);
        assert_eq!(list(&[("s3:prefix", "home/x/"), ("s3:max-keys", "50"), ("s3:delimiter", "/")]), Decision::Allow);
        assert_eq!(list(&[("s3:prefix", "home/x/"), ("s3:max-keys", "50"), ("s3:delimiter", "-")]), Decision::None);
        assert_eq!(list(&[("s3:prefix", "etc/"), ("s3:max-keys", "50")]), Decision::None);
        assert_eq!(list(&[("s3:prefix", "home/"), ("s3:max-keys", "500")]), Decision::None);
        assert_eq!(list(&[("s3:max-keys", "5")]), Decision::None, "a missing key fails a positive condition");
        let put = |pairs: &[(&'static str, &str)]| p.eval(&anon, &acct(), "s3:PutObject", OBJ, &req(pairs));
        assert_eq!(put(&[("s3:x-amz-acl", "public-read")]), Decision::Deny);
        assert_eq!(put(&[("s3:x-amz-acl", "private")]), Decision::None);
        assert_eq!(put(&[]), Decision::Deny, "negated operators hold when the key is missing");
        assert!(p.is_public(), "the ListBucket statement isn't pinned to fixed sources");
    }

    #[test]
    fn set_operators_and_null() {
        let p = policy(serde_json::json!({"Statement": [
            {"Effect": "Allow", "Principal": "*", "Action": "s3:PutObject", "Resource": "arn:aws:s3:::bkt/*",
             "Condition": {"ForAllValues:StringEquals": {"s3:RequestObjectTagKeys": ["team", "env"]}, "Null": {"s3:x-amz-server-side-encryption": "false"}}},
            {"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::bkt/*",
             "Condition": {"ForAnyValue:StringLike": {"aws:UserAgent": ["*curl*"]}}}
        ]}));
        let put = |pairs: &[(&'static str, &str)]| p.eval(&Principal::Anonymous, &acct(), "s3:PutObject", OBJ, &req(pairs));
        assert_eq!(put(&[("s3:requestobjecttagkeys", "team"), ("s3:requestobjecttagkeys", "env"), ("s3:x-amz-server-side-encryption", "AES256")]), Decision::Allow);
        assert_eq!(put(&[("s3:requestobjecttagkeys", "team"), ("s3:requestobjecttagkeys", "cost"), ("s3:x-amz-server-side-encryption", "AES256")]), Decision::None);
        assert_eq!(put(&[("s3:x-amz-server-side-encryption", "AES256")]), Decision::Allow, "ForAllValues holds for no values");
        assert_eq!(put(&[("s3:requestobjecttagkeys", "team")]), Decision::None, "Null: false needs the key");
        let get = |pairs: &[(&'static str, &str)]| p.eval(&Principal::Anonymous, &acct(), "s3:GetObject", OBJ, &req(pairs));
        assert_eq!(get(&[("aws:useragent", "curl/8.0")]), Decision::Allow);
        assert_eq!(get(&[("aws:useragent", "wget")]), Decision::None);
        assert_eq!(get(&[]), Decision::None);
    }

    #[test]
    fn a_policy_reads_for_a_branch_as_for_its_parent() {
        let arn = |r: &str| format!("arn:aws:s3:::{r}");
        for r in ["shop", "shop/*", "shop/logs/a*", "sho?/x", "sh*", "s*p/x", "s*p*", "*shop*/*.png", "**", "sh*p/*/y", "*/private/*", "shop*", "????", "?*/z"] {
            let now = resources_of_branch(&arn(r), "shop", "try-1");
            assert!(!now.is_empty(), "{r}");
            for key in ["", "/", "/x", "/logs/abc", "/a.png", "/q/y", "/private/k", "/p/x", "/z", "-other", "-other/x", "op/x"] {
                let was = wildcard(&arn(r), &arn(&format!("shop{key}")), false);
                let is = now.iter().any(|n| wildcard(n, &arn(&format!("try-1{key}")), false));
                assert_eq!(was, is, "{r} on {key:?}: {now:?}");
            }
        }
        assert!(resources_of_branch(&arn("other/*"), "shop", "try-1").is_empty());
        assert_eq!(resources_of_branch("arn:aws:s3express:us-east-1:123456789012:bucket/a--x-s3/k*", "a--x-s3", "b--x-s3"), ["arn:aws:s3express:us-east-1:123456789012:bucket/b--x-s3/k*"]);

        let doc = serde_json::json!({"Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": ["arn:aws:s3:::shop/*"]},
            {"Effect": "Deny", "Principal": "*", "Action": "s3:*", "NotResource": "arn:aws:s3:::shop/open/${aws:username}/*"},
        ]});
        let (now, public) = Policy::of_branch(&doc.to_string(), "shop", "try-1", false).unwrap().unwrap();
        assert!(public && now.contains("try-1/open/${aws:username}/*") && !now.contains("shop"), "{now}");
        assert!(Policy::parse(now.as_bytes(), "try-1").is_ok());
        // Only what it denies.
        let (now, public) = Policy::of_branch(&doc.to_string(), "shop", "try-1", true).unwrap().unwrap();
        assert!(!public && !now.contains("Allow") && now.contains("try-1/open/"), "{now}");
        let allows = r#"{"Statement":{"Effect":"Allow","Principal":"*","Action":"s3:*","Resource":"arn:aws:s3:::shop/*"}}"#;
        assert_eq!(Policy::of_branch(allows, "shop", "try-1", true), Some(None));
        assert!(Policy::of_branch(r#"{"Statement":{"Effect":"Deny","Principal":"*","Action":"s3:*","Resource":"arn:aws:s3:::gone/*"}}"#, "shop", "try-1", true).is_none());
    }

    #[test]
    fn publicness() {
        let public = |c: serde_json::Value| {
            let mut s = serde_json::json!({"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::bkt/*"});
            if !c.is_null() {
                s["Condition"] = c;
            }
            policy(serde_json::json!({"Statement": [s]})).is_public()
        };
        assert!(public(serde_json::Value::Null));
        assert!(!public(serde_json::json!({"IpAddress": {"aws:SourceIp": "203.0.113.0/24"}})));
        assert!(public(serde_json::json!({"IpAddress": {"aws:SourceIp": "0.0.0.0/0"}})));
        assert!(!public(serde_json::json!({"StringEquals": {"aws:SourceVpc": "vpc-1"}})));
        assert!(public(serde_json::json!({"StringLike": {"aws:SourceVpc": "vpc-*"}})));
        assert!(public(serde_json::json!({"StringEquals": {"s3:prefix": "x"}})));
        for op in ["ArnEquals", "ArnLike"] {
            assert!(!public(serde_json::json!({op: {"aws:SourceArn": "arn:aws:s3:::one"}})), "{op}");
            assert!(public(serde_json::json!({op: {"aws:SourceArn": "arn:aws:s3:::*"}})), "{op}");
            assert!(public(serde_json::json!({op: {"aws:SourceArn": ["arn:aws:s3:::one", "arn:aws:s3:::tw?"]}})), "{op}");
        }
        let deny = policy(serde_json::json!({"Statement": {"Effect": "Deny", "Principal": "*", "Action": "s3:*", "Resource": "arn:aws:s3:::bkt/*"}}));
        assert!(!deny.is_public());
    }

    #[test]
    fn malformed_policies() {
        let s = |stmt: serde_json::Value| serde_json::json!({"Version": "2012-10-17", "Statement": stmt});
        let base = || serde_json::json!({"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::bkt/*"});
        let with = |k: &str, v: serde_json::Value| {
            let mut b = base();
            b[k] = v;
            s(b)
        };
        let without = |k: &str| {
            let mut b = base();
            b.as_object_mut().unwrap().remove(k);
            s(b)
        };
        assert!(Policy::parse(b"not json", "bkt").is_err());
        assert!(Policy::parse(b"[]", "bkt").is_err());
        assert!(err(serde_json::json!({"Version": "2012-10-17"})).contains("Statement"));
        assert!(err(serde_json::json!({"Version": "2020-01-01", "Statement": base()})).contains("version"));
        assert!(err(with("Effect", "Maybe".into())).contains("effect"));
        assert!(err(without("Effect")).contains("Effect"));
        assert!(err(without("Principal")).contains("Principal"));
        assert!(err(without("Action")).contains("Action"));
        assert!(err(without("Resource")).contains("Resource"));
        assert!(err(with("Action", "s3:GetObjekt".into())).contains("action"));
        assert!(err(with("Action", "ec2:RunInstances".into())).contains("action"));
        assert!(err(with("Resource", "arn:aws:s3:::other/*".into())).contains("resource"));
        assert!(err(with("Resource", "bkt/*".into())).contains("resource"));
        assert!(err(with("Principal", serde_json::json!({"AWS": "arn:aws:iam::*:user/x"}))).contains("principal"));
        assert!(err(with("Principal", serde_json::json!({"Nobody": "x"}))).contains("principal"));
        assert!(err(with("Condition", serde_json::json!({"StringSortOf": {"aws:Referer": "x"}}))).contains("Condition"));
        assert!(err(with("Condition", serde_json::json!({"IpAddress": {"aws:SourceIp": "nope"}}))).contains("IP"));
        assert!(err(with("Extra", "x".into())).contains("Unknown"));
        assert!(err(s(serde_json::json!([{"Sid": "a", "Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": "*"}, {"Sid": "a", "Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": "*"}]))).contains("unique"));
        let big = format!("{{\"Statement\": [], \"Id\": \"{}\"}}", "x".repeat(MAX_POLICY_BYTES));
        assert!(Policy::parse(big.as_bytes(), "bkt").unwrap_err().message.contains("size"));
        // Fine: wildcards, other partitions, both versions, Service principals.
        policy(with("Action", serde_json::json!(["s3:Get*", "s3:*Object", "*"])));
        policy(with("Resource", serde_json::json!(["arn:aws:s3:::bkt", "arn:aws:s3:::b*/x", "*"])));
        policy(with("Principal", serde_json::json!({"Service": "logging.s3.amazonaws.com"})));
        policy(serde_json::json!({"Version": "2008-10-17", "Id": "x", "Statement": [base()]}));
    }

    #[test]
    fn role_and_session_principals() {
        let role = "arn:aws:iam::123456789012:role/uploader";
        let session = "arn:aws:sts::123456789012:assumed-role/uploader/web-1";
        let who = session_principal(role, session);
        let r = req(&[]);
        let allow = |p: serde_json::Value| policy(serde_json::json!({"Statement": [{"Effect": "Allow", "Principal": p, "Action": "s3:GetObject", "Resource": "arn:aws:s3:::bkt/*"}]}));
        assert_eq!(allow(serde_json::json!({"AWS": role})).eval(&who, &acct(), "s3:GetObject", OBJ, &r), Decision::Allow);
        assert_eq!(allow(serde_json::json!({"AWS": session})).eval(&who, &acct(), "s3:GetObject", OBJ, &r), Decision::Allow);
        assert_eq!(allow(serde_json::json!({"AWS": "arn:aws:sts::123456789012:assumed-role/uploader/web-2"})).eval(&who, &acct(), "s3:GetObject", OBJ, &r), Decision::None);
        assert_eq!(allow(serde_json::json!({"AWS": "arn:aws:iam::123456789012:role/other"})).eval(&who, &acct(), "s3:GetObject", OBJ, &r), Decision::None);
        assert_eq!(allow(serde_json::json!({"AWS": "123456789012"})).eval(&who, &acct(), "s3:GetObject", OBJ, &r), Decision::Allow, "the account");
        assert_eq!(allow(serde_json::json!({"AWS": role})).eval(&key("RK1"), &acct(), "s3:GetObject", OBJ, &r), Decision::None, "a key isn't the role");
        assert!(Policy::parse(serde_json::json!({"Statement": [{"Effect": "Allow", "Principal": {"AWS": "arn:aws:sts::1:assumed-role/*"}, "Action": "s3:*", "Resource": "*"}]}).to_string().as_bytes(), "bkt").is_err(), "no wildcards in ARNs");
    }

    #[test]
    fn identity_policies() {
        let id = |v: serde_json::Value| Policy::parse_identity(v.to_string().as_bytes(), 2048);
        let p = id(serde_json::json!({"Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": ["s3:GetObject", "s3:PutObject", "kms:Decrypt"], "Resource": ["arn:aws:s3:::bkt/up/*", "arn:aws:kms:us-east-1:1:key/x"]},
            {"Effect": "Deny", "Action": "s3:PutObject", "Resource": "*", "Condition": {"StringNotEquals": {"aws:PrincipalTag/team": "red"}}},
        ]}))
        .unwrap();
        let red = req(&[("aws:principaltag/team", "red")]);
        let blue = req(&[("aws:principaltag/team", "blue")]);
        assert_eq!(p.eval(&Principal::Anonymous, &acct(), "s3:GetObject", "arn:aws:s3:::bkt/up/a", &red), Decision::Allow);
        assert_eq!(p.eval(&Principal::Anonymous, &acct(), "s3:PutObject", "arn:aws:s3:::bkt/up/a", &red), Decision::Allow);
        assert_eq!(p.eval(&Principal::Anonymous, &acct(), "s3:PutObject", "arn:aws:s3:::bkt/up/a", &blue), Decision::Deny);
        assert_eq!(p.eval(&Principal::Anonymous, &acct(), "s3:GetObject", "arn:aws:s3:::bkt/other", &red), Decision::None);
        assert_eq!(p.eval(&Principal::Anonymous, &acct(), "s3:GetObject", "arn:aws:s3:::other/up/a", &red), Decision::None, "any bucket can be named; only matching ones allow");
        // A principal, an unknown S3 action, a malformed action and size are refused.
        assert!(id(serde_json::json!({"Statement": [{"Effect": "Allow", "Principal": "*", "Action": "s3:*", "Resource": "*"}]})).is_err());
        assert!(id(serde_json::json!({"Statement": [{"Effect": "Allow", "NotPrincipal": {"AWS": "x"}, "Action": "s3:*", "Resource": "*"}]})).is_err());
        let allow_not = serde_json::json!({"Statement": [{"Effect": "Allow", "NotPrincipal": {"AWS": "123456789012"}, "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::bkt"}]}).to_string();
        assert!(Policy::parse(allow_not.as_bytes(), "bkt").is_err(), "NotPrincipal only goes with Deny, as on AWS");
        assert!(Policy::load(allow_not.as_bytes()).is_ok(), "a policy stored before that check still loads");
        assert!(id(serde_json::json!({"Statement": [{"Effect": "Allow", "Action": "s3:Teleport", "Resource": "*"}]})).is_err());
        assert!(id(serde_json::json!({"Statement": [{"Effect": "Allow", "Action": "not an action", "Resource": "*"}]})).is_err());
        assert!(Policy::parse_identity(&[b' '; 2049], 2048).is_err());
        id(serde_json::json!({"Statement": {"Effect": "Allow", "Action": "*", "Resource": "*"}})).unwrap();
    }
}
