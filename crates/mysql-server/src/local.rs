//! Users without a control plane, in memory: for a server of its own (the examples, tests, the comparison
//! with MySQL). `CREATE USER` works there too.

use crate::node::{Catalog, Known};
use async_trait::async_trait;
use budget::Who;
use futures::future::BoxFuture;
use mysql_engine::{Directory, LoginRecord, Managed, Verifier};
use mysql_proto::auth;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

pub struct LocalUsers {
    /// Those of every database, as if the API had made them.
    managed: Vec<(Managed, [u8; 32])>,
    /// Those made in SQL, by database.
    made: Mutex<HashMap<String, Vec<LoginRecord>>>,
}

impl LocalUsers {
    /// Name, password, and whether they only read.
    pub fn new<'a>(users: impl IntoIterator<Item = (&'a str, &'a str, bool)>) -> Arc<LocalUsers> {
        let managed = |(name, password, read_only): (&str, &str, bool)| (Managed { name: name.into(), read_only, created_ms: 1 }, auth::verifier(password));
        Arc::new(LocalUsers { managed: users.into_iter().map(managed).collect(), made: Mutex::default() })
    }

    /// The database's side of them.
    pub fn directory(self: &Arc<Self>, db: &str) -> Arc<dyn Directory> {
        Arc::new(Of(self.clone(), db.to_string()))
    }

    pub fn known(&self, db: &str, user: &str) -> Known {
        let managed = self.managed.iter().filter(|(m, _)| m.name == user).map(|(m, v)| managed_login(m, *v));
        let made = self.made.lock().get(db).into_iter().flatten().filter(|l| l.user == user).cloned().collect::<Vec<_>>();
        Known { logins: managed.chain(made).collect(), max_connections: 500 }
    }
}

/// How a user of the API logs in: from anywhere.
pub fn managed_login(m: &Managed, verifier: [u8; 32]) -> LoginRecord {
    LoginRecord { id: m.created_ms as u64, user: m.name.clone(), host: "%".into(), verifier: Verifier::Is(verifier), locked: false, require_tls: false, max_connections: 0, owners: true, before: None }
}

impl Catalog for LocalUsers {
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Known>> {
        Box::pin(async move { Ok(self.known(db, user)) })
    }

    fn payer<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Option<Who>> {
        Box::pin(async { None })
    }
}

struct Of(Arc<LocalUsers>, String);

#[async_trait]
impl Directory for Of {
    async fn managed(&self) -> mysql_types::Result<Vec<Managed>> {
        Ok(self.0.managed.iter().map(|(m, _)| m.clone()).collect())
    }

    async fn put(&self, login: LoginRecord) -> mysql_types::Result<()> {
        let mut made = self.0.made.lock();
        let all = made.entry(self.1.clone()).or_default();
        let before = all.iter().find(|l| l.id == login.id).map_or(Verifier::None, |l| l.verifier);
        all.retain(|l| l.id != login.id && (&l.user, &l.host) != (&login.user, &login.host));
        let verifier = if login.verifier == Verifier::Unchanged { before } else { login.verifier };
        all.push(LoginRecord { verifier, ..login });
        Ok(())
    }

    async fn remove(&self, id: u64) -> mysql_types::Result<()> {
        self.0.made.lock().entry(self.1.clone()).or_default().retain(|l| l.id != id);
        Ok(())
    }
}
