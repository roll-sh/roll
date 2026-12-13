//! Saved queries and their links in the store ([`crate::template_saved`]): a query's text is
//! sealed and bound to its row (`saved-query:<service>/<env>/<id>`), as a variable's value is; a
//! link keeps only its token's hash.

use super::*;
use crate::template_saved::{MAX_LINKS, MAX_SAVED, QueryLink, SavedQuery};

fn aad(service: &str, env: &str, id: &str) -> String {
    format!("saved-query:{service}/{env}/{id}")
}

const LINK_COLUMNS: &str = "id, saved, created_at, expires_at, created_by, reads, last_read_at";

fn link_row(r: &code_sql::Row<'_>) -> code_sql::Result<QueryLink> {
    Ok(QueryLink { id: r.get(0)?, saved: r.get(1)?, created_at: r.get(2)?, expires_at: r.get(3)?, created_by: r.get(4)?, reads: r.get(5)?, last_read_at: r.get(6)? })
}

impl Store {
    /// A saved query in `env`, its text sealed. At most [`MAX_SAVED`] in an environment.
    pub fn add_saved_query(&self, service: &str, env: &str, name: &str, query: &str) -> Result<SavedQuery> {
        let (id, now) = (new_id("sq"), self.now()?);
        let sealed = self.sealer.seal(&aad(service, env, &id), query);
        self.write(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM saved_queries WHERE service = ? AND env = ?", [service, env], |r| r.get(0))?;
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

    pub fn rename_saved_query(&self, service: &str, env: &str, id: &str, name: &str) -> Result<SavedQuery> {
        let now = self.now()?;
        if self.execute("UPDATE saved_queries SET name = ?, updated_at = ? WHERE service = ? AND env = ? AND id = ?", params![name, now, service, env, id])? == 0 {
            return Err(Error::NotFound(format!("no saved query {id}")));
        }
        self.saved_query(service, env, id)
    }

    /// A saved query gone, and its links with it, in one write.
    pub fn delete_saved_query(&self, service: &str, env: &str, id: &str) -> Result<bool> {
        Ok(self.write(|c| {
            c.execute("DELETE FROM query_links WHERE service = ? AND env = ? AND saved = ?", [service, env, id])?;
            c.execute("DELETE FROM saved_queries WHERE service = ? AND env = ? AND id = ?", [service, env, id])
        })? > 0)
    }

    /// A link to a saved query (its token's hash), until `expires_at`. Expired ones go in the same
    /// write; at most [`MAX_LINKS`] live a query.
    pub fn add_query_link(&self, service: &str, env: &str, saved: &str, hash: &str, expires_at: i64, by: Option<&str>) -> Result<QueryLink> {
        let (id, now) = (new_id("ql"), self.now()?);
        self.write(|c| {
            let there: Option<i64> = c.query_row("SELECT 1 FROM saved_queries WHERE service = ? AND env = ? AND id = ?", [service, env, saved], |r| r.get(0)).optional()?;
            if there.is_none() {
                return Err(Error::NotFound(format!("no saved query {saved}")));
            }
            c.execute("DELETE FROM query_links WHERE service = ? AND env = ? AND saved = ? AND expires_at <= ?", params![service, env, saved, now])?;
            let n: i64 = c.query_row("SELECT COUNT(*) FROM query_links WHERE service = ? AND env = ? AND saved = ?", [service, env, saved], |r| r.get(0))?;
            if n >= MAX_LINKS {
                return Err(Error::Refused(Code::LimitReached, format!("at most {MAX_LINKS} live links to a saved query: revoke one first")));
            }
            c.execute(
                "INSERT INTO query_links (id, service, env, saved, hash, created_at, expires_at, created_by, reads) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0)",
                params![id, service, env, saved, hash, now, expires_at, by],
            )?;
            Ok(())
        })?;
        Ok(QueryLink { id, saved: saved.into(), created_at: now, expires_at, created_by: by.map(str::to_string), reads: 0, last_read_at: None })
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
        Ok(self.execute("DELETE FROM query_links WHERE service = ? AND env = ? AND saved = ? AND id = ?", [service, env, saved, id])? > 0)
    }

    /// The link of `service` with this token hash, and its environment (expired or not: the
    /// caller decides).
    pub fn query_link_by_hash(&self, service: &str, hash: &str) -> Result<Option<(String, QueryLink)>> {
        Ok(self
            .db
            .query_row(&format!("SELECT env, {LINK_COLUMNS} FROM query_links WHERE service = ? AND hash = ?"), [service, hash], |r| {
                let env: String = r.get(0)?;
                Ok((env, QueryLink { id: r.get(1)?, saved: r.get(2)?, created_at: r.get(3)?, expires_at: r.get(4)?, created_by: r.get(5)?, reads: r.get(6)?, last_read_at: r.get(7)? }))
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
                c.execute("DELETE FROM query_links WHERE hash = ?", [hash])?;
            }
            Ok::<_, Error>(row)
        })
    }
}
