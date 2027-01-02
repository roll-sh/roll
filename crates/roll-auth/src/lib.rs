//! Who may call roll's control-plane APIs.
//!
//! rolld merges every product's HTTP control plane onto one router and puts [`check`] in front of
//! all of it, once. Each route has an [`Access`] (rolld lists them in one place:
//! `crates/rolld/src/auth.rs`):
//!
//! - [`Access::Public`] routes pass as they are.
//! - The operator's token (`ROLL_ADMIN_TOKEN`, as `Authorization: Bearer`) opens every other
//!   route, and the request then carries [`Operator`] in its extensions: a product with
//!   credentials of its own takes that as its operator without ever seeing the token.
//! - [`Access::Credential`] routes also take the product's own credentials (storage console
//!   sessions, tasks API keys, stream API keys): a request with an `Authorization` header goes on
//!   to the product, which verifies it. Without one it's a 401.
//! - [`Access::Product`] routes decide everything themselves, anonymous callers included (roll
//!   code's owners, tokens and public repositories; signed internal hops).
//! - [`Access::User`] routes take the operator or any signed-in user; the product scopes what a
//!   user sees (workspace projects, search clusters).
//! - [`Access::UserOrCredential`] routes take both: a signed-in user, whom the product scopes, or a
//!   request with an `Authorization` header the product verifies (roll secrets: a person's own
//!   projects, or a secrets token).
//! - Everything else, and every path no route matches, is [`Access::Operator`]: the token or 401.
//!
//! People sign in with a session cookie (docs/accounts.md). The gate resolves it through
//! [`Sessions`] on every request (nothing is cached), checks CSRF on writes, and puts
//! [`SignedIn`] in the request's extensions; an admin's session also carries [`Operator`]. A
//! signed-in user who isn't an admin gets 403 on [`Access::Operator`] routes (and on
//! [`Access::Credential`] routes without the product's credential).
//!
//! Without a token (a daemon on loopback, local development) the gate lets everything through
//! and products behave as they always have; a session cookie still says who is signed in.
//!
//! Scoped tokens (docs/permissions.md) are an [`Authorizer`]'s: a request bearing one goes to it
//! whatever the route and whether or not the operator's token is set, so a token's limits hold
//! everywhere. It sends allowed requests on with [`Operator`] and a [`Grant`] in their extensions.
//!
//! The gate decides when something is opened. What stays open is asked about again ([`stay`]).

pub mod approval;
pub mod audit;
pub mod credentials;
pub mod dpop;
pub mod lockdown;
pub mod mcp;
pub mod passwords;
pub mod person_only;
pub mod roles;
pub mod scope;
pub mod sensitive;
pub mod fixed;
pub mod stay;
pub mod tasks;
pub mod totp;

pub use fixed::{Fixed, FixedBy};
pub use audit::{Actor, Audit, AuditLog, AuditRow, AuditTo, EnvelopeRow, EventOutcome, McpConnection, Outcome, ProductEvent};
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use roll_crypto::sha2::{Digest, Sha256};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tower_http::cors::{AllowHeaders, AllowOrigin, CorsLayer, ExposeHeaders};

/// The operator's token. `Debug` never shows it.
#[derive(Clone)]
pub struct AdminToken(Arc<str>);

impl AdminToken {
    pub const MIN_LEN: usize = 32;

    pub fn new(token: &str) -> Result<Self, &'static str> {
        let t = token.trim();
        if t.len() < Self::MIN_LEN {
            return Err("must be at least 32 characters");
        }
        if !t.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("must be printable ASCII without spaces");
        }
        Ok(Self(t.into()))
    }

    /// Whether `presented` is this token, in time that doesn't depend on where they differ.
    pub fn matches(&self, presented: &str) -> bool {
        constant_eq(presented.as_bytes(), self.0.as_bytes())
    }
}

impl fmt::Debug for AdminToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdminToken(…)")
    }
}

/// Equal, comparing every byte (only a difference in length returns early).
pub fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The token in `Authorization: Bearer <token>`.
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers.get(header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    Some(token.trim()).filter(|t| scheme.eq_ignore_ascii_case("bearer") && !t.is_empty())
}

/// The token in `Authorization: DPoP <token>` (RFC 9449 7.1): a token bound to a key, whose
/// request carries a `DPoP` proof the authorizer checks.
pub fn dpop_bound(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers.get(header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    Some(token.trim()).filter(|t| scheme.eq_ignore_ascii_case("dpop") && !t.is_empty())
}

/// A grant's token as a request presents it: `Authorization: Bearer <token>`, `DPoP <token>`
/// ([`dpop_bound`]), or as the password of `Basic` (what git sends). Only grant tokens are taken
/// from `Basic`.
pub fn grant_credential(headers: &HeaderMap) -> Option<String> {
    if let Some(t) = bearer(headers).or_else(|| dpop_bound(headers)) {
        return Some(t.to_string());
    }
    use base64::Engine;
    let (scheme, value) = headers.get(header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD.decode(value.trim()).ok()?;
    let (_, password) = String::from_utf8(decoded).ok()?.split_once(':').map(|(u, p)| (u.to_string(), p.to_string()))?;
    (is_grant_token(&password) || password.starts_with("rlf_")).then_some(password)
}

/// On a request that came in from outside roll, by whichever listener: a client's, whatever it goes on to, and never one of roll's own
/// calls. Every listener sets it. (A request off the network never has extensions; one that roll makes in process hasn't this one.)
#[derive(Clone, Copy, Debug)]
pub struct FromOutside;

/// `router` as a listener serves it: what comes in is [`FromOutside`].
pub fn from_outside(router: axum::Router) -> axum::Router {
    router.layer(axum::middleware::map_request(|mut req: Request| async move {
        req.extensions_mut().insert(FromOutside);
        req
    }))
}

/// In a request's extensions when it carried the operator's token.
#[derive(Clone, Copy, Debug)]
pub struct Operator;

/// Work roll does later for a grant (MCP Events' webhook deliveries read their feed as it): set
/// only by roll's own code on a request it makes in process (a request off the network never has
/// extensions), never with an `Authorization` header. The gate hands it to the authorizer, which
/// looks the grant up by id, as it is now, and decides and audits as for the grant's own token.
#[derive(Clone, Debug)]
pub struct ActAs(pub Arc<str>);

/// roll's own call as the operator, made on another node: set only by roll's own code, from a
/// verified hop whose mark says which in-process caller made it there (roll's MCP gateway calling
/// roll apps: `apps_control::mcp_env::from_hop`), never with an `Authorization` header. The gate
/// lets it through as the operator, as the caller's in-process call was on the node it ran on.
/// A request off the network never has extensions.
#[derive(Clone, Copy, Debug)]
pub struct ActAsOperator;

/// Something a person did where roll knows it was them without a session (a button they pressed
/// in chat, their chat identity linked to their account by them): set only by roll's own code on a
/// request it makes in process, never with an `Authorization` header or a cookie. The gate looks
/// the person (`usr_…`) up as they are now and goes on exactly as their session would: what they
/// may do signed in is what the request may do, and a person who can't sign in any more is
/// refused. Their company's sign-in policy holds too ([`Sessions::acting_lacks`], and its
/// allowed networks: such a request has no address, so a company that limits them takes none).
#[derive(Clone, Debug)]
pub struct ActAsPerson(pub Arc<str>);

/// On a request the gate decided as an agent's (a call through roll's MCP server, held by the
/// policy's agent rules: `agents_ask`, an agents-only `never`): what a product does later for it on
/// another product's resources (roll apps' rollback with its data) is decided, and made, as an
/// agent's too.
#[derive(Clone, Copy, Debug)]
pub struct AgentCall;

/// Whether the request's grant is a bot's turn's (roll-access's `turns::is_turn`), as rolld's gate
/// read it with the grant: a product asks this rather than reading the grant again. Absent (a
/// grant that didn't come through the gate): unknown.
#[derive(Clone, Copy, Debug)]
pub struct TurnGrant(pub bool);

impl ActAsPerson {
    /// How the person is named where a grant's id goes otherwise (a signed hop's acting slot,
    /// `roll_cluster::Acting`, on the way to a resource's owner node): `person:usr_…`. No grant's
    /// id starts so.
    pub const HOP: &'static str = "person:";

    /// The person as a signed hop's acting slot carries them.
    pub fn hop(&self) -> String {
        format!("{}{}", Self::HOP, self.0)
    }

    /// The person a signed hop's acting slot names; `None`: a grant's id (the gate acts for the
    /// grant, [`ActAs`]), or nobody's.
    pub fn from_hop(acting: &str) -> Option<ActAsPerson> {
        acting.strip_prefix(Self::HOP).filter(|p| !p.is_empty()).map(|p| ActAsPerson(p.into()))
    }
}

impl Operator {
    pub fn on(extensions: &axum::http::Extensions) -> bool {
        extensions.get::<Operator>().is_some()
    }
}

/// In a request's extensions when a scoped token or an OAuth connection made it (with
/// [`Operator`]: the request goes on as the operator's, narrowed by the gate). Products that need
/// a second check inside one request ask [`Grant::allows`]; the operator's requests have none.
#[derive(Clone)]
pub struct Grant {
    /// `tok_…`: the stable principal id.
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub kind: GrantKind,
    pub scope: Arc<scope::Scope>,
    /// A signed-in user's own token (`usr_…`): it acts as that user (docs/permissions.md, "Users'
    /// own tokens"), never as more. `None`: the operator's (or an admin's from before).
    pub user: Option<Arc<str>>,
    /// What `scope` doesn't allow asks a person instead of being refused.
    pub ask_otherwise: bool,
    /// `user` signed this client in themselves: they allowed it on roll's consent screen (the
    /// authorization-code flow) or approved its device code. False for everything else: tokens,
    /// sessions, workloads, machine clients, and an app their company's identity provider signed
    /// in for them (enterprise-managed, docs/permissions.md), which nobody was asked about. What
    /// belongs to the person rather than to their rights (roll secrets' personal values) follows
    /// this, never `kind`.
    pub consented: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantKind {
    Token,
    Oauth,
    /// A signed-in person's session: their memberships' roles as rules (docs/members.md), built on
    /// every request and never stored, listed or revocable as a token is. Its `id` is the
    /// session's (`ses_…`) and its `user` the person.
    Session,
}

impl Grant {
    pub fn on(extensions: &axum::http::Extensions) -> Option<&Grant> {
        extensions.get::<Grant>()
    }

    /// What the grant says about `action` on one resource.
    pub fn allows(&self, resource: &scope::Resource, action: scope::Action) -> scope::Outcome {
        self.scope.outcome(&scope::Target::One(resource.clone()), action)
    }
}

/// In a request to a route that names none of its resource's indices but answers only what the
/// grant reaches of it (the catalogue's `filters_index`; search's ES|QL): the indices the gate's
/// decision reaches, as [`scope::Scope::indices_reaching`] says for the grant (and, for a person's
/// own token, within their session). `None` in it: the whole resource. Absent: no grant (the
/// operator's request).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexScope(pub Option<Vec<String>>);

impl IndexScope {
    pub fn on(extensions: &axum::http::Extensions) -> Option<&IndexScope> {
        extensions.get::<IndexScope>()
    }
}

/// In a request whose product finds out more of what it's about than the request says (roll secrets:
/// a backup's environments, a folder's delete, a value's reference): what roll's guardrails say of a
/// part of it, asked as the product comes to it. The gate refused already what the request itself
/// says. Present for an admin's session too, which carries no [`Grant`]. It only takes away.
#[derive(Clone)]
pub struct Guarded {
    rails: std::sync::Arc<dyn Guardrails>,
    /// Some guardrail about the product names some secret keys alone: each key is asked of.
    pub limits_keys: bool,
}

/// The policy's guardrails, as the gate hands them to a product ([`Guarded`]).
pub trait Guardrails: Send + Sync {
    /// Which entries (by their index in `never`) keep `action` on `r` from the request.
    fn about(&self, r: &scope::Resource, action: scope::Action) -> Vec<usize>;
    /// Entry `index`'s refusal.
    fn says(&self, index: usize) -> Kept;
    /// Environment `env` of resource `id` as the entries name it (every preview's is `preview`).
    /// `None`: that couldn't be read.
    fn named(&self, id: &str, env: &str) -> Option<String>;
    /// Looks up now what the entries ask about resource `id`, for a product that is first asked
    /// inside a read or a write of its own.
    fn know(&self, id: &str);
    /// The product answers without what entry `index` keeps: the gate says so on the answer.
    fn leave_out(&self, index: usize);
    /// The entries that took something out, in words (`None`: none did).
    fn left_out(&self) -> Option<String>;
}

/// Why a guardrail keeps something from a request: the refusal's words, and the `guardrail` its
/// answer carries.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub error: String,
    pub guardrail: serde_json::Value,
}

impl Guarded {
    pub fn new(limits_keys: bool, rails: impl Guardrails + 'static) -> Guarded {
        Guarded { rails: std::sync::Arc::new(rails), limits_keys }
    }

    pub fn on(extensions: &axum::http::Extensions) -> Option<&Guarded> {
        extensions.get::<Guarded>()
    }
}

impl std::ops::Deref for Guarded {
    type Target = dyn Guardrails;
    fn deref(&self) -> &Self::Target {
        &*self.rails
    }
}

impl std::fmt::Debug for Guarded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guarded").field("limits_keys", &self.limits_keys).finish_non_exhaustive()
    }
}

