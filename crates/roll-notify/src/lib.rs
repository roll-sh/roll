//! Notifications (docs/notifications.md): what goes wrong anywhere on roll, told where a person
//! or an org chose.
//!
//! - **Accounts** are billing's: `org_…`, or `usr_…` for a person's own things.
//! - **Problems** come from the products, each under a key of its own ([`Notify::sync`]: what's
//!   wrong now, of one source). One that wasn't there opens and is told once; one that's gone
//!   closes, and whoever was told hears that it's over. Saying the same again tells nobody.
//! - **Places** are where an account's go: email to its people, a chat's or an on-call service's
//!   address or key, or a signed webhook. Each follows the usual topics, all, or some.
//! - **Email** goes to people of the account as they are now, at their own account's address, never
//!   to an address somebody names. It's on from the start, and each person can stop their own.
//!
//! One node sends (the cluster's singleton `notify`): each delivery is claimed in a write, tried
//! at once, then after 30 s, 2 min, 10 min, 30 min and 1 h.

pub mod api;
mod net;
mod seal;
pub mod send;
mod store;

pub use seal::Sealer;
pub use send::{Kind, OnCall, Severity};
pub use store::Delivery;

use async_trait::async_trait;
use code_sql::{Db, now_ms};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Internal(String),
    #[error("{0}")]
    Db(#[from] code_sql::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Something roll can tell about.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Topic {
    pub id: &'static str,
    pub group: &'static str,
    /// What happened, as a person reads it in a list.
    pub name: &'static str,
    #[serde(serialize_with = "severity")]
    pub severity: Severity,
    /// A place hears it unless somebody chose otherwise.
    pub usual: bool,
}

fn severity<S: serde::Serializer>(s: &Severity, to: S) -> Result<S::Ok, S::Error> {
    to.serialize_str(s.as_str())
}

pub static GATEWAY_SIGNED_OUT: Topic = Topic { id: "gateway.signed_out", group: "Model gateway", name: "An account needs a new sign-in", severity: Severity::Warning, usual: true };
pub static GATEWAY_REFUSED: Topic = Topic { id: "gateway.refused", group: "Model gateway", name: "An account keeps being refused", severity: Severity::Warning, usual: true };
pub static GATEWAY_NO_ACCOUNT: Topic = Topic { id: "gateway.no_account", group: "Model gateway", name: "No account is left for a provider", severity: Severity::Critical, usual: true };
/// (docs/orgs.md, "Names".)
pub static ORG_NAME_UNUSED: Topic = Topic { id: "org.name_unused", group: "Organisation", name: "Its name comes free, with nothing in it", severity: Severity::Warning, usual: true };

pub static TOPICS: [&Topic; 4] = [&GATEWAY_NO_ACCOUNT, &GATEWAY_SIGNED_OUT, &GATEWAY_REFUSED, &ORG_NAME_UNUSED];

/// What a place hears: `"usual"`, `"all"` or a list of topics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Follows {
    Usual,
    All,
    Some(Vec<String>),
}

impl Serialize for Follows {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Follows::Usual => s.serialize_str("usual"),
            Follows::All => s.serialize_str("all"),
            Follows::Some(l) => l.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Follows {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Follows, D::Error> {
        match Value::deserialize(d)? {
            Value::String(s) if s == "usual" => Ok(Follows::Usual),
            Value::String(s) if s == "all" => Ok(Follows::All),
            v => serde_json::from_value(v).map(Follows::Some).map_err(serde::de::Error::custom),
        }
    }
}

impl Follows {
    fn takes(&self, t: &Topic) -> bool {
        match self {
            Follows::Usual => t.usual,
            Follows::All => true,
            Follows::Some(l) => l.iter().any(|x| x == t.id),
        }
    }

    fn of(v: &Value) -> Result<Follows> {
        let no = || Error::BadRequest(format!("follows is \"usual\", \"all\" or some of {}", TOPICS.map(|t| t.id).join(", ")));
        let f: Follows = serde_json::from_value(v.clone()).map_err(|_| no())?;
        match &f {
            Follows::Some(l) if l.is_empty() || l.len() > TOPICS.len() || l.iter().any(|x| !TOPICS.iter().any(|t| t.id == x)) => Err(no()),
            _ => Ok(f),
        }
    }
}

/// Which of an account's people an email place mails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EmailTo {
    /// Whoever it's about; the owners and admins when that's nobody, or when it stops everybody.
    Involved,
    Admins,
    Members,
}

