//! Fakes of what rolld provides, for tests (here and in other crates').

use crate::owners::{Caller, Credentials, Meter, OwnerInfo, Owners, Perm, RepoInfo, Subject};
use async_trait::async_trait;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};

/// Owners, repos and who may do what, in memory.
#[derive(Default)]
pub struct FakeOwners(Mutex<OwnersState>);

#[derive(Default)]
struct OwnersState {
    owners: Vec<OwnerInfo>,
    moved: HashMap<String, String>,
    repos: Vec<RepoInfo>,
    perms: HashMap<(String, String), Perm>,
    accounts: HashMap<String, String>,
    next: u32,
}

/// The key a subject's permissions are stored under.
pub fn subject_key(s: &Subject) -> String {
    match s {
        Subject::Operator => "operator".into(),
        Subject::Person(p) => format!("person:{}", p.handle),
        Subject::OwnerToken { owner_id, token, .. } => format!("token:{owner_id}:{token}"),
        Subject::App { service, push: false } => format!("app:{service}"),
        Subject::App { service, push: true } => format!("app-push:{service}"),
        Subject::Anonymous => "anonymous".into(),
    }
}

impl FakeOwners {
    pub fn new() -> FakeOwners {
        FakeOwners::default()
    }

    /// A new owner (`user` or `org`): its id.
    pub fn add_owner(&self, name: &str, kind: &str) -> String {
        let mut s = self.0.lock();
        s.next += 1;
        let id = format!("own_{:04}", s.next);
        s.owners.push(OwnerInfo { id: id.clone(), name: name.into(), kind: kind.into() });
        id
    }

    pub fn rename(&self, old: &str, new: &str) {
        let mut s = self.0.lock();
        if let Some(o) = s.owners.iter_mut().find(|o| o.name == old) {
            o.name = new.into();
        }
        s.moved.insert(old.into(), new.into());
    }

    pub fn add_repo(&self, owner_id: &str, name: &str, public: bool) -> String {
        let mut s = self.0.lock();
        s.next += 1;
        let id = format!("repo_{:04}", s.next);
        let owner = s.owners.iter().find(|o| o.id == owner_id).map(|o| o.name.clone()).unwrap_or_default();
        s.repos.push(RepoInfo { id: id.clone(), owner_id: owner_id.into(), name: name.into(), full_name: format!("{owner}/{name}"), public });
        id
    }

    pub fn set_repo_public(&self, repo_id: &str, public: bool) {
        if let Some(r) = self.0.lock().repos.iter_mut().find(|r| r.id == repo_id) {
            r.public = public;
        }
    }

    /// `who` ([`subject_key`]) may do `perm` to `owner_id`'s packages.
    pub fn allow(&self, who: &str, owner_id: &str, perm: Perm) {
        self.0.lock().perms.insert((who.into(), owner_id.into()), perm);
    }

    pub fn set_account(&self, owner_id: &str, account: &str) {
        self.0.lock().accounts.insert(owner_id.into(), account.into());
    }
}

#[async_trait]
impl Owners for FakeOwners {
    fn owner(&self, name: &str) -> Result<Option<OwnerInfo>, String> {
        Ok(self.0.lock().owners.iter().find(|o| o.name == name).cloned())
    }
    fn owner_by_id(&self, id: &str) -> Result<Option<OwnerInfo>, String> {
        Ok(self.0.lock().owners.iter().find(|o| o.id == id).cloned())
    }
    fn moved(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self.0.lock().moved.get(name).cloned())
    }
    async fn permission(&self, who: &Subject, owner_id: &str) -> Result<Perm, String> {
        let s = self.0.lock();
        if let Some(p) = s.perms.get(&(subject_key(who), owner_id.to_string())) {
            return Ok(*p);
        }
        Ok(match who {
            Subject::Operator => Perm::Admin,
            Subject::OwnerToken { owner_id: own, token, .. } if own == owner_id => {
                if token.starts_with("agent:") {
                    Perm::Write
                } else {
                    Perm::Admin
                }
            }
            _ => Perm::None,
        })
    }
    fn repo(&self, owner_id: &str, name: &str) -> Result<Option<RepoInfo>, String> {
        Ok(self.0.lock().repos.iter().find(|r| r.owner_id == owner_id && r.name == name).cloned())
    }
    fn repo_by_id(&self, id: &str) -> Result<Option<RepoInfo>, String> {
        Ok(self.0.lock().repos.iter().find(|r| r.id == id).cloned())
    }
    fn account(&self, owner_id: &str) -> Result<Option<String>, String> {
        Ok(self.0.lock().accounts.get(owner_id).cloned())
    }
}

/// Secrets and handles, in memory. `open`: no credential is the operator (an open daemon).
#[derive(Default)]
pub struct FakeCredentials(Mutex<CredState>);

#[derive(Default)]
struct CredState {
    secrets: HashMap<String, String>,
    handles: HashMap<String, Caller>,
    open: bool,
    calls: usize,
}

impl FakeCredentials {
    pub fn new() -> FakeCredentials {
        FakeCredentials::default()
    }

    pub fn open(&self, open: bool) {
        self.0.lock().open = open;
    }

    /// `secret` authenticates as `caller` (its `handle` set).
    pub fn add(&self, secret: &str, caller: Caller) {
        let handle = caller.handle.clone().expect("a fake credential needs a handle");
        let mut s = self.0.lock();
        s.secrets.insert(secret.into(), handle.clone());
        s.handles.insert(handle, caller);
    }

    /// The credential stops working, and every registry token minted from it with it.
    pub fn revoke(&self, secret: &str) {
        let mut s = self.0.lock();
        if let Some(h) = s.secrets.remove(secret) {
            s.handles.remove(&h);
        }
    }

    /// A handle resolves as `caller` (roll apps' `apps:<svc>`).
    pub fn add_handle(&self, handle: &str, caller: Caller) {
        self.0.lock().handles.insert(handle.into(), caller);
    }

    /// How many times a credential was looked up (nothing is cached).
    pub fn calls(&self) -> usize {
        self.0.lock().calls
    }
}

#[async_trait]
impl Credentials for FakeCredentials {
    async fn authenticate(&self, secret: Option<&str>) -> Result<Option<Caller>, String> {
        let mut s = self.0.lock();
        s.calls += 1;
        match secret {
            None if s.open => Ok(Some(Caller::operator(Some("admin:open".into())))),
            None => Ok(None),
            Some(x) => Ok(s.secrets.get(x).and_then(|h| s.handles.get(h)).cloned()),
        }
    }

    async fn resolve(&self, handle: &str) -> Result<Option<Caller>, String> {
        let mut s = self.0.lock();
        s.calls += 1;
        if handle == "admin:open" && s.open {
            return Ok(Some(Caller::operator(Some("admin:open".into()))));
        }
        Ok(s.handles.get(handle).cloned())
    }
}

/// Usage recorded, and accounts whose spend cap is reached.
#[derive(Default)]
pub struct FakeMeter {
    pub recorded: Mutex<Vec<roll_billing::Usage>>,
    pub capped: Mutex<HashSet<String>>,
}

#[async_trait]
impl Meter for FakeMeter {
    fn check_spend(&self, account: &str) -> Result<(), String> {
        if self.capped.lock().contains(account) { Err("spend cap reached".into()) } else { Ok(()) }
    }

    async fn record(&self, items: &[roll_billing::Usage]) -> Result<(), String> {
        let mut r = self.recorded.lock();
        for i in items {
            if !r.iter().any(|x| x.key == i.key) {
                r.push(i.clone());
            }
        }
        Ok(())
    }
}
