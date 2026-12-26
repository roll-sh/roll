//! The engine rolld runs. Until mysql-engine and mysql-server are in, databases can be made,
//! branched, restored and deleted, and SQL is refused, saying so.

use crate::sql::{Answer, Query};
use crate::users;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tenant_control::{Database, Error, Fut, Result, Usage};
use tenant_log::{At, Log, State};

pub struct Engine {
    log: Arc<Log>,
}

impl Engine {
    pub fn start(log: Arc<Log>, _usage: Arc<Usage>) -> anyhow::Result<Arc<Self>> {
        Ok(Arc::new(Self { log }))
    }
}

impl tenant_control::Engine for Engine {
    fn create<'a>(&'a self, tenant: &'a str, keep: Duration) -> Fut<'a, Result<()>> {
        Box::pin(async move { Ok(self.log.create(tenant, State::default(), keep).await?) })
    }

    fn branch<'a>(&'a self, from: &'a str, to: &'a str, at: At, keep: Duration) -> Fut<'a, Result<()>> {
        Box::pin(async move { Ok(self.log.branch(from, to, at, keep).await?) })
    }

    fn close<'a>(&'a self, _: &'a str) -> Fut<'a, anyhow::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn is_open(&self, _: &str) -> bool {
        false
    }

    fn forget(&self, c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<()> {
        users::forget(c, id)
    }
}

impl crate::Engine for Engine {
    fn run<'a>(&'a self, _: &'a Database, _: Query) -> Fut<'a, Result<Answer>> {
        Box::pin(async { Err(Error::Busy("this build of roll mysql doesn't run SQL yet".into())) })
    }

    fn end_user<'a>(&'a self, _: &'a str, _: &'a str) -> Fut<'a, ()> {
        Box::pin(async {})
    }

    fn info(&self) -> Value {
        json!({ "mysql_version": "8.4.13", "limits": {} })
    }
}