impl EmailTo {
    pub fn as_str(self) -> &'static str {
        match self {
            EmailTo::Involved => "involved",
            EmailTo::Admins => "admins",
            EmailTo::Members => "members",
        }
    }

    pub fn parse(s: &str) -> Option<EmailTo> {
        [EmailTo::Involved, EmailTo::Admins, EmailTo::Members].into_iter().find(|t| t.as_str() == s)
    }

    fn of(v: &Value) -> Result<EmailTo> {
        v.as_str().and_then(EmailTo::parse).ok_or_else(|| Error::BadRequest("to is involved, admins or members".into()))
    }
}

/// Where an account's notifications go. Its address and key are never given back.
#[derive(Clone, Debug, Serialize)]
pub struct Place {
    pub id: String,
    #[serde(skip)]
    pub account: String,
    pub kind: String,
    /// What its people call it: "#ops". Empty without one.
    pub name: String,
    /// Its address's host; empty for email.
    pub host: String,
    pub follows: Follows,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<EmailTo>,
    pub created_at: i64,
}

/// What a product says is wrong.
#[derive(Clone, Debug)]
pub struct Notice {
    pub topic: &'static Topic,
    /// Which one it is, the same for as long as it's wrong.
    pub key: String,
    pub title: String,
    /// Read in channels too: nobody's address in it, and nothing a provider answered.
    pub text: String,
    /// Only for the people it's about, in their email.
    pub detail: Option<String>,
    /// The dashboard's page where it's dealt with: `/dashboard/…`.
    pub path: String,
    /// Whom it's about (`usr_…`).
    pub people: Vec<String>,
    /// The owners and admins hear it beside them.
    pub admins: bool,
    /// How long it has to last before anybody hears of it.
    pub wait_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Problem {
    pub id: String,
    #[serde(skip)]
    pub account: String,
    pub topic: String,
    #[serde(serialize_with = "severity")]
    pub severity: Severity,
    pub title: String,
    pub text: String,
    #[serde(skip)]
    pub detail: Option<String>,
    pub path: String,
    #[serde(skip)]
    pub people: Vec<String>,
    #[serde(skip)]
    pub admins: bool,
    pub opened_at: i64,
    pub closed_at: Option<i64>,
}

/// Somebody of an account who can sign in now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub user: String,
    /// An owner or an admin; a person of their own account.
    pub admin: bool,
}

/// An account somebody is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mine {
    pub account: String,
    /// The org's name; none for a person's own account.
    pub org: Option<String>,
    pub admin: bool,
}

/// Who accounts are and how their people are mailed: rolld's.
#[async_trait]
pub trait People: Send + Sync {
    /// The person's own account and the orgs they're in.
    fn accounts_of(&self, user: &str) -> Result<Vec<Mine>, String>;
    fn org_id(&self, org: &str) -> Result<Option<String>, String>;
    /// The account's people as they are now.
    fn of(&self, account: &str) -> Result<Vec<Person>, String>;
    /// Whether mail goes out here at all.
    fn mail_on(&self) -> bool;
    /// Mail a person at their own account's address.
    async fn mail(&self, user: &str, subject: &str, text: &str, unsubscribe: Option<&str>) -> Result<(), String>;
}

/// The cluster's singleton.
#[async_trait]
pub trait Leader: Send + Sync {
    async fn singleton(&self, name: &str) -> bool;
}

/// One node on its own.
pub struct Alone;

#[async_trait]
impl Leader for Alone {
    async fn singleton(&self, _: &str) -> bool {
        true
    }
}

pub struct Config {
    /// The dashboard: links go there.
    pub web_url: String,
    /// The API's public address, for one-click unsubscribe links (only when it's https, RFC 8058).
    pub api_url: Option<String>,
    pub on_call: OnCall,
    /// Local development and tests: private addresses and plain http.
    pub allow_private: bool,
}