/// In a request a person's own token made, beside its [`Grant`]: the person's session grant as it
/// is now (docs/members.md, "Evaluation"). On a member product (`roles::MEMBER_PRODUCTS`) the token
/// reaches only what both allow, so such a product's second check about its own resources asks
/// both. Its rules name nothing else: it has none for another product (roll code, roll apps), and
/// the gate never holds a token within it there, so a check about another product's resource
/// asks the gate instead (roll-access's `Access::acting_may`), never this grant.
#[derive(Clone, Debug)]
pub struct SessionGrant(pub Grant);

impl SessionGrant {
    pub fn on(extensions: &axum::http::Extensions) -> Option<&Grant> {
        extensions.get::<SessionGrant>().map(|s| &s.0)
    }
}

/// In an allowed request that creates something in a workspace project: the project the gate
/// decided it by (`X-Roll-Project`, as it read it). A product makes it there only with this, never
/// by reading the header again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InProject(pub String);

/// The header naming the storage account a request acts in ([`account_named`]).
pub const ACCOUNT_HEADER: &str = "x-roll-account";

/// What the gate checked of a service's own deploy (docs/mcp.md, "A service's own deploy"),
/// pinned for roll apps: `<head sha> <live deployment>`. Set only by the gate (it removes any a
/// request brought); roll apps deploys that commit, refuses when the live deployment moved, and
/// fails the deploy if the settings it goes live with aren't the ones checked. It only ever
/// narrows what a request does.
pub const OWN_DEPLOY_HEADER: &str = "x-roll-own-deploy";

/// The storage account a request names: `X-Roll-Account`, else `?account=`, else none (the
/// default account). The one reader of it: roll-access decides by what this returns and storage
/// acts in it, so the two never read a request differently.
///
/// Refused (a 400, with why): an empty or non-text `X-Roll-Account`, more than one, an empty or
/// repeated `?account=`, and a header and a query that name different accounts.
pub fn account_named(headers: &axum::http::HeaderMap, query: Option<&str>) -> Result<Option<String>, String> {
    let mut sent = headers.get_all(ACCOUNT_HEADER).iter();
    let header = match (sent.next(), sent.next()) {
        (None, _) => None,
        (Some(_), Some(_)) => return Err("X-Roll-Account is given more than once".into()),
        (Some(v), None) => match v.to_str().map(str::trim) {
            Ok("") => return Err("X-Roll-Account names no account: send an account id, or leave it out for the default account".into()),
            Ok(v) => Some(v.to_string()),
            Err(_) => return Err("X-Roll-Account isn't an account id".into()),
        },
    };
    let mut named = query.into_iter().flat_map(|q| url::form_urlencoded::parse(q.as_bytes())).filter(|(k, _)| k == "account").map(|(_, v)| v.trim().to_string());
    let query = match (named.next(), named.next()) {
        (None, _) => None,
        (Some(_), Some(_)) => return Err("?account= is given more than once".into()),
        (Some(v), None) if v.is_empty() => return Err("?account= names no account: give an account id, or leave it out for the default account".into()),
        (Some(v), None) => Some(v),
    };
    match (header, query) {
        (Some(h), Some(q)) if h != q => Err(format!("X-Roll-Account names {h}, ?account= {q}: they must name the same account")),
        (h, q) => Ok(h.or(q)),
    }
}

/// In a person's request the gate decided (their session's, or a token of theirs): whether that
/// same decision allows an action on another resource of the route's product, named by id. The
/// gate resolves it as it resolves the route's own resource: its projects, counting only those
/// that trust it (docs/members.md, "The canvas rule"), with the person's token held within their
/// session. A product narrows a list with it before building its answer, or checks a second
/// resource inside one request. Blocking (it reads the workspace).
///
/// Storage has it in every request the gate decided by rules or guardrails, a token's and an
/// admin's too, for the bucket a setting sends into. One without it and without [`Unheld`] reaches
/// no other bucket.
#[derive(Clone)]
pub struct Reach(pub ReachFn);

/// [`Reach`]'s decision: whether `action` is allowed on the resource `id`.
pub type ReachFn = Arc<dyn Fn(&str, scope::Action) -> bool + Send + Sync>;

/// In a grant's request about one resource: whether the same decision allows an action on that
/// resource in another of its indices (search's clusters), for a second index one request reads.
/// It is resolved as the route's own resource is, projects included. A grant's request without it
/// reaches no other index. Its decision is a [`ReachFn`] of the index.
#[derive(Clone)]
pub struct OtherIndex(pub ReachFn);

