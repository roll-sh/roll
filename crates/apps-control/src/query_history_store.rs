//! A person's recent Data tab runs in the store ([`crate::template_history`]): each text sealed
//! for its row and its person (`query-history:<service>/<env>/<person>/<id>`), as a saved
//! query's is, so a row moved to another person's never opens. Gone with its environment or
//! service (their deletes' table lists), or when its person clears it.

use super::*;
use crate::template_history::{MAX_HISTORY, QueryRun};

fn aad(service: &str, env: &str, person: &str, id: &str) -> String {
    format!("query-history:{service}/{env}/{person}/{id}")
}

impl Store {
    /// One run of `person`'s kept, and their oldest past [`MAX_HISTORY`] in `env` dropped, in one write.
    #[allow(clippy::too_many_arguments)]
    pub fn add_query_run(&self, service: &str, env: &str, person: &str, query: &str, at: i64, rows: Option<i64>, took_ms: i64) -> Result<()> {
        let id = new_id("qh");
        let sealed = self.sealer.seal(&aad(service, env, person, &id), query);
        let failed = rows.is_none();
        self.write(|c| {
            c.execute(
                "INSERT INTO query_history (id, service, env, person, sealed, at, row_count, failed, took_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, service, env, person, sealed, at, rows, failed, took_ms],
            )?;
            c.execute(
                "DELETE FROM query_history WHERE service = ? AND env = ? AND person = ? AND id NOT IN \
                 (SELECT id FROM query_history WHERE service = ? AND env = ? AND person = ? ORDER BY at DESC, id DESC LIMIT ?)",
                params![service, env, person, service, env, person, MAX_HISTORY],
            )?;
            Ok(())
        })
    }

    /// `person`'s runs in `env`, newest first, opened (one whose seal won't open is left out).
    pub fn query_runs(&self, service: &str, env: &str, person: &str) -> Result<Vec<QueryRun>> {
        let rows: Vec<(String, String, i64, Option<i64>, bool, i64)> = self.db.query(
            "SELECT id, sealed, at, row_count, failed, took_ms FROM query_history WHERE service = ? AND env = ? AND person = ? ORDER BY at DESC, id DESC",
            [service, env, person],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, sealed, at, rows, failed, took_ms)| {
                let query = self.sealer.open(&aad(service, env, person, &id), &sealed).ok()?;
                Some(QueryRun { id, query, at, rows, failed, took_ms })
            })
            .collect())
    }

    /// `person`'s runs in `env` gone: how many.
    pub fn delete_query_runs(&self, service: &str, env: &str, person: &str) -> Result<usize> {
        self.write(|c| Ok(c.execute("DELETE FROM query_history WHERE service = ? AND env = ? AND person = ?", [service, env, person])?))
    }
}