const MAX_PLACES: usize = 20;
/// People one message is mailed to at most, the owners and admins first.
const MAX_PEOPLE: usize = 50;
/// After the first try: the waits before the next ones.
const RETRY_S: [i64; 5] = [30, 120, 600, 1800, 3600];
/// How long a pass holds what it's sending.
const HOLD_MS: i64 = 5 * 60_000;
const KEEP_MS: i64 = 30 * 86_400_000;
const UNSUBSCRIBE_DAYS: i64 = 90;

pub struct Notify {
    db: Db,
    cfg: Config,
    people: Arc<dyn People>,
    leader: Arc<dyn Leader>,
    sealer: Sealer,
    client: reqwest::Client,
    wake: tokio::sync::Notify,
}

pub(crate) fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", hex::encode(roll_crypto::random_array::<12>()))
}

fn first_upper(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// A mailer's error without any address in it: a place's log is read by the whole org.
fn without_addresses(s: &str) -> String {
    s.split(' ').map(|w| if w.contains('@') { "<address>" } else { w }).collect::<Vec<_>>().join(" ")
}

impl Notify {
    pub fn open(db: Db, cfg: Config, sealer: Sealer, people: Arc<dyn People>, leader: Arc<dyn Leader>) -> Result<Arc<Notify>> {
        db.ensure_schema(store::SCHEMA)?;
        let client = net::client(cfg.allow_private);
        Ok(Arc::new(Notify { db, cfg, people, leader, sealer, client, wake: tokio::sync::Notify::new() }))
    }

    /// What's wrong now with one source of an account's (every problem whose key starts with
    /// `source`): what's new is told, what's gone is over, and the rest is left as it is.
    pub fn sync(&self, account: &str, source: &str, now_wrong: &[Notice]) -> Result<()> {
        debug_assert!(now_wrong.iter().all(|n| n.key.starts_with(source)));
        // Most of the time nothing changed: that's a read alone.
        let same = |open: &[(String, String)]| open.len() == now_wrong.len() && now_wrong.iter().all(|n| open.iter().any(|(_, k)| *k == n.key));
        if same(&self.db.read(|c| store::open_keys(c, account, source))?) {
            return Ok(());
        }
        let (mail, now) = (self.people.mail_on(), now_ms());
        self.db.write(|c| -> Result<()> {
            store::ensure_account(c, account, mail, now)?;
            for (id, key) in store::open_keys(c, account, source)? {
                if !now_wrong.iter().any(|n| n.key == key) {
                    store::close(c, &id, now)?;
                }
            }
            for n in now_wrong {
                store::open(c, account, n, now)?;
            }
            Ok(())
        })?;
        self.wake.notify_one();
        Ok(())
    }

    /// What `source` said is wrong in `account` is over, and not because somebody solved it: nobody
    /// is told.
    pub fn forget(&self, account: &str, source: &str) -> Result<()> {
        let now = now_ms();
        self.db.write(|c| -> Result<()> {
            for (id, _) in store::open_keys(c, account, source)? {
                store::forget(c, &id, now)?;
            }
            Ok(())
        })
    }

    // ── settings ──

    /// An account's places, what's wrong now or was lately, and what there is to follow.
    pub fn view(&self, account: &str, person: Option<&str>) -> Result<Value> {
        let (mail, now) = (self.people.mail_on(), now_ms());
        if !self.db.read(|c| store::has_account(c, account))? {
            self.db.write(|c| store::ensure_account(c, account, mail, now))?;
        }
        let (places, problems, off) = self.db.read(|c| -> Result<_> {
            // Each with what it was sent last, so one that stopped working shows.
            let mut places = Vec::new();
            for p in store::places(c, account)? {
                let last = store::deliveries(c, &p.id, 1)?.pop();
                let mut v = serde_json::to_value(&p).expect("JSON");
                v["last"] = json!(last);
                places.push(v);
            }
            Ok((places, store::problems(c, account, 50)?, store::email_off(c, account)?))
        })?;
        Ok(json!({
            "account": account,
            "places": places,
            "problems": problems,
            "topics": TOPICS,
            "mail": mail,
            "my_email": person.map(|p| !off.iter().any(|o| o == p)),
        }))
    }

    /// What's wrong now that `person` could do something about, in their own account and their
    /// orgs': what an email to whoever it's about would say to them. The dashboard asks often.
    pub fn waiting(&self, person: &str) -> Result<Vec<Value>> {
        let mine = self.people.accounts_of(person).map_err(Error::Internal)?;
        let open = self.db.read(|c| -> Result<_> {
            let mut all = Vec::new();
            for m in &mine {
                all.extend(store::open_problems(c, &m.account)?.into_iter().map(|p| (m, p)));
            }
            Ok(all)
        })?;
        let mut out = Vec::new();
        for (m, p) in open {
            // An admin hears of what's about somebody only once that somebody is gone.
            let theirs = p.people.iter().any(|x| x == person) || (m.admin && (p.admins || !self.people.of(&m.account).map_err(Error::Internal)?.iter().any(|x| p.people.contains(&x.user))));
            if theirs {
                let mut v = serde_json::to_value(&p).expect("JSON");
                v["org"] = json!(m.org);
                v["account"] = json!(m.account);
                out.push(v);
            }
        }
        Ok(out)
    }

    /// A new place. A webhook's signing secret is in this answer alone.
    pub fn add(&self, account: &str, body: &Map<String, Value>) -> Result<Value> {
        only(body, &["kind", "name", "url", "key", "region", "follows", "to"])?;
        let text = |k: &str| body.get(k).and_then(Value::as_str).map(str::trim);
        let kind = text("kind").unwrap_or_default();
        let follows = body.get("follows").map_or(Ok(Follows::Usual), Follows::of)?;
        let mut p = Place { id: new_id("ntp"), account: account.into(), kind: kind.into(), name: body.get("name").map_or(Ok(String::new()), named)?, host: String::new(), follows, to: None, created_at: now_ms() };
        let (mut url, mut secret, mut shown) = (None, None, None);
        if kind == "email" {
            if ["url", "key", "region"].iter().any(|k| body.contains_key(*k)) {
                return Err(Error::BadRequest("email goes to the account's own people (to: involved, admins or members), not to an address".into()));
            }
            if !self.people.mail_on() {
                return Err(Error::BadRequest("roll sends no email here".into()));
            }
            p.to = Some(body.get("to").map_or(Ok(EmailTo::Involved), EmailTo::of)?);
        } else {
            let k = Kind::parse(kind).ok_or_else(|| Error::BadRequest(format!("kind is email, {}", Kind::ALL.map(Kind::as_str).join(", "))))?;
            if body.contains_key("to") {
                return Err(Error::BadRequest("to is an email place's".into()));
            }
            if k.by_key() {
                if body.contains_key("url") {
                    return Err(Error::BadRequest(format!("{kind} takes its key, not an address")));
                }
                let key = text("key").unwrap_or_default();
                if key.is_empty() || key.len() > 128 || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                    return Err(Error::BadRequest("that isn't a key: it has only letters, numbers, - and _".into()));
                }
                let at = self.cfg.on_call.url(k, text("region").unwrap_or("us")).ok_or_else(|| Error::BadRequest("region is us or eu".into()))?;
                p.host = url::Url::parse(at).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
                url = Some(at.to_string());
                secret = Some(key.to_string());
            } else {
                if body.contains_key("key") || body.contains_key("region") {
                    return Err(Error::BadRequest(format!("{kind} takes an address, not a key")));
                }
                let at = text("url").ok_or_else(|| Error::BadRequest("give its address (url)".into()))?;
                p.host = send::check_url(k, at, self.cfg.allow_private).map_err(Error::BadRequest)?;
                url = Some(at.to_string());
                if k == Kind::Webhook {
                    shown = Some(format!("whsec_{}", hex::encode(roll_crypto::random_array::<24>())));
                    secret.clone_from(&shown);
                }
            }
        }
        let url = url.map(|u| self.sealer.seal(&seal::url(&p.id), &u));
        let secret = secret.map(|s| self.sealer.seal(&seal::secret(&p.id), &s));
        let (mail, now) = (self.people.mail_on(), now_ms());
        self.db.write(|c| -> Result<()> {
            store::ensure_account(c, account, mail, now)?;
            if store::places(c, account)?.len() >= MAX_PLACES {
                return Err(Error::Conflict(format!("there are {MAX_PLACES} places already: remove one first")));
            }
            Ok(store::insert_place(c, &p, url.as_deref(), secret.as_deref())?)
        })?;
        let mut v = serde_json::to_value(&p).expect("JSON");
        if let Some(s) = shown {
            v["secret"] = json!(s);
        }
        Ok(v)
    }

    /// A place's name, what it follows and whom an email one mails. Another address is another place.
    pub fn change(&self, account: &str, id: &str, body: &Map<String, Value>) -> Result<Place> {
        only(body, &["name", "follows", "to"])?;
        let name = body.get("name").map(named).transpose()?;
        let follows = body.get("follows").map(Follows::of).transpose()?;
        let to = body.get("to").map(EmailTo::of).transpose()?;
        self.db.write(|c| {
            let mut p = store::place(c, account, id)?.ok_or_else(|| gone(id))?;
            if to.is_some() && p.kind != "email" {
                return Err(Error::BadRequest("to is an email place's".into()));
            }
            p.name = name.clone().unwrap_or(p.name);
            p.follows = follows.clone().unwrap_or(p.follows);
            p.to = to.or(p.to);
            store::change_place(c, &p)?;
            Ok(p)
        })
    }

    pub fn remove(&self, account: &str, id: &str) -> Result<()> {
        if self.db.write(|c| store::remove_place(c, account, id))? { Ok(()) } else { Err(gone(id)) }
    }

    pub fn deliveries(&self, account: &str, id: &str) -> Result<Vec<Delivery>> {
        self.db.read(|c| {
            store::place(c, account, id)?.ok_or_else(|| gone(id))?;
            Ok(store::deliveries(c, id, 50)?)
        })
    }

    /// Whether `person` gets any of the account's email.
    pub fn set_my_email(&self, account: &str, person: &str, on: bool) -> Result<()> {
        let now = now_ms();
        Ok(self.db.write(|c| store::set_email_off(c, account, person, !on, now))?)
    }

    /// Something said now, its outcome answered. An email one mails only whoever asks.
    pub async fn test(&self, account: &str, id: &str, person: Option<&str>) -> Result<Value> {
        let (p, url, secret) = self.db.read(|c| store::place_sealed(c, id))?.filter(|(p, _, _)| p.account == account).ok_or_else(|| gone(id))?;
        let (title, text) = ("A test from roll", "This is where roll tells you when something goes wrong.");
        let (code, error) = if p.kind == "email" {
            let Some(person) = person else { return Err(Error::BadRequest("a test email goes to whoever asks for it, and a token is nobody".into())) };
            (None, self.people.mail(person, &format!("[roll] {title}"), text, None).await.err().map(|e| without_addresses(&e)))
        } else {
            // Its own id, so an on-call service opens an incident and closes it again.
            let at = new_id("test");
            let link = format!("{}/dashboard", self.cfg.web_url);
            let say = |over| send::Message { id: &at, topic: "test", severity: Severity::Info, title, text, link: Some(&link), over, at: now_ms() };
            let first = self.post(&p, url.as_deref(), secret.as_deref(), &at, &say(false)).await;
            if first.1.is_none() && Kind::parse(&p.kind).is_some_and(Kind::by_key) {
                self.post(&p, url.as_deref(), secret.as_deref(), &at, &say(true)).await
            } else {
                first
            }
        };
        Ok(json!({ "ok": error.is_none(), "code": code, "error": error }))
    }

    // ── sending ──

    pub fn spawn(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut pruned = 0;
            loop {
                let Some(n) = me.upgrade() else { return };
                if n.leader.singleton("notify").await {
                    n.pass().await;
                    if now_ms() - pruned > 3_600_000 {
                        pruned = now_ms();
                        if let Err(e) = n.db.write(|c| store::prune(c, now_ms() - KEEP_MS)) {
                            tracing::warn!(error = %e, "notify: dropping old problems");
                        }
                    }
                }
                let _ = tokio::time::timeout(Duration::from_secs(5), n.wake.notified()).await;
            }
        });
        seal::spawn(self.db.clone(), self.sealer.clone());
    }

    /// Everything that's due, tried once.
    pub async fn pass(&self) {
        let due = match self.db.write(|c| store::claim(c, now_ms(), HOLD_MS, 100)) {
            Ok(d) => d,
            Err(e) => return tracing::warn!(error = %e, "notify: reading what's due"),
        };
        futures::stream::iter(due)
            .for_each_concurrent(8, |d| async move {
                let (code, error, again) = self.deliver(&d).await;
                let now = now_ms();
                let wait = usize::try_from(d.attempts).ok().and_then(|n| RETRY_S.get(n)).filter(|_| again);
                let (status, next) = match (&error, wait) {
                    (None, _) => ("delivered", now),
                    (Some(_), Some(s)) => ("pending", now + s * 1000),
                    (Some(_), None) => ("failed", now),
                };
                if let Err(e) = self.db.write(|c| store::tried(c, &d.id, status, next, code, error.as_deref(), now)) {
                    tracing::warn!(delivery = %d.id, error = %e, "notify: keeping what became of a delivery");
                }
            })
            .await;
    }

    /// One try: the status code, why it didn't work, and whether another try could.
    async fn deliver(&self, d: &store::Due) -> (Option<u16>, Option<String>, bool) {
        let read = self.db.read(|c| -> Result<_> { Ok((store::place_sealed(c, &d.place)?, store::problem(c, &d.problem)?)) });
        let ((place, url, secret), p) = match read {
            Ok((Some(place), Some(p))) => (place, p),
            Ok(_) => return (None, Some("it's gone".into()), false),
            Err(e) => {
                tracing::warn!(delivery = %d.id, error = %e, "notify: reading a delivery");
                return (None, Some("roll's database failed".into()), true);
            }
        };
        let title = if d.over { format!("Solved: {}", p.title) } else { p.title.clone() };
        let link = format!("{}{}", self.cfg.web_url, p.path);
        if place.kind == "email" {
            return self.email(&place, &p, &title, &link, d.over).await;
        }
        let text = if d.over { "This isn't a problem any more." } else { &p.text };
        let m = send::Message { id: &p.id, topic: &p.topic, severity: p.severity, title: &title, text, link: Some(&link), over: d.over, at: if d.over { p.closed_at.unwrap_or(p.opened_at) } else { p.opened_at } };
        let (code, error) = self.post(&place, url.as_deref(), secret.as_deref(), &d.id, &m).await;
        // An address that's gone or a key that's refused stays so.
        let again = !matches!(code, Some(400 | 401 | 403 | 404 | 410));
        (code, error, again)
    }

    async fn post(&self, p: &Place, url: Option<&str>, secret: Option<&str>, delivery: &str, m: &send::Message<'_>) -> send::Tried {
        let Some(kind) = Kind::parse(&p.kind) else { return (None, Some("this roll doesn't know this kind of place".into())) };
        let Some(url) = url.and_then(|u| self.sealer.open(&seal::url(&p.id), u)) else { return (None, Some("its address can't be read: add it again".into())) };
        let secret = match secret.map(|s| self.sealer.open(&seal::secret(&p.id), s)) {
            Some(None) => return (None, Some("its key can't be read: add it again".into())),
            s => s.flatten(),
        };
        send::send(&self.client, kind, &url, secret.as_deref().map(String::as_str), delivery, m).await
    }

    /// Each of the people it goes to now, once. One who got it counts: another try would mail
    /// them again.
    async fn email(&self, place: &Place, p: &Problem, title: &str, link: &str, over: bool) -> (Option<u16>, Option<String>, bool) {
        let (mut all, off) = match (self.people.of(&place.account), self.db.read(|c| store::email_off(c, &place.account))) {
            (Ok(a), Ok(o)) => (a, o),
            (Err(e), _) => return (None, Some(format!("reading who to mail: {e}")), true),
            (_, Err(e)) => return (None, Some(format!("reading who to mail: {e}")), true),
        };
        let about = |x: &Person| p.people.contains(&x.user);
        let nobody = !all.iter().any(about);
        let concerned = |x: &Person| about(x) || (x.admin && (p.admins || nobody));
        all.retain(|x| match place.to.unwrap_or(EmailTo::Involved) {
            EmailTo::Members => true,
            EmailTo::Admins => x.admin,
            EmailTo::Involved => concerned(x),
        });
        if all.is_empty() {
            return (None, Some("there's nobody to mail".into()), false);
        }
        all.retain(|x| !off.contains(&x.user));
        if all.is_empty() {
            return (None, Some("everybody it goes to turned their email off".into()), false);
        }
        all.sort_by_key(|x| !(about(x) || x.admin));
        all.truncate(MAX_PEOPLE);
        let subject = format!("[roll] {title}");
        let failed: Vec<String> = futures::stream::iter(all.clone())
            .map(|x: Person| {
                let stop = self.unsubscribe_url(&x.user, &place.account);
                let mut text = if over { "This isn't a problem any more.".to_string() } else { p.text.clone() };
                if let Some(d) = p.detail.as_deref().filter(|_| !over && about(&x)) {
                    text.push_str(&format!("\n\n{d}"));
                }
                text.push_str(&format!("\n\nOpen it in roll: {link}"));
                if let Some(l) = &stop {
                    text.push_str(&format!("\n\nStop these emails: {l}"));
                }
                let subject = &subject;
                async move { self.people.mail(&x.user, subject, &text, stop.as_deref()).await.err() }
            })
            .buffer_unordered(8)
            .filter_map(|e| async move { e })
            .collect()
            .await;
        match failed.first() {
            Some(e) if failed.len() == all.len() => (None, Some(without_addresses(e)), true),
            Some(e) => {
                tracing::warn!(place = %place.id, failed = failed.len(), of = all.len(), error = %without_addresses(e), "notify: some people weren't mailed");
                (None, None, false)
            }
            None => (None, None, false),
        }
    }

    // ── one-click unsubscribe (RFC 8058) ──

    fn unsubscribe_url(&self, person: &str, account: &str) -> Option<String> {
        let base = self.cfg.api_url.as_deref().filter(|u| u.starts_with("https://"))?;
        let until = now_ms() + UNSUBSCRIBE_DAYS * 86_400_000;
        let what = format!("{person}.{account}.{until}");
        Some(format!("{}/v1/notifications/unsubscribe?t={what}.{}", base.trim_end_matches('/'), self.sealer.sign(&what)))
    }

    /// Whose email of which account a link stops, when roll signed it and it's still good.
    fn unsubscribe_token(&self, t: &str) -> Option<(String, String)> {
        let (what, mac) = t.rsplit_once('.').filter(|_| t.len() <= 512)?;
        if !self.sealer.signed(what, mac) {
            return None;
        }
        let [person, account, until] = what.split('.').collect::<Vec<_>>()[..] else { return None };
        until.parse::<i64>().is_ok_and(|u| u >= now_ms()).then(|| (person.into(), account.into()))
    }

    fn unsubscribe(&self, t: &str) -> Result<()> {
        let (person, account) = self.unsubscribe_token(t).ok_or_else(|| Error::BadRequest("this link doesn't work any more".into()))?;
        self.set_my_email(&account, &person, false)
    }

    fn org(&self, org: &str) -> Result<String> {
        self.people.org_id(org).map_err(Error::Internal)?.ok_or_else(|| Error::NotFound(format!("no org {org}")))
    }
}

/// One line, as it's shown.
fn named(v: &Value) -> Result<String> {
    let n = v.as_str().map(str::trim).filter(|n| n.chars().count() <= 60 && !n.chars().any(char::is_control));
    n.map(str::to_string).ok_or_else(|| Error::BadRequest("name is one line of at most 60 characters".into()))
}

fn gone(id: &str) -> Error {
    Error::NotFound(format!("no place {id}"))
}

fn only(body: &Map<String, Value>, known: &[&str]) -> Result<()> {
    match body.keys().find(|k| !known.contains(&k.as_str())) {
        Some(k) => Err(Error::BadRequest(first_upper(&format!("{k} isn't something to set here")))),
        None => Ok(()),
    }
}