/// The gate took this request for whoever runs roll, and no guardrail holds it: the operator's own
/// token, roll's own call as the operator, an open daemon, an admin signed in where no guardrail is
/// about the product. Only the gate says so. A product that would let such a request do more asks
/// for this, never for what's missing (no grant, no [`Reach`]): a request can also be without those
/// because nobody decided it here.
#[derive(Clone, Copy, Debug)]
pub struct Unheld;

impl Unheld {
    pub fn on(extensions: &axum::http::Extensions) -> bool {
        extensions.get::<Unheld>().is_some()
    }
}

impl OtherIndex {
    pub fn on(extensions: &axum::http::Extensions) -> Option<&OtherIndex> {
        extensions.get::<OtherIndex>()
    }

    pub fn allows(&self, index: &str, action: scope::Action) -> bool {
        (self.0)(index, action)
    }

    /// Whether a request may `action` index `index` of the route's resource as well: always
    /// without a grant (the operator, an open daemon, a person on what they own), else only as
    /// the gate's decision says.
    pub fn reaches(extensions: &axum::http::Extensions, index: &str, action: scope::Action) -> bool {
        match OtherIndex::on(extensions) {
            Some(o) => o.allows(index, action),
            None => Grant::on(extensions).is_none() && SessionGrant::on(extensions).is_none(),
        }
    }
}

impl fmt::Debug for OtherIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OtherIndex")
    }
}

impl Reach {
    pub fn on(extensions: &axum::http::Extensions) -> Option<&Reach> {
        extensions.get::<Reach>()
    }

    /// Whether the gate's decision allows `action` on the resource `id`. Blocking.
    pub fn allows(&self, id: &str, action: scope::Action) -> bool {
        (self.0)(id, action)
    }
}

impl fmt::Debug for Reach {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Reach")
    }
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant").field("id", &self.id).field("name", &self.name).field("kind", &self.kind).field("user", &self.user).finish()
    }
}

/// In a grant's request when the grant also allows a stronger action on the route's resource that
/// the catalogue row names (`capable`): a product that can do more within one route does it only
/// with this (Postgres runs SQL as the database's superuser only for a grant that may `admin` it,
/// and lets it drop objects only for one that may `delete`).
/// The operator's requests carry no grant and need none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capable(pub Vec<scope::Action>);

impl Capable {
    pub fn has(&self, a: scope::Action) -> bool {
        self.0.contains(&a)
    }
}

/// In a grant's request when a person's approval is what let it run: this one request approved
/// (`until: None`), or a rule an approval allowed for a while (`until`: when that rule lapses). A
/// product's audit names it ("revealed by token X, approved by Y"). Set only by the gate, on the
/// node that decided: a request forwarded to an owner after the decision doesn't carry it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approved {
    /// `apr_…`
    pub id: Arc<str>,
    /// Who approved it, in order, as the approvals page names them (`operator`, a person's
    /// `usr_…`, a chat approver's `slack:U…`): more than one when roll's policy asks for two
    /// people. Empty when it wasn't recorded.
    pub by: Vec<Arc<str>>,
    /// Unix ms: the remembered rule that allowed it lasts until then. `None`: this request alone.
    pub until: Option<i64>,
}

impl Approved {
    pub fn on(extensions: &axum::http::Extensions) -> Option<&Approved> {
        extensions.get::<Approved>()
    }
}

/// In a token's request: which of its grant's secrets it came with. A token or a machine client
/// that's given a new secret keeps its id, so what outlives the request (a shell in roll apps) ends
/// with this. Not on a workload's: its one secret ends with its grant.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TokenSecret {
    /// As roll-access keeps it.
    pub hash: Arc<str>,
    /// An OAuth access token's. Its client gets another one every hour, so this one's own end ends
    /// nothing; a new credential of its client does. None: a plain token's secret.
    pub access: Option<AccessToken>,
}

/// What [`TokenSecret`] says of an access token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AccessToken {
    /// When it runs out by itself (unix ms).
    pub until: i64,
    /// Which of its client's credentials it was got with, as roll-access counts them.
    pub generation: i64,
}

/// Only what kind it is: a hash of a secret belongs in no log either.
impl fmt::Debug for TokenSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenSecret").field("access", &self.access).finish_non_exhaustive()
    }
}

/// In an allowed grant's request: the client's address as the gate saw it. Requests a product
/// makes on the caller's behalf (roll code's agents relay) carry it on, so an IP allowlist holds
/// for them too. Set only by the gate, and by roll-accounts' audit layer on its own routes (the
/// same reading, through rolld's hook, for its events): extensions never come from the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientIp(pub std::net::IpAddr);

/// Prefixes of the tokens a grant opens requests with: scoped tokens and OAuth access tokens.
pub const GRANT_PREFIXES: [&str; 2] = ["rlt_", "rlo_"];

/// Whether `token` is a grant's (it's decided by the [`Authorizer`], never by a product). A
/// request a node forwards over a signed hop already passed that node's gate: the node it lands
/// on may take such a token as decided.
pub fn is_grant_token(token: &str) -> bool {
    GRANT_PREFIXES.iter().any(|p| token.starts_with(p))
}

/// Grants looked up outside a request (a product acting later on a grant's behalf, like secrets'
/// syncs): the grant as it is now, `None` once it's revoked, expired or gone. Never cache it.
pub trait Grants: Send + Sync + 'static {
    fn grant(&self, id: &str) -> Option<Grant>;
    /// As [`Grants::grant`], telling a grant that's gone (`Ok(None)`) from one that couldn't be
    /// looked up (`Err`: why, never a secret). Whatever would end something for good on "gone"
    /// asks this, so a store that didn't answer for a moment is tried again, never taken for a
    /// revocation. Whatever `grant` says by default.
    fn try_grant(&self, id: &str) -> Result<Option<Grant>, String> {
        Ok(self.grant(id))
    }
    /// As [`Grants::session`], telling someone who can't sign in (`Ok(None)`) from a lookup that
    /// failed (`Err`), as [`Grants::try_grant`] does.
    fn try_session(&self, user: &str) -> Result<Option<Grant>, String> {
        Ok(self.session(user))
    }
    /// `user`'s session grant as it is now (docs/members.md): their memberships' rules, `None` once
    /// they can't sign in. What a person made that acts later (a sync, an identity) acts only while
    /// this allows it. Blocking; never cached.
    fn session(&self, user: &str) -> Option<Grant> {
        let _ = user;
        None
    }
    /// As [`Grants::try_session`], with only `user`'s standing rules: their own and their groups'
    /// roles, never a time-boxed elevation (docs/members-v1-1.md, D16). What decides for others
    /// (a review, a `role:` approver, seeing decoys) asks this. Whatever `try_session` says by
    /// default.
    fn try_standing(&self, user: &str) -> Result<Option<Grant>, String> {
        self.try_session(user)
    }
    /// The session grant a person's token `grant` acts within (`Within`) now: their session with
    /// their live elevations only for a grant an elevation reaches (D19: their sessions and
    /// `roll login`'s connection), their standing rules for any other. `Ok(None)`: no person
    /// behind it, or they can't sign in. Whatever `try_session` says by default.
    fn try_within(&self, grant: &Grant) -> Result<Option<Grant>, String> {
        match grant.user.as_deref() {
            Some(user) => self.try_session(user),
            None => Ok(None),
        }
    }
    /// `user`'s live time-boxed elevations (docs/members-v1-1.md): each one's rules, its end and
    /// its approval. What a product issues under one (roll secrets' dynamic leases) ends by its
    /// `until`, decided per check. None by default.
    fn try_elevations(&self, user: &str) -> Result<Vec<Elevated>, String> {
        let _ = user;
        Ok(Vec::new())
    }
    /// Whose grant `id` is, whether or not it still works: `Some(Some(usr_…))` a person's,
    /// `Some(None)` the operator's, `None` unknown. What a person registered through their token
    /// (a rotator, a sink) is theirs, and acts while they may, after the token ends. Blocking.
    fn owner(&self, id: &str) -> Option<Option<String>> {
        let _ = id;
        None
    }
    /// As [`Grants::owner`], telling an id nobody has (`Ok(None)`) from a lookup that failed
    /// (`Err`), as [`Grants::try_grant`] does.
    fn try_owner(&self, id: &str) -> Result<Option<Option<String>>, String> {
        Ok(self.owner(id))
    }
    /// The ids of every grant `user` owns, live or not (revoked, expired): what offboarding looks
    /// at for what they made through a token of theirs (roll secrets' `person_offboarded`), never
    /// every token in the deployment. `Err` when it couldn't be looked up, or this store doesn't
    /// list them: never "they have none". Blocking.
    fn try_grants_of(&self, user: &str) -> Result<Vec<String>, String> {
        let _ = user;
        Err("this grant store doesn't list a person's grants".into())
    }
}

/// One live time-boxed elevation as a product sees it ([`Grants::try_elevations`]).
#[derive(Clone, Debug)]
pub struct Elevated {
    pub rules: Vec<scope::Rule>,
    /// Unix ms.
    pub until: i64,
    /// Its approval (`apr_…`), and who approved it.
    pub approval: String,
    pub by: Vec<String>,
}

