//! Saved queries and their links in the store ([`crate::template_saved`]): a query's text is
//! sealed and bound to its row (`saved-query:<service>/<env>/<id>`), as a variable's value is; a
//! link keeps only its token's hash, and its last result sealed for the link
//! (`query-result:<service>/<env>/<saved>/<link>`), gone with the query's edit, the query, the
//! link or its environment. Each text a query had before is kept as a version, sealed for its own
//! row (`saved-query-version:<service>/<env>/<saved>/<id>`), gone with the query. Each carries its
//! source ([`crate::data_source`]), bound into those associated data past the template's
//! (`…@pg:<ref>`), so a text never opens as another source's.

use super::*;
use crate::data_source::aad_suffix;
use crate::template_saved::{MAX_LINKS, MAX_SAVED, MAX_VERSIONS, QueryLink, QueryVersion, RESULTS_NODE_BYTES, RESULTS_PROJECT_BYTES, SavedQuery};

fn aad(service: &str, env: &str, id: &str, source: &str) -> String {
    format!("saved-query:{service}/{env}/{id}{}", aad_suffix(source))
}

fn version_aad(service: &str, env: &str, saved: &str, id: &str, source: &str) -> String {
    format!("saved-query-version:{service}/{env}/{saved}/{id}{}", aad_suffix(source))
}

fn result_aad(service: &str, env: &str, saved: &str, link: &str, source: &str) -> String {
    format!("query-result:{service}/{env}/{saved}/{link}{}", aad_suffix(source))
}

const LINK_COLUMNS: &str = "id, saved, created_at, expires_at, created_by, reads, last_read_at, max_age, stale_from, stopped_at, stopped_reason, stopped_told_at";

fn link_row_at(r: &code_sql::Row<'_>, at: usize) -> code_sql::Result<QueryLink> {
    Ok(QueryLink {
        id: r.get(at)?,
        saved: r.get(at + 1)?,
        created_at: r.get(at + 2)?,
        expires_at: r.get(at + 3)?,
        created_by: r.get(at + 4)?,
        reads: r.get(at + 5)?,
        last_read_at: r.get(at + 6)?,
        max_age: r.get(at + 7)?,
        stale_from: r.get(at + 8)?,
        stopped_at: r.get(at + 9)?,
        stopped_reason: r.get(at + 10)?,
        stopped_told_at: r.get(at + 11)?,
    })
}

const SAVED_COLUMNS: &str = "id, name, sealed, created_at, updated_at, version, source";

/// A saved query's row ([`SAVED_COLUMNS`]), its text still sealed.
struct SavedRow {
    id: String,
    name: String,
    sealed: String,
    created_at: i64,
    updated_at: i64,
    version: i64,
    source: String,
}

fn saved_row(r: &code_sql::Row<'_>) -> code_sql::Result<SavedRow> {
    Ok(SavedRow { id: r.get(0)?, name: r.get(1)?, sealed: r.get(2)?, created_at: r.get(3)?, updated_at: r.get(4)?, version: r.get(5)?, source: r.get(6)? })
}

fn link_row(r: &code_sql::Row<'_>) -> code_sql::Result<QueryLink> {
    link_row_at(r, 0)
}

