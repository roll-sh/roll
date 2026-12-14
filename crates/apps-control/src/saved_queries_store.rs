//! Saved queries and their links in the store ([`crate::template_saved`]): a query's text is
//! sealed and bound to its row (`saved-query:<service>/<env>/<id>`), as a variable's value is; a
//! link keeps only its token's hash, and its last result sealed for the link
//! (`query-result:<service>/<env>/<saved>/<link>`), gone with the query's edit, the query, the
//! link or its environment.

use super::*;
use crate::template_saved::{MAX_LINKS, MAX_SAVED, QueryLink, RESULTS_ENV_BYTES, RESULTS_NODE_BYTES, SavedQuery};

fn aad(service: &str, env: &str, id: &str) -> String {
    format!("saved-query:{service}/{env}/{id}")
}

fn result_aad(service: &str, env: &str, saved: &str, link: &str) -> String {
    format!("query-result:{service}/{env}/{saved}/{link}")
}

const LINK_COLUMNS: &str = "id, saved, created_at, expires_at, created_by, reads, last_read_at, max_age";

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
    })
}

fn link_row(r: &code_sql::Row<'_>) -> code_sql::Result<QueryLink> {
    link_row_at(r, 0)
}

impl Store {
    /// A saved query in `env`, its text sealed. At most [`MAX_SAVED`] in an environment.
    pub fn add_saved_query(&self, service: &str, env: &str, name: &str, query: &str) -> Result<SavedQuery> {
        let (id, now) = (new_id("sq"), self.now()?);
        let sealed = self.sealer.seal(&aad(service, env, &id), query);
        self.write(|c| {
            // Only those that open count, as only those are listed: one that won't (mid key
            // rotation) never holds a place the team can't see.
            let rows: Vec<(String, String)> = c.query("SELECT id, sealed FROM saved_queries WHERE service = ? AND env = ?", [service, env], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let n = rows.iter().filter(|(id, sealed)| self.sealer.open(&aad(service, env, id), sealed).is_ok()).count() as i64;
            if n >= MAX_SAVED {
                return Err(Error::Refused(Code::LimitReached, format!("at most {MAX_SAVED} saved queries in an environment: delete one first")));
            }
            c.execute("INSERT INTO saved_queries (id, service, env, name, sealed, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)", params![id, service, env, name, sealed, now, now])?;
            Ok(())
        })?;
        Ok(SavedQuery { id, name: name.into(), query: query.into(), created_at: now, updated_at: now })
    }

    /// `env`'s saved queries by name, opened (one whose seal won't open is left out).
    pub fn saved_queries(&self, service: &str, env: &str) -> Result<Vec<SavedQuery>> {
        let rows: Vec<(String, String, String, i64, i64)> = self.db.query(
            "SELECT id, name, sealed, created_at, updated_at FROM saved_queries WHERE service = ? AND env = ? ORDER BY name, id",
            [service, env],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, name, sealed, created_at, updated_at)| {
                let query = self.sealer.open(&aad(service, env, &id), &sealed).ok()?;
                Some(SavedQuery { id, name, query, created_at, updated_at })
            })
            .collect())
    }

    pub fn saved_query(&self, service: &str, env: &str, id: &str) -> Result<SavedQuery> {
        let row: Option<(String, String, i64, i64)> = self
            .db
            .query_row("SELECT name, sealed, created_at, updated_at FROM saved_queries WHERE service = ? AND env = ? AND id = ?", [service, env, id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()?;
        let (name, sealed, created_at, updated_at) = row.ok_or_else(|| Error::NotFound(format!("no saved query {id}")))?;
        let query = self.sealer.open(&aad(service, env, id), &sealed)?;
        Ok(SavedQuery { id: id.into(), name, query, created_at, updated_at })
    }

    /// Whether `env` has saved query `id`, without opening its text.
    pub fn saved_query_exists(&self, service: &str, env: &str, id: &str) -> Result<()> {
        let there: Option<i64> = self.db.query_row("SELECT 1 FROM saved_queries WHERE service = ? AND env = ? AND id = ?", [service, env, id], |r| r.get(0)).optional()?;
        there.map(|_| ()).ok_or_else(|| Error::NotFound(format!("no saved query {id}")))
    }

    /// A saved query renamed, its text changed (sealed again for its row), or both.
    pub fn change_saved_query(&self, service: &str, env: &str, id: &str, name: Option<&str>, query: Option<&str>) -> Result<SavedQuery> {
        let now = self.now()?;
        let sealed = query.map(|q| self.sealer.seal(&aad(service, env, id), q));
        // Its links' kept results go with the edit, in the same write.
        let changed = self.write(|c| {
            let n = c.execute(
                "UPDATE saved_queries SET name = COALESCE(CAST(? AS TEXT), name), sealed = COALESCE(CAST(? AS TEXT), sealed), updated_at = ? WHERE service = ? AND env = ? AND id = ?",
                params![name, sealed, now, service, env, id],
            )?;
            c.execute("DELETE FROM query_results WHERE service = ? AND env = ? AND saved = ?", [service, env, id])?;
            Ok::<_, Error>(n)
        })?;
        if changed == 0 {
            return Err(Error::NotFound(format!("no saved query {id}")));
        }
        self.saved_query(service, env, id)
    }

    /// A saved query gone, and its links and their results with it, in one write.
    pub fn delete_saved_query(&self, service: &str, env: &str, id: &str) -> Result<bool> {
        Ok(self.write(|c| {
            c.execute("DELETE FROM query_results WHERE service = ? AND env = ? AND saved = ?", [service, env, id])?;
            c.execute("DELETE FROM query_links WHERE service = ? AND env = ? AND saved = ?", [service, env, id])?;
            c.execute("DELETE FROM saved_queries WHERE service = ? AND env = ? AND id = ?", [service, env, id])
        })? > 0)
    }

    /// A link to a saved query (its token's hash), until `expires_at`. Expired ones go in the same
    /// write; at most [`MAX_LINKS`] live a query.
    /// `maker` (`Acting::as_kept`) is asked again on every read; `max_age` is how long its last
    /// result answers (seconds, 0: never kept).
    #[allow(clippy::too_many_arguments)]
    pub fn add_query_link(&self, service: &str, env: &str, saved: &str, hash: &str, expires_at: i64, max_age: i64, by: Option<&str>, maker: &str) -> Result<QueryLink> {
        let (id, now) = (new_id("ql"), self.now()?);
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
        Ok(QueryLink { id, saved: saved.into(), created_at: now, expires_at, created_by: by.map(str::to_string), reads: 0, last_read_at: None, max_age })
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

    /// The link of `service` with this token hash, its environment and its maker (expired or not:
    /// the caller decides).
    pub fn query_link_by_hash(&self, service: &str, hash: &str) -> Result<Option<(String, QueryLink, Option<String>)>> {
        Ok(self
            .db
            .query_row(&format!("SELECT env, maker, {LINK_COLUMNS} FROM query_links WHERE service = ? AND hash = ?"), [service, hash], |r| {
                let (env, maker): (String, Option<String>) = (r.get(0)?, r.get(1)?);
                Ok((env, link_row_at(r, 2)?, maker))
            })
            .optional()?)
    }

    pub fn query_link_read(&self, id: &str) -> Result<()> {
        let now = self.now()?;
        self.execute("UPDATE query_links SET reads = reads + 1, last_read_at = ? WHERE id = ?", params![now, id])?;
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
    /// one before. Then the oldest go until its environment's keep at most [`RESULTS_ENV_BYTES`]
    /// sealed, and every environment's [`RESULTS_NODE_BYTES`]; none for a link that's gone.
    pub fn keep_query_result(&self, service: &str, env: &str, saved: &str, link: &str, value: &str, at: i64) -> Result<()> {
        let (sealed, key_id) = (self.sealer.seal(&result_aad(service, env, saved, link), value), self.sealer.key_id());
        let bytes = sealed.len() as i64;
        self.write(|c| {
            let there: Option<i64> = c.query_row("SELECT 1 FROM query_links WHERE id = ? AND service = ? AND env = ? AND saved = ?", [link, service, env, saved], |r| r.get(0)).optional()?;
            if there.is_none() {
                return Ok(());
            }
            c.execute(
                "INSERT INTO query_results (link, service, env, saved, sealed, bytes, at, key_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (link) DO UPDATE SET sealed = excluded.sealed, bytes = excluded.bytes, at = excluded.at, key_id = excluded.key_id",
                params![link, service, env, saved, sealed, bytes, at, key_id],
            )?;
            let rows: Vec<(String, i64)> = c.query("SELECT link, bytes FROM query_results WHERE service = ? AND env = ? ORDER BY at DESC, link", [service, env], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut kept = 0;
            for (l, b) in rows {
                kept += b;
                if kept > RESULTS_ENV_BYTES {
                    c.execute("DELETE FROM query_results WHERE link = ?", [l])?;
                }
            }
            let total: i64 = c.query_row("SELECT COALESCE(SUM(bytes), 0) FROM query_results", (), |r| r.get(0))?;
            if total > RESULTS_NODE_BYTES {
                let rows: Vec<(String, i64)> = c.query("SELECT link, bytes FROM query_results ORDER BY at, link", (), |r| Ok((r.get(0)?, r.get(1)?)))?;
                let mut over = total - RESULTS_NODE_BYTES;
                for (l, b) in rows {
                    if over <= 0 {
                        break;
                    }
                    c.execute("DELETE FROM query_results WHERE link = ?", [l])?;
                    over -= b;
                }
            }
            Ok::<_, Error>(())
        })
    }

    /// A link's last result, opened, and when it was read: none if there's none or its seal won't
    /// open (mid key rotation: it runs again).
    pub fn query_result(&self, service: &str, env: &str, saved: &str, link: &str) -> Result<Option<(String, i64)>> {
        let row: Option<(String, i64)> = self
            .db
            .query_row("SELECT sealed, at FROM query_results WHERE link = ? AND service = ? AND env = ? AND saved = ?", [link, service, env, saved], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(row.and_then(|(sealed, at)| Some((self.sealer.open(&result_aad(service, env, saved, link), &sealed).ok()?, at))))
    }

    /// A saved query's links' results gone: its next link read runs it (the Data tab's run is the
    /// admin's refresh).
    pub fn drop_query_results(&self, service: &str, env: &str, saved: &str) -> Result<()> {
        self.execute("DELETE FROM query_results WHERE service = ? AND env = ? AND saved = ?", [service, env, saved])?;
        Ok(())
    }
}