/// The evaluator for scoped tokens (`roll-access`).
pub trait Authorizer: Send + Sync + 'static {
    /// Whether `token` is one of its own (by its prefix): then it alone decides the request.
    fn claims(&self, token: &str) -> bool;
    /// Decide the request: answer it, or run it through `next`.
    fn handle(&self, req: Request, next: Next) -> Pin<Box<dyn Future<Output = Response> + Send + 'static>>;
    /// Decide a signed-in person's request (not an admin's: [`roles::decisions::ADMIN_IS_OPERATOR`])
    /// on a route their session may call, with [`SignedIn`] in its extensions: their memberships
    /// as a [`GrantKind::Session`] grant (docs/members.md). Products that aren't member products
    /// yet see it as before.
    fn handle_session(&self, req: Request, next: Next) -> Pin<Box<dyn Future<Output = Response> + Send + 'static>> {
        Box::pin(next.run(req))
    }
    /// A signed-in person's state-changing request (not a GET, HEAD or OPTIONS) that
    /// [`Authorizer::handle_session`] doesn't decide: an admin's (who acts as the operator), one on
    /// a route that's public or a product's own, or one the gate refused itself (`refused`: its
    /// answer; `next` is then never run). The authorizer answers it as given and writes its audit
    /// row (docs/permissions.md, "Audit"): the gate calls exactly one of the two for such a
    /// request, so each is one row.
    fn witness(&self, req: Request, next: Next, refused: Option<Response>) -> Pin<Box<dyn Future<Output = Response> + Send + 'static>> {
        Box::pin(async move {
            match refused {
                Some(r) => r,
                None => next.run(req).await,
            }
        })
    }
    /// An admin's request with their session, any method ([`roles::decisions::ADMIN_IS_OPERATOR`]):
    /// no rule decides it, but the operator's guardrails hold it (docs/permissions.md,
    /// "Guardrails"). One that passes goes on as before: a state-changing one through
    /// [`Authorizer::witness`], a read straight to `next`.
    fn handle_admin(&self, req: Request, next: Next) -> Pin<Box<dyn Future<Output = Response> + Send + 'static>> {
        if safe(req.method()) { Box::pin(next.run(req)) } else { self.witness(req, next, None) }
    }
}

/// One of roll accounts' SSO connections (docs/accounts.md, "SSO"), as it is now: what enterprise
/// sign-in reads when an identity provider is tied to it ([`Sessions::sso_trust`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SsoTrust {
    pub name: String,
    /// Its issuer (`iss`).
    pub issuer: String,
    /// The email domains a DNS TXT record proved it speaks for.
    pub verified: Vec<String>,
}

/// A signed-in user, in a request's extensions: the gate resolved the session cookie. Products
/// read who it is from here (roll code: the user's owner; workspace: the user's projects).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedIn {
    /// `usr_…`
    pub user: String,
    pub handle: String,
    /// An admin acts as the operator (the request carries [`Operator`] too).
    pub admin: bool,
    /// The user's roll code owner (`own_…`), once it exists.
    pub code_owner: Option<String>,
    /// Until when (ms) the session counts as having proved who it is lately: sudo mode
    /// (docs/accounts.md), its sign-in or its last confirmation. Resolved with the session on
    /// every request, never cached. 0 for anything that isn't a session (a person's token, a
    /// person looked up off a request): it never counts as fresh, and a product asks for
    /// freshness only of a session ([`SignedIn::fresh_at`]).
    pub fresh_until: i64,
    /// The session's public id (`ses_…`).
    pub session: String,
}

impl SignedIn {
    /// Whether the session proved who it is lately, at `now` (ms).
    pub fn fresh_at(&self, now: i64) -> bool {
        self.fresh_until > now
    }
}

/// A session that still owes its second factor, in a request's extensions: only the
/// second-factor routes accept it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecondFactorOwed {
    pub user: String,
    pub session: String,
}

/// What a session cookie's token stands for.
#[derive(Clone, Debug)]
pub enum Session {
    Full(SignedIn),
    SecondFactor(SecondFactorOwed),
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Resolves session cookies (`roll-accounts`): one lookup per request, never cached, so
/// revocation is immediate. `Err` is a database failure (the gate answers 503).
/// What a company's sign-in policy says a session still needs before it reaches past the person's
/// own account (docs/accounts.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// A second factor: an authenticator app or a passkey ("Second factor for everyone").
    SecondFactor,
    /// A passkey used in this session: phishing-resistant sign-in.
    Passkey,
}

pub trait Sessions: Send + Sync + 'static {
    /// The cookie's name: `__Host-roll_session`, or `roll_session` on plain-HTTP local setups.
    fn cookie(&self) -> &str;
    fn resolve<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Option<Session>, String>>;
    /// A user as they are now (`session` left empty), for a token of theirs: `None` once they're
    /// disabled or gone. Never cached.
    fn person<'a>(&'a self, user: &'a str) -> BoxFuture<'a, Result<Option<SignedIn>, String>> {
        let _ = user;
        Box::pin(async { Ok(None) })
    }
    /// The person whose account has this email, as they are now (`None`: no such account, or
    /// disabled): an enterprise identity assertion names a person by email. Never cached.
    fn person_by_email<'a>(&'a self, email: &'a str) -> BoxFuture<'a, Result<Option<SignedIn>, String>> {
        let _ = email;
        Box::pin(async { Ok(None) })
    }
    /// The SSO connection `id` (`sso_…`), as it is now (`None`: no such connection). Enterprise
    /// sign-in trusts a provider tied to one for its verified domains only. Never cached.
    fn sso_trust<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<SsoTrust>, String>> {
        let _ = id;
        Box::pin(async { Ok(None) })
    }
    /// What `user`'s session `session` still lacks that the company requires (docs/accounts.md,
    /// "Second factor for everyone", "Phishing-resistant sign-in"): until then it reaches only the
    /// account's own routes, to set it up. Nothing by default. Never cached.
    fn missing<'a>(&'a self, user: &'a str, session: &'a str) -> BoxFuture<'a, Result<Option<Missing>, String>> {
        let _ = (user, session);
        Box::pin(async { Ok(None) })
    }
    /// What the company's sign-in policy holds against acting for `user` with no session of theirs
    /// ([`ActAsPerson`]: a button they pressed in chat), where [`Sessions::missing`] has no session
    /// to ask about: a required second factor they don't have, or a sign-in required to be
    /// phishing-resistant (a passkey used in the session), which no such action is. Nothing by
    /// default. Never cached.
    fn acting_lacks<'a>(&'a self, user: &'a str) -> BoxFuture<'a, Result<Option<Missing>, String>> {
        let _ = user;
        Box::pin(async { Ok(None) })
    }
    /// Whether `user`'s session may be used from `ip` (`None`: not known): a company's allowed
    /// networks (docs/accounts.md). True by default. Never cached.
    fn network_ok<'a>(&'a self, user: &'a str, ip: Option<std::net::IpAddr>) -> BoxFuture<'a, Result<bool, String>> {
        let _ = (user, ip);
        Box::pin(async { Ok(true) })
    }
    /// Whether session `session` (of `user`) proved who it is recently: sudo mode
    /// (docs/accounts.md). A token made from a session needs it, so a stolen cookie can't mint a
    /// long-lived token. True by default: an implementation without sudo mode keeps tokens as
    /// they were. Never cached.
    fn fresh<'a>(&'a self, user: &'a str, session: &'a str) -> BoxFuture<'a, Result<bool, String>> {
        let _ = (user, session);
        Box::pin(async { Ok(true) })
    }
    /// [`Sessions::person`] for callers off the request path (a product's background work checking
    /// a stored grant): blocking, never cached. `None` by default: an implementation that can't
    /// say keeps a person's grants dead there.
    /// A token of `user`'s was just used (rolld's gate, after [`Sessions::person`]): their last
    /// activity, for dormant people. Blocking; nothing by default.
    fn used(&self, user: &str) {
        let _ = user;
    }

    fn person_now(&self, user: &str) -> Result<Option<SignedIn>, String> {
        let _ = user;
        Ok(None)
    }

    /// The handles of the people `ids` name, disabled and deleted ones too (an audit page naming
    /// who acted and who it was about): blocking, one lookup for all. Unknown ids are left out;
    /// none by default.
    fn handles(&self, ids: &[String]) -> Result<Vec<(String, String)>, String> {
        let _ = ids;
        Ok(Vec::new())
    }
    /// Mail a person about something of theirs (a token of theirs used from a new network,
    /// revoked as leaked, or about to expire). Nothing when they're disabled or gone, or mail is
    /// off. `text` holds no secret.
    fn tell<'a>(&'a self, user: &'a str, subject: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        let _ = (user, subject, text);
        Box::pin(async { Ok(()) })
    }
    /// The admins who can sign in now (ids), to be told of what waits for one (a person's token
    /// waiting for approval). None without accounts.
    fn admins(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// How `user` proves a fresh second factor bound to `binding` (one approval and the request it
    /// decides; docs/permissions.md, "A fresh second factor"): a passkey challenge derived from
    /// it, else their authenticator app, else none. None by default. Never cached.
    fn fresh_factor<'a>(&'a self, user: &'a str, binding: &'a str) -> BoxFuture<'a, Result<FreshFactor, String>> {
        let _ = (user, binding);
        Box::pin(async { Ok(FreshFactor::None) })
    }
    /// Check `user`'s proof for `binding`: the factor it was, or why not (`Ok(Err(..))`, said to
    /// them). A passkey's challenge must have been made for this binding and is used once; a TOTP
    /// code's step is used once. Refused by default.
    fn check_fresh_factor<'a>(&'a self, user: &'a str, binding: &'a str, proof: &'a FactorProof) -> BoxFuture<'a, Result<Result<Factor, String>, String>> {
        let _ = (user, binding, proof);
        Box::pin(async { Ok(Err("roll can't check a second factor here".to_string())) })
    }
    /// Whether sessions are read from a read region's replica (docs/secrets/multi-region.md): a
    /// cookie it doesn't know may be a session the home made since, so the home decides it, as it
    /// does an unknown token. False by default.
    fn replica(&self) -> bool {
        false
    }
}

