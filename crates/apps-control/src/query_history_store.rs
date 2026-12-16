//! A person's recent Data tab runs in the store ([`crate::template_history`]): each text sealed
//! for its row, its person and its source (`query-history:<service>/<env>/<person>/<id>`, then
//! `@pg:<ref>` for a Postgres'), as a saved query's is, so a row moved to another person's or
//! source's never opens. Kept per `(service, env, source)`. Gone with its environment or service
//! (their deletes' table lists), or when its person clears it.

use super::*;
use crate::data_source::aad_suffix;
use crate::template_history::{MAX_HISTORY, QueryRun};

fn aad(service: &str, env: &str, person: &str, id: &str, source: &str) -> String {
    format!("query-history:{service}/{env}/{person}/{id}{}", aad_suffix(source))
}

impl Store {
    /// One run of `person`'s on `source` kept, and their oldest there past [`MAX_HISTORY`] in `env`
    /// dropped, in one write.
    #[allow(clippy::too_many_arguments)]
    pub fn add_query_run(&self, service: &str, env: &str, source: &str, person: &str, query: &str, at: i64, rows: Option<i64>, took_ms: i64) -> Result<()> {
        let id = new_id("qh");
        let sealed = self.sealer.seal(&aad(service, env, person, &id, source), query);
        let failed = rows.is_none();
        self.write(|c| {
            c.execute(
                "INSERT INTO query_history (id, service, env, person, sealed, at, row_count, failed, took_ms, source) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, service, env, person, sealed, at, rows, failed, took_ms, source],
            )?;
            c.execute(
                "DELETE FROM query_history WHERE service = ? AND env = ? AND source = ? AND person = ? AND id NOT IN \
                 (SELECT id FROM query_history WHERE service = ? AND env = ? AND source = ? AND person = ? ORDER BY at DESC, id DESC LIMIT ?)",
                params![service, env, source, person, service, env, source, person, MAX_HISTORY],
            )?;
            Ok(())
        })
    }

    /// `person`'s runs on `source` in `env`, newest first, opened (one whose seal won't open is
    /// left out).
    pub fn query_runs(&self, service: &str, env: &str, source: &str, person: &str) -> Result<Vec<QueryRun>> {
        let rows: Vec<(String, String, i64, Option<i64>, bool, i64)> = self.db.query(
            "SELECT id, sealed, at, row_count, failed, took_ms FROM query_history WHERE service = ? AND env = ? AND source = ? AND person = ? ORDER BY at DESC, id DESC",
            [service, env, source, person],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, sealed, at, rows, failed, took_ms)| {
                let query = self.sealer.open(&aad(service, env, person, &id, source), &sealed).ok()?;
                Some(QueryRun { id, query, at, rows, failed, took_ms })
            })
            .collect())
    }

    /// `person`'s runs on `source` in `env` gone: how many.
    pub fn delete_query_runs(&self, service: &str, env: &str, source: &str, person: &str) -> Result<usize> {
        self.write(|c| Ok(c.execute("DELETE FROM query_history WHERE service = ? AND env = ? AND source = ? AND person = ?", [service, env, source, person])?))
    }
}
