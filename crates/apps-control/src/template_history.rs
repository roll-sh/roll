//! A person's recent queries in the Data tab (docs/apps/README.md, "Data tab"; Supabase keeps
//! each person's recent runs): the last [`MAX_HISTORY`] reads each person ran from the tab (or
//! the CLI, as them) in each environment, with when, the rows they answered or that they failed,
//! and how long they took. The text is sealed as a saved query's is, bound to its service,
//! environment and person.
//!
//! Only its person reads or clears it (`GET`/`DELETE …/template/history`): the person is the
//! signed-in one or the one whose own token it is ([`crate::api`]'s `opener`), never a name from
//! the request, so an admin can't read another's. A run by a token of no person's (the
//! operator's, a project's) keeps none. Downloads and a link's reads aren't kept.

use crate::{Apps, Result};
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;

/// The most runs kept a person an environment: the oldest go first.
pub const MAX_HISTORY: i64 = 50;

/// One run: no `Debug`, its text can hold a value.
#[derive(Serialize, Clone)]
pub struct QueryRun {
    pub id: String,
    pub query: String,
    /// When it ran (ms).
    pub at: i64,
    /// The rows it answered; none when it failed.
    pub rows: Option<i64>,
    pub failed: bool,
    pub took_ms: i64,
}

impl Apps {
    /// `GET …/template/history`: `person`'s runs in `env`, newest first.
    pub async fn query_history(self: &Arc<Self>, service: &str, env: &str, person: &str) -> Result<Vec<QueryRun>> {
        let (sid, e, p) = (service.to_string(), env.to_string(), person.to_string());
        self.db(move |s| {
            s.environment(&sid, &e)?;
            s.query_runs(&sid, &e, &p)
        })
        .await
    }

    /// `DELETE …/template/history`: `person`'s runs in `env` gone; how many.
    pub async fn clear_query_history(self: &Arc<Self>, service: &str, env: &str, person: &str) -> Result<usize> {
        let (sid, e, p) = (service.to_string(), env.to_string(), person.to_string());
        self.db(move |s| {
            s.environment(&sid, &e)?;
            s.delete_query_runs(&sid, &e, &p)
        })
        .await
    }

    /// A run of `person`'s kept: `rows` none when it failed. Never fails the run it records (its
    /// text never in the log).
    pub(crate) async fn keep_query_run(self: &Arc<Self>, service: &str, env: &str, person: &str, query: &str, rows: Option<usize>, took: Duration) {
        let (sid, e, p, q) = (service.to_string(), env.to_string(), person.to_string(), query.to_string());
        let took_ms = i64::try_from(took.as_millis()).unwrap_or(i64::MAX);
        let kept = self.db(move |s| s.add_query_run(&sid, &e, &p, &q, s.now()?, rows.map(|n| n as i64), took_ms)).await;
        if let Err(err) = kept {
            tracing::warn!(service, env, error = %err, "apps: a query run wasn't kept in its person's history");
        }
    }
}