/// How a person proves a fresh second factor ([`Sessions::fresh_factor`]).
#[derive(Clone, Debug, PartialEq)]
pub enum FreshFactor {
    /// What `navigator.credentials.get` needs (`{id, publicKey}`), its challenge bound.
    Passkey(serde_json::Value),
    /// A code from their authenticator app (they have no passkey).
    Totp,
    /// Neither: they add one first.
    None,
}

/// The factor a fresh proof was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Factor {
    Passkey,
    Totp,
}

impl Factor {
    pub fn as_str(self) -> &'static str {
        match self {
            Factor::Passkey => "passkey",
            Factor::Totp => "totp",
        }
    }
}

/// A fresh proof as a request sends it: `{"passkey": {"id": "pkc_…", "credential": {…}}}` or
/// `{"totp": "123456"}`. Its `Debug` never prints a code.
#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum FactorProof {
    Passkey { id: String, credential: serde_json::Value },
    Totp(String),
}

impl fmt::Debug for FactorProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FactorProof::Passkey { id, .. } => write!(f, "Passkey({id})"),
            FactorProof::Totp(_) => f.write_str("Totp(..)"),
        }
    }
}

/// In the request an [`Authorizer`] decides: who the gate's rules let call its route, so a user's
/// token reaches only what that user's session would.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteAccess(pub Access);

/// The gate's rules, for an [`Authorizer`] to class a route other than the one matched (the request
/// a signed hop carries).
#[derive(Clone)]
pub struct RouteRules(pub Arc<Gate>);

impl RouteRules {
    pub fn access(&self, route: &str) -> Access {
        self.0.access(route)
    }
}

/// The CSRF header a write with a session cookie carries (docs/accounts.md, "CSRF").
pub const CSRF_HEADER: &str = "x-roll-csrf";

/// The CSRF token of a session: derived from its token, so it needs no storage and changes with
/// every session.
pub fn csrf_token(session_token: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"roll-csrf:");
    h.update(session_token.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(h.finalize())
}

/// The value of cookie `name` in the request's `Cookie` headers.
pub fn cookie<'h>(headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

/// Who may call a route; the text says why (or which credential).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Public(&'static str),
    Product(&'static str),
    Credential(&'static str),
    /// The operator or any signed-in user; the product scopes what each sees.
    User(&'static str),
    /// [`Access::User`] and [`Access::Credential`] at once: a signed-in user, or the product's own
    /// credential.
    UserOrCredential(&'static str),
    Operator,
}

impl fmt::Display for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Access::Public(why) => write!(f, "public: {why}"),
            Access::Product(why) => write!(f, "product: {why}"),
            Access::Credential(what) => write!(f, "operator or {what}"),
            Access::User(why) => write!(f, "user: {why}"),
            Access::UserOrCredential(what) => write!(f, "user or {what}"),
            Access::Operator => f.write_str("operator"),
        }
    }
}

/// `route` and every route under it (`/v1/code` covers `/v1/code/repos`, not `/v1/codex`).
#[derive(Clone, Copy, Debug)]
pub struct Rule {
    pub route: &'static str,
    pub access: Access,
}

/// How the gate reads a request's client address (rolld: roll-access's, with its trusted proxies).
pub type ClientIpFn = Arc<dyn Fn(&Request) -> Option<std::net::IpAddr> + Send + Sync>;

pub struct Gate {
    token: Option<AdminToken>,
    rules: Vec<Rule>,
    authorizer: OnceLock<Arc<dyn Authorizer>>,
    sessions: Option<Arc<dyn Sessions>>,
    /// The client's address, for a person's session from an allowed network only.
    client_ip: OnceLock<ClientIpFn>,
    /// Where products' own events go ([`Audit`]), set once.
    audit: OnceLock<Arc<dyn AuditLog>>,
    /// Origins a write with a session cookie may come from (the dashboard's, and the API's own).
    origins: Origins,
    own_origin: Option<HeaderValue>,
    /// Domains whose names hold others' pages on this listener (previews): never a loopback name
    /// to an open gate, though they're under `localhost` (set once).
    hosted: OnceLock<Vec<String>>,
}

impl Gate {
    pub fn new(token: Option<AdminToken>, rules: Vec<Rule>) -> Arc<Self> {
        Arc::new(Self { token, rules, authorizer: OnceLock::new(), sessions: None, client_ip: OnceLock::new(), audit: OnceLock::new(), origins: Origins::List(Vec::new()), own_origin: None, hosted: OnceLock::new() })
    }

    /// Scoped tokens' evaluator, set once when it's ready (before serving).
    /// How to read a request's client address (set once).
    pub fn set_client_ip(&self, f: ClientIpFn) {
        let _ = self.client_ip.set(f);
    }

    /// Domains this listener serves others' pages under (`preview.localhost`): an open gate
    /// answers no name at or under them, `*.localhost` or not (set once).
    pub fn set_hosted(&self, domains: Vec<String>) {
        let _ = self.hosted.set(domains.into_iter().map(|d| d.trim_matches('.').to_ascii_lowercase()).filter(|d| !d.is_empty()).collect());
    }

    pub fn set_authorizer(&self, a: Arc<dyn Authorizer>) {
        let _ = self.authorizer.set(a);
    }

    /// The audit log products' events go to (set once): every request then carries [`AuditTo`],
    /// which [`Audit::on`] reads.
    pub fn set_audit(&self, log: Arc<dyn AuditLog>) {
        let _ = self.audit.set(log);
    }

    /// A gate that also signs people in with session cookies. `origins`: the dashboard's
    /// (`ROLL_DASHBOARD_ORIGIN`); `own`: the API's public URL, whose origin may send writes too.
    pub fn with_sessions(token: Option<AdminToken>, rules: Vec<Rule>, sessions: Arc<dyn Sessions>, origins: Origins, own: &str) -> Arc<Self> {
        let own_origin = origin_of(own).and_then(|o| HeaderValue::from_str(&o).ok());
        Arc::new(Self { token, rules, authorizer: OnceLock::new(), sessions: Some(sessions), client_ip: OnceLock::new(), audit: OnceLock::new(), origins, own_origin, hosted: OnceLock::new() })
    }

    /// The access of a route pattern (as the router has it): its longest matching rule's, else
    /// the operator's.
    pub fn access(&self, route: &str) -> Access {
        self.rules
            .iter()
            .filter(|r| route == r.route || (route.starts_with(r.route) && (r.route.ends_with('/') || route[r.route.len()..].starts_with('/'))))
            .max_by_key(|r| r.route.len())
            .map_or(Access::Operator, |r| r.access)
    }

    /// The client's address, as [`check`] reads it.
    pub fn address(&self, req: &Request) -> Option<std::net::IpAddr> {
        req.extensions().get::<ClientIp>().map(|ip| ip.0).or_else(|| self.client_ip.get().and_then(|f| f(req)))
    }

    /// Whether requests are checked at all (there is a token).
    pub fn enforcing(&self) -> bool {
        self.token.is_some()
    }
}