impl Store {
    /// A saved query in `env` for `source` (`template`, `pg:<ref>`), its text sealed. At most
    /// [`MAX_SAVED`] in an environment, of every source.
    #[allow(clippy::too_many_arguments)]
    pub fn add_saved_query(&self, service: &str, env: &str, source: &str, name: &str, query: &str, by: Option<&str>) -> Result<SavedQuery> {
        let (id, now) = (new_id("sq"), self.now()?);
        let sealed = self.sealer.seal(&aad(service, env, &id, source), query);
        self.write(|c| {
            // Only those that open count, as only those are listed: one that won't (mid key
            // rotation) never holds a place the team can't see.
            let rows: Vec<(String, String, String)> = c.query("SELECT id, sealed, source FROM saved_queries WHERE service = ? AND env = ?", [service, env], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let n = rows.iter().filter(|(id, sealed, src)| self.sealer.open(&aad(service, env, id, src), sealed).is_ok()).count() as i64;
            if n >= MAX_SAVED {
                return Err(Error::Refused(Code::LimitReached, format!("at most {MAX_SAVED} saved queries in an environment: delete one first")));
            }
            c.execute(
                "INSERT INTO saved_queries (id, service, env, name, sealed, created_at, updated_at, version, text_by, text_at, source) VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?)",
                params![id, service, env, name, sealed, now, now, by, now, source],
            )?;
            Ok(())
        })?;
        Ok(SavedQuery { id, name: name.into(), query: query.into(), created_at: now, updated_at: now, version: 1, source: source.into() })
    }

    /// `env`'s saved queries for `source` by name, opened (one whose seal won't open is left out).
    pub fn saved_queries(&self, service: &str, env: &str, source: &str) -> Result<Vec<SavedQuery>> {
        let rows: Vec<SavedRow> = self.db.query(&format!("SELECT {SAVED_COLUMNS} FROM saved_queries WHERE service = ? AND env = ? AND source = ? ORDER BY name, id"), [service, env, source], saved_row)?;
        Ok(rows.into_iter().filter_map(|r| self.opened(service, env, r).ok()).collect())
    }

    fn opened(&self, service: &str, env: &str, r: SavedRow) -> Result<SavedQuery> {
        let query = self.sealer.open(&aad(service, env, &r.id, &r.source), &r.sealed)?;
        Ok(SavedQuery { id: r.id, name: r.name, query, created_at: r.created_at, updated_at: r.updated_at, version: r.version, source: r.source })
    }

    pub fn saved_query(&self, service: &str, env: &str, id: &str) -> Result<SavedQuery> {
        let row = self.db.query_row(&format!("SELECT {SAVED_COLUMNS} FROM saved_queries WHERE service = ? AND env = ? AND id = ?"), [service, env, id], saved_row).optional()?;
        self.opened(service, env, row.ok_or_else(|| Error::NotFound(format!("no saved query {id}")))?)
    }

    /// Whether `env` has saved query `id`, without opening its text.
    pub fn saved_query_exists(&self, service: &str, env: &str, id: &str) -> Result<()> {
        let there: Option<i64> = self.db.query_row("SELECT 1 FROM saved_queries WHERE service = ? AND env = ? AND id = ?", [service, env, id], |r| r.get(0)).optional()?;
        there.map(|_| ()).ok_or_else(|| Error::NotFound(format!("no saved query {id}")))
    }

    /// A saved query renamed, its text changed (sealed again for its row), or both, by `by`. Its
    /// `updated_at` always moves forward, by a millisecond when the clock didn't: a result kept for
    /// the text before is told apart by it ([`Store::keep_query_result`]). A text that differs from
    /// the one it had makes a new version: the one before is kept ([`MAX_VERSIONS`] at most, the
    /// oldest dropped) and its links' kept results go, in the same write.
    pub fn change_saved_query(&self, service: &str, env: &str, id: &str, name: Option<&str>, query: Option<&str>, by: Option<&str>) -> Result<SavedQuery> {
        let now = self.now()?;
        let version_id = new_id("sqv");
        let changed = self.write(|c| {
            let row: Option<(SavedRow, Option<String>, Option<i64>)> = c
                .query_row(&format!("SELECT {SAVED_COLUMNS}, text_by, text_at FROM saved_queries WHERE service = ? AND env = ? AND id = ?"), [service, env, id], |r| Ok((saved_row(r)?, r.get(7)?, r.get(8)?)))
                .optional()?;
            let Some((row, text_by, text_at)) = row else { return Ok(false) };
            let before = self.sealer.open(&aad(service, env, id, &row.source), &row.sealed)?;
            let text = query.filter(|q| *q != before.as_str());
            if text.is_some() {
                let kept = self.sealer.seal(&version_aad(service, env, id, &version_id, &row.source), &before);
                c.execute(
                    "INSERT INTO saved_query_versions (id, service, env, saved, number, sealed, created_at, created_by, source) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![version_id, service, env, id, row.version, kept, text_at.unwrap_or(row.updated_at), text_by, row.source],
                )?;
                c.execute("DELETE FROM saved_query_versions WHERE saved = ? AND number <= ?", params![id, row.version - MAX_VERSIONS])?;
                c.execute("DELETE FROM query_results WHERE service = ? AND env = ? AND saved = ?", [service, env, id])?;
            }
            let sealed = text.map(|q| self.sealer.seal(&aad(service, env, id, &row.source), q));
            c.execute(
                "UPDATE saved_queries SET name = COALESCE(CAST(? AS TEXT), name), sealed = COALESCE(CAST(? AS TEXT), sealed), version = version + ?, text_by = CASE WHEN ? = 1 THEN CAST(? AS TEXT) ELSE text_by END, text_at = CASE WHEN ? = 1 THEN ? ELSE text_at END, updated_at = CASE WHEN updated_at >= ? THEN updated_at + 1 ELSE ? END WHERE service = ? AND env = ? AND id = ?",
                params![name, sealed, text.is_some() as i64, text.is_some() as i64, by, text.is_some() as i64, now, now, now, service, env, id],
            )?;
            Ok::<_, Error>(true)
        })?;
        if !changed {
            return Err(Error::NotFound(format!("no saved query {id}")));
        }
        self.saved_query(service, env, id)
    }

    /// A saved query's earlier versions, newest first, without their text.
    pub fn query_versions(&self, service: &str, env: &str, saved: &str) -> Result<Vec<QueryVersion>> {
        Ok(self.db.query(
            "SELECT id, number, created_at, created_by FROM saved_query_versions WHERE service = ? AND env = ? AND saved = ? ORDER BY number DESC",
            [service, env, saved],
            |r| Ok(QueryVersion { id: r.get(0)?, number: r.get(1)?, created_at: r.get(2)?, created_by: r.get(3)?, query: None }),
        )?)
    }

    /// One of a saved query's earlier versions, with its text opened.
    pub fn query_version(&self, service: &str, env: &str, saved: &str, id: &str) -> Result<QueryVersion> {
        let row: Option<(i64, i64, Option<String>, String, String)> = self
            .db
            .query_row("SELECT number, created_at, created_by, sealed, source FROM saved_query_versions WHERE service = ? AND env = ? AND saved = ? AND id = ?", [service, env, saved, id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .optional()?;
        let (number, created_at, created_by, sealed, source) = row.ok_or_else(|| Error::NotFound(format!("no version {id}")))?;
        let query = self.sealer.open(&version_aad(service, env, saved, id, &source), &sealed)?;
        Ok(QueryVersion { id: id.into(), number, created_at, created_by, query: Some(query) })
    }

    /// A saved query gone, and its versions, its links and their results with it, in one write.
    pub fn delete_saved_query(&self, service: &str, env: &str, id: &str) -> Result<bool> {
        Ok(self.write(|c| {
            c.execute("DELETE FROM saved_query_versions WHERE service = ? AND env = ? AND saved = ?", [service, env, id])?;
            c.execute("DELETE FROM query_results WHERE service = ? AND env = ? AND saved = ?", [service, env, id])?;
            c.execute("DELETE FROM query_links WHERE service = ? AND env = ? AND saved = ?", [service, env, id])?;
            c.execute("DELETE FROM saved_queries WHERE service = ? AND env = ? AND id = ?", [service, env, id])
        })? > 0)
    }

    /// A link to a saved query (its token's hash), for `lasts` milliseconds from now. Expired ones go in the same
    /// write; at most [`MAX_LINKS`] live a query.
    /// `maker` (`Acting::as_kept`) is asked again on every read; `max_age` is how long its last
    /// result answers (seconds, 0: never kept).
    #[allow(clippy::too_many_arguments)]
    pub fn add_query_link(&self, service: &str, env: &str, saved: &str, hash: &str, lasts: i64, max_age: i64, by: Option<&str>, maker: &str) -> Result<QueryLink> {
        let (id, now) = (new_id("ql"), self.now()?);
        let expires_at = now + lasts;
        self.write(|c| {
            let there: Option<i64> = c.query_row("SELECT 1 FROM saved_queries WHERE service = ? AND env = ? AND id = ?", [service, env, saved], |r| r.get(0)).optional()?;
            if there.is_none() {
                return Err(Error::NotFound(format!("no saved query {saved}")));
            }
            c.execute(
                "DELETE FROM query_results WHERE link IN (SELECT id FROM query_links WHERE service = ? AND env = ? AND saved = ? AND expires_at <= ?)",
                params![service, env, saved, now],
            )?;
            c.execute("DELETE FROM query_links WHERE service = ? AND env = ? AND saved = ? AND expires_at <= ?", params![service, env, saved, now])?;
            let n: i64 = c.query_row("SELECT COUNT(*) FROM query_links WHERE service = ? AND env = ? AND saved = ?", [service, env, saved], |r| r.get(0))?;
            if n >= MAX_LINKS {
                return Err(Error::Refused(Code::LimitReached, format!("at most {MAX_LINKS} live links to a saved query: revoke one first")));
            }
            c.execute(
                "INSERT INTO query_links (id, service, env, saved, hash, created_at, expires_at, created_by, reads, maker, max_age) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
                params![id, service, env, saved, hash, now, expires_at, by, maker, max_age],
            )?;
            Ok(())
        })?;
        Ok(QueryLink { id, saved: saved.into(), created_at: now, expires_at, created_by: by.map(str::to_string), reads: 0, last_read_at: None, max_age, stale_from: None, stopped_at: None, stopped_reason: None, stopped_told_at: None })
    }

    /// A saved query's links that haven't expired, newest first.
    pub fn query_links(&self, service: &str, env: &str, saved: &str) -> Result<Vec<QueryLink>> {
        let now = self.now()?;
        Ok(self.db.query(
            &format!("SELECT {LINK_COLUMNS} FROM query_links WHERE service = ? AND env = ? AND saved = ? AND expires_at > ? ORDER BY created_at DESC, id DESC"),
            params![service, env, saved, now],
            link_row,
        )?)
    }

    pub fn delete_query_link(&self, service: &str, env: &str, saved: &str, id: &str) -> Result<bool> {
        Ok(self.write(|c| {
            c.execute("DELETE FROM query_results WHERE service = ? AND env = ? AND saved = ? AND link = ?", [service, env, saved, id])?;
            c.execute("DELETE FROM query_links WHERE service = ? AND env = ? AND saved = ? AND id = ?", [service, env, saved, id])
        })? > 0)
    }

    /// The link of `service` with this token hash, its environment, its maker and its query's
    /// source (expired or not: the caller decides; none for a query that's gone).
    #[allow(clippy::type_complexity)]
    pub fn query_link_by_hash(&self, service: &str, hash: &str) -> Result<Option<(String, QueryLink, Option<String>, Option<String>)>> {
        Ok(self
            .db
            .query_row(
                &format!("SELECT env, maker, (SELECT q.source FROM saved_queries q WHERE q.service = query_links.service AND q.env = query_links.env AND q.id = query_links.saved), {LINK_COLUMNS} FROM query_links WHERE service = ? AND hash = ?"),
                [service, hash],
                |r| {
                    let (env, maker, source): (String, Option<String>, Option<String>) = (r.get(0)?, r.get(1)?, r.get(2)?);
                    Ok((env, link_row_at(r, 3)?, maker, source))
                },
            )
            .optional()?)
    }

    /// One more read of link `id`; `stale_from`, when it answered a result past its `max_age`
    /// (when that was read).
    pub fn query_link_read(&self, id: &str, stale_from: Option<i64>) -> Result<()> {
        let now = self.now()?;
        self.execute("UPDATE query_links SET reads = reads + 1, last_read_at = ?, stale_from = ? WHERE id = ?", params![now, stale_from, id])?;
        Ok(())
    }

    /// Link `id` of `service` stopped reading for its maker (`reason`, [`crate::template_saved::Stopped`]):
    /// marked so since the first time, and, when its maker wasn't told in the last `every`
    /// milliseconds, a `data.link_stopped` event for the project's notification targets in the
    /// same write, `data` with the saved query's name. Whether it told them.
    pub fn query_link_stopped(&self, service: &str, env: &str, id: &str, reason: &str, every: i64, mut data: serde_json::Value) -> Result<bool> {
        let now = self.now()?;
        self.write(|c| {
            let told = c.execute(
                "UPDATE query_links SET stopped_at = COALESCE(stopped_at, ?), stopped_reason = ?, stopped_told_at = ? WHERE service = ? AND id = ? AND (stopped_told_at IS NULL OR stopped_told_at <= ?)",
                params![now, reason, now, service, id, now - every],
            )? > 0;
            if !told {
                c.execute("UPDATE query_links SET stopped_at = COALESCE(stopped_at, ?), stopped_reason = ? WHERE service = ? AND id = ?", params![now, reason, service, id])?;
                return Ok::<_, Error>(false);
            }
            let name: Option<String> = c.query_row("SELECT q.name FROM saved_queries q JOIN query_links l ON l.service = q.service AND l.env = q.env AND l.saved = q.id WHERE l.service = ? AND l.id = ?", [service, id], |r| r.get(0)).optional()?;
            data["name"] = serde_json::json!(name);
            insert_event(c, now, "data.link_stopped", service, env, None, &data)?;
            Ok(true)
        })
    }

    /// Link `id` of `service` reads for its maker again: no longer stopped (when they were told
    /// stays, so a maker whose rights come and go hears it once a day at most).
    pub fn query_link_reads_again(&self, service: &str, id: &str) -> Result<()> {
        self.execute("UPDATE query_links SET stopped_at = NULL, stopped_reason = NULL WHERE service = ? AND id = ? AND stopped_at IS NOT NULL", [service, id])?;
        Ok(())
    }

    /// Link `id`'s read, counted already, answered a result past its `max_age` read at `stale_from`.
    pub fn query_link_stale(&self, id: &str, stale_from: Option<i64>) -> Result<()> {
        self.execute("UPDATE query_links SET stale_from = ? WHERE id = ?", params![stale_from, id])?;
        Ok(())
    }

    /// A leaked link's token (secret scanning): the link gone. Its service and environment.
    pub fn drop_query_link_by_hash(&self, hash: &str) -> Result<Option<(String, String)>> {
        self.write(|c| {
            let row: Option<(String, String)> = c.query_row("SELECT service, env FROM query_links WHERE hash = ?", [hash], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            if row.is_some() {
                c.execute("DELETE FROM query_results WHERE link IN (SELECT id FROM query_links WHERE hash = ?)", [hash])?;
                c.execute("DELETE FROM query_links WHERE hash = ?", [hash])?;
            }
            Ok::<_, Error>(row)
        })
    }

    /// A link's last result (`value`, sealed for the link) and when it was read, in place of the
    /// one before: none for a link that's gone, or a query changed since its run read it (`ran`,
    /// the `updated_at` the run read: review 27, finding 3). Then the bounds ([`Self::bound_results`]).
    #[allow(clippy::too_many_arguments)]
    pub fn keep_query_result(&self, service: &str, env: &str, saved: &str, link: &str, ran: i64, value: &str, at: i64) -> Result<()> {
        self.write(|c| {
            let version: Option<(i64, String)> = c
                .query_row(
                    "SELECT q.version, q.source FROM query_links l JOIN saved_queries q ON q.service = l.service AND q.env = l.env AND q.id = l.saved WHERE l.id = ? AND l.service = ? AND l.env = ? AND l.saved = ? AND q.updated_at = ?",
                    params![link, service, env, saved, ran],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((version, source)) = version else { return Ok(()) };
            self.put_result(c, service, env, saved, link, version, &source, value, at)?;
            self.bound_results(c, service)
        })
    }

    /// A Data tab run's result (`value`) as the last result of each of saved query `saved`'s live
    /// links that keeps one, in one write: none when the query changed since the run read it
    /// (`ran`, as [`Self::keep_query_result`]). Then the bounds.
    pub fn keep_saved_result(&self, service: &str, env: &str, saved: &str, ran: i64, value: &str, at: i64) -> Result<()> {
        let now = self.now()?;
        self.write(|c| {
            let version: Option<(i64, String)> = c.query_row("SELECT version, source FROM saved_queries WHERE service = ? AND env = ? AND id = ? AND updated_at = ?", params![service, env, saved, ran], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let Some((version, source)) = version else { return Ok(()) };
            let links: Vec<String> = c.query("SELECT id FROM query_links WHERE service = ? AND env = ? AND saved = ? AND max_age > 0 AND expires_at > ?", params![service, env, saved, now], |r| r.get(0))?;
            for link in &links {
                self.put_result(c, service, env, saved, link, version, &source, value, at)?;
            }
            self.bound_results(c, service)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn put_result(&self, c: &code_sql::Conn<'_>, service: &str, env: &str, saved: &str, link: &str, version: i64, source: &str, value: &str, at: i64) -> Result<()> {
        let (sealed, key_id) = (self.sealer.seal(&result_aad(service, env, saved, link, source), value), self.sealer.key_id());
        let bytes = sealed.len() as i64;
        c.execute(
            "INSERT INTO query_results (link, service, env, saved, sealed, bytes, at, key_id, version, source) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (link) DO UPDATE SET sealed = excluded.sealed, bytes = excluded.bytes, at = excluded.at, key_id = excluded.key_id, version = excluded.version, source = excluded.source",
            params![link, service, env, saved, sealed, bytes, at, key_id, version, source],
        )?;
        Ok(())
    }

    /// The oldest kept results go until `service`'s project keeps at most [`RESULTS_PROJECT_BYTES`]
    /// sealed, and over [`RESULTS_NODE_BYTES`] in all, the biggest project's oldest first, so one
    /// project's results never push out another's.
    fn bound_results(&self, c: &code_sql::Conn<'_>, service: &str) -> Result<()> {
        let rows: Vec<(String, i64)> = c.query(
            "SELECT r.link, r.bytes FROM query_results r JOIN services s ON s.id = r.service WHERE s.project = (SELECT project FROM services WHERE id = ?) ORDER BY r.at DESC, r.link",
            [service],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut kept = 0;
        for (l, b) in rows {
            kept += b;
            if kept > RESULTS_PROJECT_BYTES {
                c.execute("DELETE FROM query_results WHERE link = ?", [l])?;
            }
        }
        let total: i64 = c.query_row("SELECT COALESCE(SUM(bytes), 0) FROM query_results", (), |r| r.get(0))?;
        if total > RESULTS_NODE_BYTES {
            let rows: Vec<(String, String, i64)> = c.query("SELECT s.project, r.link, r.bytes FROM query_results r JOIN services s ON s.id = r.service ORDER BY r.at, r.link", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let mut by_project: HashMap<String, (i64, std::collections::VecDeque<(String, i64)>)> = HashMap::new();
            for (p, l, b) in rows {
                let e = by_project.entry(p).or_default();
                e.0 += b;
                e.1.push_back((l, b));
            }
            let mut over = total - RESULTS_NODE_BYTES;
            while over > 0 {
                let Some((_, (sum, oldest))) = by_project.iter_mut().filter(|(_, (_, q))| !q.is_empty()).max_by(|a, b| a.1.0.cmp(&b.1.0).then_with(|| b.0.cmp(a.0))) else { break };
                let Some((l, b)) = oldest.pop_front() else { break };
                c.execute("DELETE FROM query_results WHERE link = ?", [l])?;
                *sum -= b;
                over -= b;
            }
        }
        Ok(())
    }

    /// A link's last result, opened, and when it was read, if it ran its query's `version`: none if
    /// there's none or its seal won't open (mid key rotation: it runs again).
    pub fn query_result(&self, service: &str, env: &str, saved: &str, link: &str, version: i64) -> Result<Option<(String, i64)>> {
        let row: Option<(String, i64, String)> = self
            .db
            .query_row("SELECT sealed, at, source FROM query_results WHERE link = ? AND service = ? AND env = ? AND saved = ? AND version = ?", params![link, service, env, saved, version], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        Ok(row.and_then(|(sealed, at, source)| Some((self.sealer.open(&result_aad(service, env, saved, link, &source), &sealed).ok()?, at))))
    }

    /// A saved query's links' results gone: its next link read runs it (a Data tab run of it that
    /// was cut, so it can't stand for them).
    pub fn drop_query_results(&self, service: &str, env: &str, saved: &str) -> Result<()> {
        self.execute("DELETE FROM query_results WHERE service = ? AND env = ? AND saved = ?", [service, env, saved])?;
        Ok(())
    }
}
