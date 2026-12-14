//! What packages learns from outside (docs/packages/README.md, "What it is"): who an owner is,
//! who a caller is and what a repo is come through these traits, which rolld implements over roll
//! code and roll-access. packages knows no roll code type.

use async_trait::async_trait;
use serde::Serialize;

/// What a caller may do to an owner's packages (`Code::repo_permission`, `Code::manages` deciding
/// `Admin`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Perm {
    None,
    Read,
    Write,
    Admin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerInfo {
    /// `own_…`
    pub id: String,
    pub name: String,
    /// `user` or `org`.
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoInfo {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    /// `<owner>/<repo>`.
    pub full_name: String,
    pub public: bool,
}

/// Who a request is, as packages decides with it.
#[derive(Clone, Debug)]
pub enum Subject {
    /// The operator (its token, an admin's session, or an open daemon).
    Operator,
    /// A signed-in person: their session, or their own roll token.
    Person(roll_auth::SignedIn),
    /// A roll code owner token (`rlc_…`): the owner's id and name, and the token's name
    /// (`agent:<name>` for an agent's).
    OwnerToken { owner_id: String, owner: String, token: String },
    /// roll apps for a service: pulling (`apps:<svc_…>`), or pushing the image `roll deploy
    /// --local-image` sends to the service's own package (`apps-push:<svc_…>`, `push`).
    App { service: String, push: bool },
    Anonymous,
}

/// Who pushed or tagged (`Identity` in the contract).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Identity {
    pub kind: String,
    pub name: String,
}

impl Identity {
    pub fn roll() -> Identity {
        Identity { kind: "roll".into(), name: "roll".into() }
    }
}

/// A caller: who, the grant that narrows it (a roll token), and its credential handle, which a
/// registry token stores and every request re-resolves (README, "Auth", step 5).
#[derive(Clone, Debug)]
pub struct Caller {
    pub subject: Subject,
    pub grant: Option<roll_auth::Grant>,
    /// `grant:<tok_…>`, `code:<own_…>:<hash>`, `admin:<hex>`, `apps:<svc_…>`, `apps-push:<svc_…>[:<actor>]`; `None`: nobody's
    /// (anonymous) or a session (sessions never mint registry tokens).
    pub handle: Option<String>,
    /// roll's own pulls (roll apps'): not egress.
    pub internal: bool,
}

impl Caller {
    pub fn anonymous() -> Caller {
        Caller { subject: Subject::Anonymous, grant: None, handle: None, internal: false }
    }

    pub fn operator(handle: Option<String>) -> Caller {
        Caller { subject: Subject::Operator, grant: None, handle, internal: false }
    }

    pub fn is_anonymous(&self) -> bool {
        matches!(self.subject, Subject::Anonymous) && self.grant.is_none()
    }

    /// Who this is in what people see.
    pub fn identity(&self) -> Identity {
        let id = |kind: &str, name: &str| Identity { kind: kind.into(), name: name.into() };
        match (&self.subject, &self.grant) {
            (Subject::Person(p), _) => id("person", &p.handle),
            (_, Some(g)) => id("token", &g.name),
            (Subject::Operator, None) => id("admin", "admin"),
            (Subject::OwnerToken { token, owner, .. }, None) => match token.strip_prefix("agent:") {
                Some(a) => id("agent", a.trim()),
                None => id("person", owner),
            },
            // A push login names the service and who asked apps for it (its handle,
            // `apps-push:<svc>:<actor>`); roll's own pulls are roll's.
            (Subject::App { service, push: true }, None) => match self.handle.as_deref().and_then(|h| h.strip_prefix(&format!("apps-push:{service}:"))) {
                Some(actor) => id("roll", &format!("apps-push:{service} ({actor})")),
                None => id("roll", &format!("apps-push:{service}")),
            },
            (Subject::App { .. }, None) => Identity::roll(),
            (Subject::Anonymous, None) => id("anonymous", "anonymous"),
        }
    }
}

/// Owners, repos and permissions (roll code, through rolld).
#[async_trait]
pub trait Owners: Send + Sync {
    fn owner(&self, name: &str) -> Result<Option<OwnerInfo>, String>;
    fn owner_by_id(&self, id: &str) -> Result<Option<OwnerInfo>, String>;
    /// An old name's owner's current name (a rename), if any.
    fn moved(&self, name: &str) -> Result<Option<String>, String>;
    /// What `who` may do to `owner_id`'s packages now. Never cached.
    async fn permission(&self, who: &Subject, owner_id: &str) -> Result<Perm, String>;
    fn repo(&self, owner_id: &str, name: &str) -> Result<Option<RepoInfo>, String>;
    fn repo_by_id(&self, id: &str) -> Result<Option<RepoInfo>, String>;
    /// The owner's billing account (`org_…`, `usr_…`); `None`: roll's own (nothing recorded).
    fn account(&self, owner_id: &str) -> Result<Option<String>, String>;
}

/// Credentials (roll code's tokens, the operator's, roll-access's grants, roll apps' trust rule).
#[async_trait]
pub trait Credentials: Send + Sync {
    /// A password or bearer that isn't a grant's (an owner token, the operator's), or none: who it
    /// is now. `Ok(None)`: it's nobody's (401). With none on an open daemon, the operator.
    async fn authenticate(&self, secret: Option<&str>) -> Result<Option<Caller>, String>;
    /// A credential handle as it is now (a grant as the gate would build it for a request now;
    /// an owner token that still exists; the operator token configured now; roll apps' trust).
    /// `Ok(None)`: it no longer works.
    async fn resolve(&self, handle: &str) -> Result<Option<Caller>, String>;
}

/// What packages charges through (roll billing; a fake in tests).
#[async_trait]
pub trait Meter: Send + Sync {
    /// `Err(why)`: the account's spend cap is reached.
    fn check_spend(&self, account: &str) -> Result<(), String>;
    async fn record(&self, items: &[roll_billing::Usage]) -> Result<(), String>;
}

#[async_trait]
impl Meter for roll_billing::Billing {
    fn check_spend(&self, account: &str) -> Result<(), String> {
        roll_billing::Billing::check_spend(self, account).map_err(|e| e.to_string())
    }

    async fn record(&self, items: &[roll_billing::Usage]) -> Result<(), String> {
        roll_billing::Billing::record(self, items).await.map_err(|e| e.to_string())
    }
}