/// Whether `token` has the shape roll-accounts gives a session's token: `rls_` and 64 lowercase hex
/// digits (32 random bytes). Only such a cookie a read region's replica doesn't know yet goes home:
/// anything else can't be a session anywhere, so it's no session, answered where it came.
pub fn session_shaped(token: &str) -> bool {
    token.strip_prefix("rls_").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// In a read region: a request this node's replica can't decide (a session cookie it doesn't know
/// yet). Its layer sends it to the home as it came (`roll_region::READ_ONLY_HEADER`).
fn error_to_home() -> Response {
    let mut r = error(StatusCode::SERVICE_UNAVAILABLE, "this region can't decide this request: the home region does", "read_only");
    r.headers_mut().insert(roll_region::READ_ONLY_HEADER, axum::http::HeaderValue::from_static("1"));
    r
}

/// The middleware: `router.layer(axum::middleware::from_fn_with_state(gate, roll_auth::check))`.
/// It reads the matched route, so it goes on the router whose routes it guards.
pub async fn check(State(gate): State<Arc<Gate>>, mut req: Request, next: Next) -> Response {
    // Open (no operator token, loopback only): a page anywhere could reach the API by rebinding a
    // name of its own to 127.0.0.1, so only a loopback name (or the API's or the dashboard's own)
    // is answered, and a write from another site's page is refused.
    if gate.token.is_none() {
        let authority = req.uri().authority().map(|a| a.as_str().to_string());
        if !open_host_ok(&gate, req.headers(), authority.as_deref()) {
            return error(StatusCode::MISDIRECTED_REQUEST, OPEN_MISDIRECTED, "misdirected");
        }
        if !open_origin_ok(&gate, req.headers()) {
            return error(StatusCode::FORBIDDEN, "this rolld runs without ROLL_ADMIN_TOKEN, so it answers only local pages", "cross_origin");
        }
    }
    // The client's address, once, for whoever asks after (a session's networks, a product's log).
    if let Some(ip) = gate.client_ip.get().and_then(|f| f(&req))
        && req.extensions().get::<ClientIp>().is_none()
    {
        req.extensions_mut().insert(ClientIp(ip));
    }
    // Where the product's own events go, whoever the request turns out to be (`Audit::on` reads
    // who from what's in the request when the handler runs).
    if let Some(log) = gate.audit.get() {
        let method = Some(req.method().clone());
        req.extensions_mut().insert(AuditTo { log: log.clone(), method });
    }
    let presented = bearer(req.headers());
    if let (Some(token), Some(p)) = (&gate.token, presented)
        && token.matches(p)
    {
        req.extensions_mut().insert(Operator);
        req.extensions_mut().insert(Unheld);
        return next.run(req).await;
    }
    // roll's own call as the operator, from another node (in process only): no token presented.
    if presented.is_none() && !req.headers().contains_key(header::AUTHORIZATION) && req.extensions().get::<ActAsOperator>().is_some() {
        req.extensions_mut().insert(Operator);
        req.extensions_mut().insert(Unheld);
        return next.run(req).await;
    }
    // A public route is public whatever a request carries (a grant holder opening a shared link).
    let public = req.extensions().get::<MatchedPath>().is_some_and(|m| matches!(gate.access(m.as_str()), Access::Public(_)));
    // roll's own work for a grant (in process only): judged as that grant, by the authorizer.
    if !public
        && presented.is_none()
        && !req.headers().contains_key(header::AUTHORIZATION)
        && req.extensions().get::<ActAs>().is_some()
        && let Some(a) = gate.authorizer.get()
    {
        let access = req.extensions().get::<MatchedPath>().map_or(Access::Operator, |m| gate.access(m.as_str()));
        req.extensions_mut().insert(RouteAccess(access));
        req.extensions_mut().insert(RouteRules(gate.clone()));
        return a.handle(req, next).await;
    }
    // A grant, or something that looks like one, never passes as anything else (nor with a cookie).
    if !public
        && let (Some(a), Some(p)) = (gate.authorizer.get(), grant_credential(req.headers()))
        && a.claims(&p)
    {
        let access = req.extensions().get::<MatchedPath>().map_or(Access::Operator, |m| gate.access(m.as_str()));
        req.extensions_mut().insert(RouteAccess(access));
        req.extensions_mut().insert(RouteRules(gate.clone()));
        return a.handle(req, next).await;
    }
    // A request with an `Authorization` header is judged by it alone: the cookie is ignored.
    let authorization = req.headers().contains_key(header::AUTHORIZATION);
    let mut signed_in = None;
    // A person roll acts for (in process only: [`ActAsPerson`]) is who the request is, whatever
    // cookie it carries; without accounts there's nobody to look up, and it's refused.
    let acting = req.extensions().get::<ActAsPerson>().map(|a| a.0.clone()).filter(|_| !authorization);
    if acting.is_some() && gate.sessions.is_none() {
        return error(StatusCode::FORBIDDEN, "roll has no accounts here to act for a person with", "no_accounts");
    }
    // A public route's request is nobody's: its session isn't looked up (a plain form's POST
    // from a signed-in person, such as an unsubscribe page's, carries no CSRF header, and isn't
    // held to the person's networks or second factor either).
    if !authorization
        && !public
        && let Some(sessions) = &gate.sessions
    {
        let session = match &acting {
            Some(user) => match sessions.person(user).await {
                Ok(Some(p)) => Some(Session::Full(p)),
                Ok(None) => return error(StatusCode::FORBIDDEN, "this person can't sign in to roll any more", "person_gone"),
                Err(e) => {
                    tracing::warn!(error = %e, "sessions: lookup failed");
                    return error(StatusCode::SERVICE_UNAVAILABLE, "sessions are unavailable; try again", "unavailable");
                }
            },
            None => match cookie(req.headers(), sessions.cookie()) {
                Some(token) => {
                    let session = match sessions.resolve(token).await {
                        // A read region's replica may not have it yet (a sign-in a moment ago):
                        // the region's layer sends the request home as it came, which decides it.
                        // A cookie that can't be a session is no session, here as at home.
                        Ok(None) if sessions.replica() && session_shaped(token) => return error_to_home(),
                        Ok(s) => s,
                        Err(e) => {
                            tracing::warn!(error = %e, "sessions: lookup failed");
                            return error(StatusCode::SERVICE_UNAVAILABLE, "sessions are unavailable; try again", "unavailable");
                        }
                    };
                    // A WebSocket upgrade is a GET, so the CSRF check below lets it by, and a session
                    // cookie rides along from any page on the API's own site (`SameSite=Lax`): a preview
                    // or an app served under the same domain could open a shell or a tunnel as the person.
                    // A browser always sends its Origin on one, and a session's opens only from the
                    // dashboard's (or the API's own); a token's (the CLIs') is judged by its token alone.
                    if session.is_some() && is_upgrade(req.headers()) && !gate.origin_ok(req.headers(), true) {
                        return error(StatusCode::FORBIDDEN, "a WebSocket with a roll session opens only from roll's dashboard", "origin");
                    }
                    if session.is_some() && !safe(req.method()) && !gate.csrf_ok(req.headers(), token) {
                        return error(StatusCode::FORBIDDEN, "this request needs the X-Roll-CSRF header from GET /v1/accounts/session", "csrf");
                    }
                    session
                }
                None => None,
            },
        };
        if let Some(session) = session {
            // A company's allowed networks (docs/accounts.md, "Allowed networks"): a session is
            // used only from them, whatever it reaches.
            let user = match &session {
                Session::Full(s) => s.user.clone(),
                Session::SecondFactor(s) => s.user.clone(),
            };
            let ip = req.extensions().get::<ClientIp>().map(|c| c.0);
            match sessions.network_ok(&user, ip).await {
                Ok(true) => {}
                Ok(false) => return error(StatusCode::FORBIDDEN, "your company lets roll be used only from its own networks, and this one isn't on its list", "network"),
                Err(e) => {
                    tracing::warn!(error = %e, "sessions: network check failed");
                    return error(StatusCode::SERVICE_UNAVAILABLE, "sessions are unavailable; try again", "unavailable");
                }
            }
            match session {
                Session::Full(s) => {
                    // A company that requires a second factor, or a passkey sign-in: until this
                    // person has one, their session reaches only their account (where they get it).
                    // Acted for without a session ([`ActAsPerson`]), there's no sign-in to hold
                    // the policy against: what it requires of the person themselves must be met,
                    // and a sign-in it requires to be phishing-resistant isn't what this is.
                    if let Some(user) = &acting {
                        match sessions.acting_lacks(user).await {
                            Ok(None) => {}
                            Ok(Some(Missing::SecondFactor)) => return error(StatusCode::FORBIDDEN, "your company requires a second factor: set up an authenticator app or a passkey on your account page first", "second_factor_required"),
                            Ok(Some(Missing::Passkey)) => return error(StatusCode::FORBIDDEN, "your company requires signing in with a passkey, which this isn't: do it signed in to roll", "passkey_required"),
                            Err(e) => {
                                tracing::warn!(error = %e, "sessions: second factor check failed");
                                return error(StatusCode::SERVICE_UNAVAILABLE, "sessions are unavailable; try again", "unavailable");
                            }
                        }
                    } else if !req.uri().path().starts_with("/v1/accounts") {
                        match sessions.missing(&s.user, &s.session).await {
                            Ok(None) => {}
                            Ok(Some(Missing::SecondFactor)) => return error(StatusCode::FORBIDDEN, "your company requires a second factor: set up an authenticator app or a passkey on your account page first", "second_factor_required"),
                            Ok(Some(Missing::Passkey)) => return error(StatusCode::FORBIDDEN, "your company requires a passkey: add one on your account page and confirm it's you with it (or sign in with it)", "passkey_required"),
                            Err(e) => {
                                tracing::warn!(error = %e, "sessions: second factor check failed");
                                return error(StatusCode::SERVICE_UNAVAILABLE, "sessions are unavailable; try again", "unavailable");
                            }
                        }
                    }
                    if s.admin && roles::decisions::ADMIN_IS_OPERATOR {
                        req.extensions_mut().insert(Operator);
                    }
                    // Whether they act as the operator (D9): an admin who doesn't is a member like anyone else.
                    signed_in = Some(s.admin && roles::decisions::ADMIN_IS_OPERATOR);
                    req.extensions_mut().insert(s);
                }
                Session::SecondFactor(s) => {
                    req.extensions_mut().insert(s);
                }
            }
        }
    }
    // A person's request that changes something is an audit row, allowed or refused: the
    // authorizer writes it, deciding the request (`handle_session`) or only watching it (`witness`).
    let witnessed = signed_in.is_some() && !safe(req.method());
    if gate.token.is_none() || signed_in == Some(true) {
        // A person's session on a route it may call is their memberships' grant (docs/members.md),
        // with or without the operator's token: it's who they are, not whether roll checks tokens.
        if signed_in == Some(false)
            && let Some(a) = gate.authorizer.get()
            && req.extensions().get::<MatchedPath>().is_some_and(|m| matches!(gate.access(m.as_str()), Access::User(_) | Access::UserOrCredential(_)))
        {
            return a.handle_session(req, next).await;
        }
        // An admin acts as the operator, held by the guardrails all the same.
        if signed_in == Some(true)
            && let Some(a) = gate.authorizer.get()
        {
            return a.handle_admin(req, next).await;
        }
        req.extensions_mut().insert(Unheld);
        return gate.answer(witnessed, req, next, None).await;
    }
    let access = req.extensions().get::<MatchedPath>().map_or(Access::Operator, |m| gate.access(m.as_str()));
    if signed_in == Some(false)
        && matches!(access, Access::User(_) | Access::UserOrCredential(_))
        && let Some(a) = gate.authorizer.get()
    {
        return a.handle_session(req, next).await;
    }
    let refused = match access {
        Access::Public(_) | Access::Product(_) => None,
        Access::Credential(_) if authorization => None,
        Access::User(_) if signed_in.is_some() => None,
        Access::UserOrCredential(_) if authorization || signed_in.is_some() => None,
        _ if signed_in.is_some() => Some(error(
            StatusCode::FORBIDDEN,
            "your account can use roll code, agents, projects, secrets, previews and search; this API is for roll's admins for now",
            "operator_only",
        )),
        _ => Some(unauthorized()),
    };
    gate.answer(witnessed, req, next, refused).await
}

fn safe(m: &Method) -> bool {
    matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// An HTTP/1.1 upgrade to a WebSocket (`Upgrade: websocket`).
pub fn is_upgrade(headers: &HeaderMap) -> bool {
    headers.get(header::UPGRADE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(',').any(|p| p.trim().eq_ignore_ascii_case("websocket")))
}

impl Gate {
    /// The request run, or the gate's own refusal: through the authorizer when it's a person's
    /// state-changing request (`witnessed`), which answers the same and writes its audit row.
    async fn answer(&self, witnessed: bool, req: Request, next: Next, refused: Option<Response>) -> Response {
        if witnessed && let Some(a) = self.authorizer.get() {
            return a.witness(req, next, refused).await;
        }
        match refused {
            Some(r) => r,
            None => next.run(req).await,
        }
    }

    /// The CSRF header matches the session, and the origin (when sent) is one we serve.
    fn csrf_ok(&self, headers: &HeaderMap, session_token: &str) -> bool {
        let header_ok = headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok()).is_some_and(|v| constant_eq(v.trim().as_bytes(), csrf_token(session_token).as_bytes()));
        header_ok && self.origin_ok(headers, false)
    }

    /// The request's origin is one we serve: the dashboard's, or the API's own. Without one, only
    /// when it isn't `required`.
    fn origin_ok(&self, headers: &HeaderMap, required: bool) -> bool {
        match headers.get(header::ORIGIN) {
            None => !required,
            Some(o) => {
                self.own_origin.as_ref() == Some(o)
                    || match &self.origins {
                        Origins::Local => is_local(o),
                        Origins::List(l) => l.iter().any(|a| a.as_bytes().eq_ignore_ascii_case(o.as_bytes())),
                    }
            }
        }
    }
}

/// `scheme://host[:port]` of a URL.
fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty()).then(|| format!("{}://{}", scheme.to_ascii_lowercase(), host.to_ascii_lowercase()))
}

/// An open gate's 421. Fixed text: the Host it refused isn't echoed.
const OPEN_MISDIRECTED: &str = "this rolld runs without ROLL_ADMIN_TOKEN, so it answers only requests to localhost, 127.0.0.1, [::1] or a name under .localhost. To reach it by another name (a proxy, tailscale serve, ssh -R), set ROLL_DASHBOARD_ORIGIN to the URL you open it at, or set ROLL_ADMIN_TOKEN";

/// What the routes of a product answer that this node doesn't run.
pub fn product_off(product: &str) -> Response {
    (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({ "error": format!("roll {product} is off on this node (ROLL_PRODUCTS)"), "product": product }))).into_response()
}

fn error(status: StatusCode, msg: &str, code: &str) -> Response {
    (status, axum::Json(serde_json::json!({ "error": msg, "code": code }))).into_response()
}

fn unauthorized() -> Response {
    let body = serde_json::json!({ "error": "this API needs a token: Authorization: Bearer <ROLL_ADMIN_TOKEN>", "code": "unauthorized" });
    let mut res = (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
    res.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer realm=\"roll\""));
    res
}

/// The browser origins the control-plane APIs answer (`ROLL_DASHBOARD_ORIGIN`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origins {
    /// Any port on localhost, 127.0.0.1 or [::1]: a daemon on loopback, for the local dashboard.
    Local,
    List(Vec<HeaderValue>),
}

impl Origins {
    /// Comma-separated origins (`https://roll.sh,https://staging.roll.sh`), written as a URL may
    /// be (`https://roll.sh/`, `https://roll.sh:443`): kept as a browser sends them.
    pub fn parse(list: &str) -> Result<Self, String> {
        let mut out = Vec::new();
        for o in list.split(',').map(str::trim).filter(|o| !o.is_empty()) {
            let o = o.trim_end_matches('/').to_ascii_lowercase();
            let Some((scheme, host)) = o.split_once("://") else { return Err(format!("{o} isn't an origin (scheme://host[:port])")) };
            if !matches!(scheme, "http" | "https") || host.is_empty() || host.contains(['/', '?', '#', '@', '*']) {
                return Err(format!("{o} isn't an origin (scheme://host[:port])"));
            }
            let default = if scheme == "https" { ":443" } else { ":80" };
            let o = format!("{scheme}://{}", host.strip_suffix(default).unwrap_or(host));
            out.push(HeaderValue::from_str(&o).map_err(|_| format!("{o} isn't an origin"))?);
        }
        Ok(Origins::List(out))
    }
}

/// Whether a request to an open gate names a host it answers: a loopback name (`*.localhost`
/// too: browsers resolve those to loopback themselves, so a page can't rebind one), or the API's
/// own or a dashboard origin's host. A browser always sends `Host`; a request with none (roll's
/// own, in process) isn't a page's.
///
/// Not a name under a domain this listener serves others' pages on (previews): a page there
/// whose preview is gone reaches the API with its own Host, and its same-origin reads send no
/// `Origin` for [`open_origin_ok`] to refuse.
fn open_host_ok(gate: &Gate, headers: &HeaderMap, authority: Option<&str>) -> bool {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).or(authority);
    let Some(host) = host else { return true };
    let host = host.to_ascii_lowercase();
    let named = |o: &HeaderValue| o.to_str().ok().and_then(|o| o.split_once("://")).is_some_and(|(_, h)| h == host);
    HeaderValue::from_str(&format!("http://{host}")).is_ok_and(|o| is_local(&o))
        || (localhost_name(&host) && !gate.hosted.get().is_some_and(|d| d.iter().any(|d| under(&host, d))))
        || gate.own_origin.as_ref().is_some_and(named)
        || matches!(&gate.origins, Origins::List(list) if list.iter().any(named))
}

/// `name.localhost[:port]` (RFC 6761: never in DNS): labels of letters, digits and `-`.
fn localhost_name(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        Some(_) => return false,
        None => host,
    };
    name.strip_suffix(".localhost").is_some_and(|labels| labels.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')))
}

/// Whether `host[:port]` is `domain` or a name under it.
fn under(host: &str, domain: &str) -> bool {
    let name = host.rsplit_once(':').map_or(host, |(n, _)| n);
    name == domain || name.strip_suffix(domain).is_some_and(|rest| rest.ends_with('.'))
}

/// Whether a request to an open gate may come from where its `Origin` says: a local page, the
/// API's own or a dashboard's (or no `Origin`: a navigation, an image, or not a browser). Every
/// method, a WebSocket upgrade's GET included: CORS never guards a socket, so a page elsewhere
/// could otherwise open a shell or a tunnel on a loopback name.
fn open_origin_ok(gate: &Gate, headers: &HeaderMap) -> bool {
    let Some(o) = headers.get(header::ORIGIN) else { return true };
    is_local(o) || gate.own_origin.as_ref() == Some(o) || matches!(&gate.origins, Origins::List(list) if list.contains(o))
}

fn is_local(origin: &HeaderValue) -> bool {
    let Ok(o) = origin.to_str() else { return false };
    let Some(rest) = o.strip_prefix("http://").or_else(|| o.strip_prefix("https://")) else { return false };
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|host| match rest.strip_prefix(host) {
        Some("") => true,
        Some(port) => port.strip_prefix(':').is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    })
}

/// Response headers the dashboard may read besides the CORS-safelisted ones (with credentials
/// allowed, `*` isn't an option). `x-roll-seq` is read-your-writes across regions: a browser client
/// sends it back as `x-roll-min-seq` (a request header, allowed as every one is); `x-roll-region`
/// tells it a read region's answer from the home's (only the home's moves a kept `seq` back).
const EXPOSED: [&str; 12] = ["location", "retry-after", "www-authenticate", "content-disposition", "etag", "last-modified", "x-roll-changeset", "x-roll-next-after", "mcp-session-id", "x-request-id", "x-roll-seq", "x-roll-region"];

/// One CORS policy for every control-plane API: these origins, any method and request header,
/// with credentials (the session cookie, docs/accounts.md).
pub fn cors(origins: &Origins) -> CorsLayer {
    let allow = match origins {
        Origins::Local => AllowOrigin::predicate(|o, _| is_local(o)),
        Origins::List(list) => AllowOrigin::list(list.clone()),
    };
    CorsLayer::new()
        .allow_origin(allow)
        .allow_credentials(true)
        .allow_methods([Method::GET, Method::HEAD, Method::POST, Method::PUT, Method::PATCH, Method::DELETE])
        .allow_headers(AllowHeaders::mirror_request())
        .expose_headers(ExposeHeaders::list(EXPOSED.map(axum::http::HeaderName::from_static)))
        .max_age(Duration::from_secs(3600))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The account a storage request names, as the gate decides by it and storage acts in it (both
    /// call this): the header, else the query, else the default; anything ambiguous is refused.
    #[test]
    fn a_storage_account_is_named_once_or_refused() {
        let named = |h: &[&[u8]], q: Option<&str>| {
            let mut headers = axum::http::HeaderMap::new();
            for v in h {
                headers.append(ACCOUNT_HEADER, axum::http::HeaderValue::from_bytes(v).unwrap());
            }
            account_named(&headers, q)
        };
        let ok = |a: &str| -> Result<Option<String>, String> { Ok(Some(a.to_string())) };
        assert_eq!(named(&[], None), Ok(None));
        assert_eq!(named(&[], Some("prefix=a")), Ok(None));
        assert_eq!(named(&[b" 111 "], None), ok("111"));
        assert_eq!(named(&[], Some("account=+222+")), ok("222"));
        assert_eq!(named(&[b"111"], Some("account=111")), ok("111"));
        // Each of these was a way to be decided in one account and act in another.
        for (h, q) in [
            (&[&b""[..]][..], Some("account=222")),
            (&[&b"  "[..]][..], None),
            (&[&b"111"[..], &b"222"[..]][..], None),
            (&[&b"111"[..], &b""[..]][..], None),
            (&[&b"\xff"[..]][..], Some("account=222")),
            (&[][..], Some("account=")),
            (&[][..], Some("account=111&account=222")),
            (&[][..], Some("account=&account=222")),
            (&[&b"111"[..]][..], Some("account=222")),
        ] {
            assert!(named(h, q).is_err(), "{h:?} {q:?}");
        }
    }

    /// A signed hop's acting slot names a grant or a person roll acts for (`person:usr_…`: a
    /// press in chat sent on to a service's owner): the owner's gate takes each as what it is.
    #[test]
    fn a_hop_names_a_person_apart_from_a_grant() {
        let ada = ActAsPerson("usr_ada".into());
        assert_eq!(ada.hop(), "person:usr_ada");
        assert_eq!(ActAsPerson::from_hop(&ada.hop()).map(|p| p.0.to_string()).as_deref(), Some("usr_ada"));
        // A grant's id is the grant's; nobody is nobody (looked up as a grant, it isn't one).
        assert!(ActAsPerson::from_hop("tok_0123456789abcdef").is_none());
        assert!(ActAsPerson::from_hop("person:").is_none());
    }

    /// An open gate answers only loopback names (a rebound name is refused) and takes writes only from
    /// local pages; the loopback default can't be met by a look-alike origin, and the token never prints.
    #[test]
    fn an_open_gate_answers_local_pages_only_and_its_token_never_prints() {
        {
            // An open gate answers only loopback names (a rebound name is refused), and takes writes
            // only from local pages.
            struct NoSessions;
            impl Sessions for NoSessions {
                fn cookie(&self) -> &str {
                    "roll_session"
                }
                fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<Session>, String>> {
                    Box::pin(async { Ok(None) })
                }
            }
            let gate = Gate::new(None, Vec::new());
            gate.set_hosted(vec!["preview.localhost.".into()]);
            let host = |h: &'static str| {
                let mut m = HeaderMap::new();
                m.insert(header::HOST, HeaderValue::from_static(h));
                m
            };
            for (h, ok) in [
                ("127.0.0.1:7070", true),
                ("localhost", true),
                ("[::1]:7070", true),
                ("LOCALHOST:7070", true),
                ("attacker.example:7070", false),
                ("localhost.attacker.example", false),
                ("127.0.0.1.nip.io:7070", false),
                // Browsers resolve `*.localhost` to loopback themselves: no page can rebind one.
                ("api.localhost:7070", true),
                ("a.b.localhost", true),
                ("localhost.attacker.example.localhost.evil", false),
                ("evil.localhost:7070.attacker.example", false),
                ("evil.localhost@attacker.example", false),
                (".localhost", false),
                // Others' pages (previews) are under the preview domain: never a loopback name.
                ("chg-abc.preview.localhost:7070", false),
                ("preview.localhost", false),
                ("evil-preview.localhost", true),
            ] {
                assert_eq!(open_host_ok(&gate, &host(h), None), ok, "{h}");
            }
            // A name the operator opens it at (a proxy, tailscale serve), listed as a URL may be.
            let named = Gate::with_sessions(None, Vec::new(), Arc::new(NoSessions), Origins::parse("https://roll.example.test/, http://box.example.test:80").unwrap(), "http://127.0.0.1:7070");
            assert!(open_host_ok(&named, &host("roll.example.test"), None) && open_host_ok(&named, &host("box.example.test"), None));
            assert!(!open_host_ok(&named, &host("roll.example.test:8443"), None));
            assert!(open_host_ok(&gate, &HeaderMap::new(), None), "no Host: not a page's");
            assert!(!open_host_ok(&gate, &HeaderMap::new(), Some("attacker.example")), "HTTP/2's authority counts");
            // A page elsewhere is refused whatever it sends, a WebSocket upgrade (a GET) included.
            let mut from = host("127.0.0.1:7070");
            from.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
            from.insert(header::ORIGIN, HeaderValue::from_static("http://attacker.example"));
            assert!(!open_origin_ok(&gate, &from));
            from.insert(header::ORIGIN, HeaderValue::from_static("http://localhost:3000"));
            assert!(open_origin_ok(&gate, &from));
            // A `*.localhost` page is any local server's (a preview's too): never a local origin.
            for o in ["http://chg-abc.preview.localhost:7070", "http://api.localhost:7070"] {
                from.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
                assert!(!open_origin_ok(&gate, &from), "{o}");
            }
            assert!(open_origin_ok(&gate, &host("127.0.0.1:7070")), "no Origin: a navigation, or not a browser");
        }
        {
            // The loopback default can't be met by a look-alike host, and the token never prints.
            for (origin, ok) in [
                ("http://localhost:3000", true),
                ("http://127.0.0.1", true),
                ("http://[::1]:5173", true),
                ("http://localhost.evil.example", false),
                ("http://localhost:3000.evil.example", false),
                ("http://127.0.0.1@evil.example", false),
            ] {
                assert_eq!(is_local(&HeaderValue::from_static(origin)), ok, "{origin}");
            }
            assert!(Origins::parse("https://roll.sh/path").is_err() && Origins::parse("*").is_err());
            assert!(AdminToken::new("short").is_err());
            let t = AdminToken::new("0123456789abcdef0123456789abcdef").unwrap();
            assert!(t.matches("0123456789abcdef0123456789abcdef") && !t.matches("0123456789abcdef0123456789abcdeX"));
            assert!(!format!("{t:?}").contains("0123"));
        }
        {
            let mut h = HeaderMap::new();
            h.append(header::COOKIE, HeaderValue::from_static("a=1; roll_session=tok; b=2"));
            assert_eq!(cookie(&h, "roll_session"), Some("tok"));
            assert_eq!(cookie(&h, "roll"), None);
            assert_eq!(origin_of("https://API.roll.sh/v1"), Some("https://api.roll.sh".into()));
            assert_ne!(csrf_token("a"), csrf_token("b"));
        }
    }

}
