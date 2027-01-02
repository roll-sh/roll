//! One branch adapter per data product, over this node's API.

use super::*;
use pg_control::roles::NO_TRIGGERS;
use async_trait::async_trait;
use reqwest::Method;
use roll_previews::Kind;
use roll_previews::Mode;
use roll_previews::ports::{Branched, Brancher, PutBack, Usage};
use roll_previews::{MASK_BASE_PREFIX, SEED_BASE_PREFIX};
use serde_json::{Value, json};

// ── Postgres: a branch of the project's main ──

pub struct Postgres(pub Api, pub Su);

/// Where previews runs roll's own SQL as a project's superuser (masking, the catalog's reads, a
/// subset's roles): pg-control's `SqlAs::Internal`, in process, as rolld's apps run a data copy's.
/// Its session runs as the superuser, checked, with only the catalog's names and no event trigger
/// from connect on. Never the query route: its SQL is the operator's, which on roll's hosted
/// fleet (`tenant_superuser` off) runs as the branch's own role, where [`NO_TRIGGERS`] refuses to
/// go on.
#[derive(Clone)]
pub enum Su {
    Internal(Arc<pg_control::Control>),
    /// A fake pg-control's query route, whose SQL runs as the superuser.
    #[cfg(test)]
    Route,
}

impl Su {
    /// `sql` on endpoint `ep` as the superuser: every statement's result, as the query route
    /// answers it (`{"results": [{"columns", "rows"}]}`).
    pub async fn run(&self, #[cfg_attr(not(test), allow(unused_variables))] api: &Api, ep: &str, sql: &str) -> anyhow::Result<Value> {
        match self {
            Su::Internal(c) => {
                let results = c.query(ep, sql, pg_control::SqlAs::Internal).await.map_err(|e| anyhow::anyhow!("{e}"))?;
                Ok(json!({ "results": results }))
            }
            #[cfg(test)]
            Su::Route => api.post(&format!("/v1/endpoints/{}/query", seg(ep)), json!({ "sql": sql })).await,
        }
    }

    /// [`Su::run`] for SQL that carries a secret (the masks' salt): [`quiet_first`] runs as a
    /// batch of its own on the same session first, so neither the server's log nor
    /// `pg_stat_activity` holds `sql`, whatever the server's admin set. A `SET` in `sql`'s own
    /// batch can't do it: a simple query is logged and shown whole before any of it runs.
    pub async fn run_quiet(&self, #[cfg_attr(not(test), allow(unused_variables))] api: &Api, ep: &str, sql: &str) -> anyhow::Result<Value> {
        match self {
            Su::Internal(c) => {
                let results = c.query_internal_after(ep, &quiet_first(), sql).await.map_err(|e| anyhow::anyhow!("{e}"))?;
                Ok(json!({ "results": results }))
            }
            // In pg-control's order: the session as the superuser (at connect there), then the rest.
            #[cfg(test)]
            Su::Route => api.post(&format!("/v1/endpoints/{}/query", seg(ep)), json!({ "sql": format!("{NO_TRIGGERS}{} {sql}", quiet_first()) })).await,
        }
    }
}

/// What [`Su::run_quiet`] runs first: [`pg_control::roles::QUIET`], and half an hour at most for
/// what follows (a masked table's rewrite).
fn quiet_first() -> String {
    format!("{} SET statement_timeout = '30min';", pg_control::roles::QUIET)
}

/// The last result's rows of an answer of [`Su::run`] or the query route.
pub(super) fn last_rows(v: &Value) -> Vec<Value> {
    v["results"].as_array().and_then(|r| r.last()).and_then(|r| r["rows"].as_array()).cloned().unwrap_or_default()
}

impl Postgres {
    /// A branch of `parent` named `name` (`at`: as the parent was then), with its own role; one
    /// made just before a crash is found and finished instead.
    async fn create(&self, parent: &str, name: &str, mode: Mode, at: Option<i64>) -> anyhow::Result<Branched> {
        self.create_from(parent, None, name, mode, at).await
    }

    /// [`Self::create`] from one of the project's branches (`from`, its id) instead of `main`.
    async fn create_from(&self, parent: &str, from: Option<&str>, name: &str, mode: Mode, at: Option<i64>) -> anyhow::Result<Branched> {
        let (id, has_role) = match self.find(parent, name).await? {
            Some(b) => {
                let id = s(&b["id"]).unwrap_or_default();
                // From before a crash: it may still hold rows, so empty it again (idempotent).
                if mode == Mode::Schema {
                    self.0.post(&format!("/v1/projects/{}/branches/{}/reset", seg(parent), seg(&id)), json!({ "schema_only": true })).await?;
                }
                (id, false)
            }
            None => match self.0.post(&format!("/v1/projects/{}/branches", seg(parent)), json!({ "name": name, "parent": from, "schema_only": mode == Mode::Schema, "app_role": true, "at": at })).await {
                Ok(v) => (s(&v["branch"]["id"]).ok_or_else(|| anyhow::anyhow!("a branch without an id"))?, v["app_connection_uri"].is_string()),
                Err(e) if conflict_is_ours(&e) => {
                    let b = self.find(parent, name).await?.ok_or(e)?;
                    (s(&b["id"]).unwrap_or_default(), false)
                }
                Err(e) => return Err(e),
            },
        };
        // A branch found again (a crash) gets its role now (idempotent).
        if !has_role {
            self.0.post(&format!("/v1/projects/{}/branches/{}/app-role", seg(parent), seg(&id)), json!({})).await?;
        }
        Ok(Branched { r#ref: id, kept: Some(APP_ROLE.into()) })
    }

    async fn find(&self, project: &str, name: &str) -> anyhow::Result<Option<Value>> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(project))).await?;
        Ok(p["branches"].as_array().and_then(|b| b.iter().find(|b| b["name"] == name).cloned()))
    }
}

#[async_trait]
impl Brancher for Postgres {
    fn kind(&self) -> Kind {
        Kind::Postgres
    }

    async fn find(&self, parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        match self.find(parent, name).await {
            Ok(b) => Ok(b.and_then(|b| s(&b["id"]))),
            Err(e) if is_404(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// A copy is a branch of the project (its `parent_id` the preview's branch), named once in it.
    async fn find_snapshot(&self, parent: &str, _from: &str, name: &str) -> anyhow::Result<Option<String>> {
        Brancher::find(self, parent, name).await
    }

    /// `Mode::Schema`: branched, then every user table emptied (`schema_only`). Either way the
    /// branch gets a role of its own for the preview's code (pg-control's `app_role`).
    async fn branch(&self, parent: &str, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        anyhow::ensure!(mode != Mode::Subset, "a subset branch is made with its rules");
        self.create(parent, name, mode, None).await
    }

    /// A structure-only branch (`schema_only`; one found again is emptied again), then the rows
    /// `rules` choose, copied from the branch it was made from (`subset.rs`). Masked after, as a
    /// full copy is, before anything connects.
    async fn subset(&self, parent: &str, name: &str, rules: &roll_previews::settings::SubsetRule, relations: &[roll_previews::settings::Relation]) -> anyhow::Result<Branched> {
        let made = self.create(parent, name, Mode::Schema, None).await?;
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let branches = p["branches"].as_array().cloned().unwrap_or_default();
        let b = branches.iter().find(|b| b["id"] == made.r#ref.as_str()).ok_or_else(|| anyhow::anyhow!("no Postgres branch {}", made.r#ref))?;
        // The rows come from the branch its structure came from, and nowhere else.
        let from = branches.iter().find(|x| !b["parent_id"].is_null() && x["id"] == b["parent_id"]).ok_or_else(|| anyhow::anyhow!("Postgres branch {} has no parent", made.r#ref))?;
        let from_ep = s(&from["endpoint"]["id"]).ok_or_else(|| anyhow::anyhow!("{parent}'s branch {} has no endpoint", s(&from["name"]).unwrap_or_default()))?;
        let to_ep = s(&b["endpoint"]["id"]).ok_or_else(|| anyhow::anyhow!("Postgres branch {} has no endpoint", made.r#ref))?;
        let (Some(from_uri), Some(to_uri)) = (s(&from["connection_uri"]), s(&b["connection_uri"])) else { anyhow::bail!("Postgres branch {} or its parent has no endpoint", made.r#ref) };
        let version = p["pg_version"].as_u64().ok_or_else(|| anyhow::anyhow!("{parent} doesn't say its Postgres version"))? as u32;
        let copied = super::subset::copy(&self.0, &self.1, version, (&from_ep, &from_uri), (&to_ep, &to_uri), rules, relations).await?;
        tracing::info!(project = parent, branch = %made.r#ref, rows = copied.rows, tables = copied.tables, chose_ms = copied.chose_ms, copied_ms = copied.copied_ms, "previews: copied a Postgres subset");
        Ok(made)
    }

    /// The materialized views the subset's parent has populated, refreshed on the branch where
    /// they aren't (its structure came with every view emptied), as the superuser ([`Su`]): each
    /// refreshes as its owner, over the rows as masking left them.
    async fn settle(&self, parent: &str, branch: &str) -> anyhow::Result<()> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let branches = p["branches"].as_array().cloned().unwrap_or_default();
        let b = branches.iter().find(|b| b["id"] == branch).ok_or_else(|| anyhow::anyhow!("no Postgres branch {branch}"))?;
        let from = branches.iter().find(|x| !b["parent_id"].is_null() && x["id"] == b["parent_id"]).ok_or_else(|| anyhow::anyhow!("Postgres branch {branch} has no parent"))?;
        let (Some(from_ep), Some(ep)) = (s(&from["endpoint"]["id"]), s(&b["endpoint"]["id"])) else { anyhow::bail!("Postgres branch {branch} or its parent has no endpoint") };
        let populated: Vec<String> = last_rows(&self.1.run(&self.0, &from_ep, &format!("{NO_TRIGGERS}{POPULATED_SQL}")).await?).iter().filter_map(|r| r[0].as_str().map(str::to_string)).collect();
        if populated.is_empty() {
            return Ok(());
        }
        let list = populated.iter().map(|v| format!("'{}'", v.replace('\'', "''"))).collect::<Vec<_>>().join(", ");
        // Rounds until none refreshes, as one view may read another; then once more, unguarded,
        // so one that still can't is an error.
        let left = format!(
            "SELECT pg_catalog.format('%I.%I', schemaname, matviewname) AS name FROM pg_catalog.pg_matviews \
             WHERE NOT ispopulated AND pg_catalog.format('%I.%I', schemaname, matviewname) = ANY (ARRAY[{list}]::text[]) ORDER BY 1"
        );
        let refresh = format!(
            "{NO_TRIGGERS}DO $roll$ DECLARE v record; done int; BEGIN \
               LOOP done := 0; \
                 FOR v IN {left} LOOP \
                   BEGIN EXECUTE 'REFRESH MATERIALIZED VIEW ' || v.name; done := done + 1; EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END; \
                 END LOOP; \
                 EXIT WHEN done = 0; \
               END LOOP; \
               FOR v IN {left} LOOP EXECUTE 'REFRESH MATERIALIZED VIEW ' || v.name; END LOOP; \
             END $roll$"
        );
        self.1.run(&self.0, &ep, &refresh).await.map(|_| ())
    }

    /// A branch of the preview's own branch (pg-control's `parent`), with a role of its own: an
    /// earlier push's data, copy-on-write.
    async fn snapshot(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<Option<Branched>> {
        self.create_from(parent, Some(branch), name, Mode::Branch, None).await.map(Some)
    }

    fn branches_from_base(&self) -> bool {
        true
    }

    /// The granted locks other sessions hold on the branch's user tables (as the superuser, the
    /// catalog's names only; nothing of the preview's code runs).
    async fn locks(&self, parent: &str, branch: &str) -> anyhow::Result<Vec<(String, String)>> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let b = p["branches"].as_array().and_then(|bs| bs.iter().find(|b| b["id"] == branch).cloned()).ok_or_else(|| anyhow::anyhow!("no Postgres branch {branch}"))?;
        let ep = s(&b["endpoint"]["id"]).ok_or_else(|| anyhow::anyhow!("Postgres branch {branch} has no endpoint"))?;
        let rows = last_rows(&self.1.run(&self.0, &ep, &format!("{NO_TRIGGERS}{LOCKS_SQL}")).await?);
        Ok(rows.iter().filter_map(|r| Some((r[0].as_str()?.to_string(), r[1].as_str()?.to_string()))).take(200).collect())
    }

    /// A branch of `parent` with no role of its own: pg-control gives a branch's role the objects
    /// the superuser owns, so a base with one would keep the tables, and its branches' roles none.
    async fn make_base(&self, parent: &str, name: &str) -> anyhow::Result<Branched> {
        let id = match self.find(parent, name).await? {
            Some(b) => s(&b["id"]).unwrap_or_default(),
            None => match self.0.post(&format!("/v1/projects/{}/branches", seg(parent)), json!({ "name": name, "app_role": false })).await {
                Ok(v) => s(&v["branch"]["id"]).ok_or_else(|| anyhow::anyhow!("a branch without an id"))?,
                Err(e) if conflict_is_ours(&e) => self.find(parent, name).await?.and_then(|b| s(&b["id"])).ok_or(e)?,
                Err(e) => return Err(e),
            },
        };
        Ok(Branched { r#ref: id, kept: None })
    }

    /// A branch of the project's branch `from` (pg-control's `parent`), with a role of its own.
    async fn branch_from(&self, parent: &str, from: &str, name: &str, mode: Mode) -> anyhow::Result<Option<Branched>> {
        self.create_from(parent, Some(from), name, mode, None).await.map(Some)
    }

    /// The project's branches whose parent is `branch`.
    async fn children(&self, parent: &str, branch: &str) -> anyhow::Result<usize> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        Ok(p["branches"].as_array().map_or(0, |bs| bs.iter().filter(|b| b["parent_id"] == branch).count()))
    }

    fn restores(&self) -> bool {
        true
    }

    /// pg-control's reset from another branch (`from`: the restore point): same branch,
    /// endpoint, `DATABASE_URL` and role (made again, same password).
    async fn restore(&self, parent: &str, branch: &str, _kept: Option<&str>, point: &str, _name: &str, _mode: Mode) -> anyhow::Result<Option<PutBack>> {
        self.0.post(&format!("/v1/projects/{}/branches/{}/reset", seg(parent), seg(branch)), json!({ "from": point })).await?;
        Ok(Some(PutBack::Done(Branched { r#ref: branch.to_string(), kept: Some(APP_ROLE.into()) })))
    }

    /// From the parent's history (pg-control's point in time: unix seconds).
    async fn branch_at(&self, parent: &str, name: &str, mode: Mode, at: i64) -> anyhow::Result<Option<Branched>> {
        self.create(parent, name, mode, Some(at)).await.map(Some)
    }

    /// A reset in place can't go back in time: branched again from there instead.
    async fn reset_at(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode, at: i64) -> anyhow::Result<Option<Branched>> {
        self.delete(parent, branch, name).await?;
        self.create(parent, name, mode, Some(at)).await.map(Some)
    }


    /// In place: same branch, endpoint and `DATABASE_URL` (pg-control makes the branch's role
    /// again, same password).
    async fn reset(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        // Its rows are chosen anew: the engine makes it again (`rules_digest`).
        anyhow::ensure!(mode != Mode::Subset, "a subset branch is made again, not reset in place");
        match self.0.post(&format!("/v1/projects/{}/branches/{}/reset", seg(parent), seg(branch)), json!({ "schema_only": mode == Mode::Schema })).await {
            Ok(_) => Ok(Branched { r#ref: branch.to_string(), kept: Some(APP_ROLE.into()) }),
            // Gone (or an older node without the route): branch again.
            Err(e) if is_404(&e) => {
                self.delete(parent, branch, name).await?;
                self.branch(parent, name, mode).await
            }
            Err(e) => Err(e),
        }
    }

    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        let p = match self.0.get(&format!("/v1/projects/{}", seg(parent))).await {
            Ok(p) => p,
            Err(e) if is_404(&e) => return Ok(()),
            Err(e) => return Err(e),
        };
        let Some(b) = p["branches"].as_array().and_then(|bs| bs.iter().find(|b| b["id"] == branch).cloned()) else { return Ok(()) };
        anyhow::ensure!(b["name"] == name && !b["parent_id"].is_null(), "refusing to delete Postgres branch {branch}: it isn't {parent}'s branch {name}");
        self.0.delete(&format!("/v1/projects/{}/branches/{}", seg(parent), seg(branch))).await
    }

    /// A branch from before branch roles: its role, made now.
    async fn credentials(&self, parent: &str, branch: &str, _name: &str) -> anyhow::Result<Option<String>> {
        self.0.post(&format!("/v1/projects/{}/branches/{}/app-role", seg(parent), seg(branch)), json!({})).await?;
        Ok(Some(APP_ROLE.into()))
    }

    /// The branch's endpoint, signed in as the branch's own role (never the project's superuser).
    async fn connect(&self, parent: &str, branch: &str, _kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let b = p["branches"].as_array().and_then(|bs| bs.iter().find(|b| b["id"] == branch).cloned()).ok_or_else(|| anyhow::anyhow!("no Postgres branch {branch}"))?;
        let uri = s(&b["app_connection_uri"]).ok_or_else(|| anyhow::anyhow!("Postgres branch {branch} has no role of its own yet"))?;
        Ok(vec![("DATABASE_URL".into(), uri)])
    }

    /// Evict the branch: its local data directory goes to object storage (a base backup); the
    /// next connection restores it. On ext4 this is what makes an idle Postgres branch cheap.
    async fn idle(&self, parent: &str, branch: &str) -> anyhow::Result<()> {
        match self.0.post(&format!("/v1/projects/{}/branches/{}/evict", seg(parent), seg(branch)), json!({})).await {
            Ok(_) => Ok(()),
            Err(e) if is_404(&e) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Rewrite the masked columns in the branch, in one transaction, then `VACUUM FULL` those
    /// tables so the rows as they were leave the branch's files (`roll_previews::mask`). Run again
    /// it's harmless: masked values stay masked.
    async fn mask(&self, parent: &str, branch: &str, _kept: Option<&str>, columns: &std::collections::BTreeMap<String, String>, relations: &[roll_previews::settings::Relation], salt: &roll_previews::mask::Salt) -> anyhow::Result<()> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let b = p["branches"].as_array().and_then(|bs| bs.iter().find(|b| b["id"] == branch).cloned()).ok_or_else(|| anyhow::anyhow!("no Postgres branch {branch}"))?;
        anyhow::ensure!(!b["parent_id"].is_null(), "refusing to mask {branch}: it isn't a branch of {parent}");
        let ep = s(&b["endpoint"]["id"]).ok_or_else(|| anyhow::anyhow!("Postgres branch {branch} has no endpoint"))?;
        // The foreign keys a masked key's rule is carried along, read on the branch itself (the
        // preview's code has never run in a branch that's masked: it's branched again instead), as
        // the superuser ([`Su`]) with only the catalog's names in reach.
        let keys = last_rows(&self.1.run(&self.0, &ep, &foreign_keys_sql()).await?);
        let mut keys = keys.iter().map(|r| foreign_key(r[0].as_str().unwrap_or_default())).collect::<anyhow::Result<Vec<_>>>()?;
        // And the relations the database doesn't declare, read there the same way: carried along
        // as keys `ON UPDATE NO ACTION` once their tables and columns are there.
        if !relations.is_empty() {
            let rows = last_rows(&self.1.run(&self.0, &ep, &super::relations::sql_inline(&super::relations::input(relations)?)).await?);
            let rows: Vec<String> = rows.iter().map(|r| r[0].as_str().unwrap_or_default().to_string()).collect();
            keys.extend(super::relations::checked(relations, &rows)?.iter().map(super::relations::Checked::foreign_key));
        }
        let plan = roll_previews::mask::postgres(columns, &keys, salt).map_err(|e| anyhow::anyhow!(e))?;
        // Each statement as the superuser ([`Su`], [`NO_TRIGGERS`]), but for `VACUUM`, which can't
        // follow another statement in one query (its session is pinned at connect). The plan keeps
        // its own guard, and switches `session_replication_role` for its transaction (`SET LOCAL`,
        // over this session's). The rewrite holds the salt: quiet ([`Su::run_quiet`]), so no log
        // line or `pg_stat_activity` row holds it; nothing after it does.
        self.1.run_quiet(&self.0, &ep, &format!("{NO_TRIGGERS}{}", plan.update)).await?;
        for v in &plan.after {
            let sql = if v.starts_with("VACUUM") { v.clone() } else { format!("{NO_TRIGGERS}{v}") };
            self.1.run(&self.0, &ep, &sql).await?;
        }
        Ok(())
    }

    /// The parent branch's schema and this one's, from the catalog of each endpoint's `main`
    /// database (`SCHEMA_SQL`). Reading the parent's starts its compute if it sleeps. The branch is
    /// read logged in as its own role (pg-control's `app_role`: its code could have planted
    /// functions a superuser's query would call), the parent as the superuser, both with only the
    /// catalog's names in reach.
    async fn schema(&self, parent: &str, branch: &str) -> anyhow::Result<Option<(Vec<String>, Vec<String>)>> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let branches = p["branches"].as_array().cloned().unwrap_or_default();
        let b = branches.iter().find(|b| b["id"] == branch).ok_or_else(|| anyhow::anyhow!("no Postgres branch {branch}"))?;
        let mut from = branches.iter().find(|x| x["id"] == b["parent_id"]).ok_or_else(|| anyhow::anyhow!("Postgres branch {branch} has no parent"))?;
        // A branch of a masked or seeded base (a seeded one made on a masked one) is compared with
        // the parent the bases were made from, as it is now.
        while from["name"].as_str().is_some_and(|n| n.starts_with(MASK_BASE_PREFIX) || n.starts_with(SEED_BASE_PREFIX)) {
            from = branches.iter().find(|x| x["id"] == from["parent_id"]).ok_or_else(|| anyhow::anyhow!("Postgres branch {branch}'s base has no parent"))?;
        }
        let own = b["app_connection_uri"].is_string();
        Ok(Some((pg_schema_lines(self, s(&from["endpoint"]["id"]), false).await?, pg_schema_lines(self, s(&b["endpoint"]["id"]), own).await?)))
    }

    /// Its tables (as its own role sees them), or one's first rows, read-only, logged in as its own
    /// role (pg-control's `app_role`), never a superuser's session: a view or function the
    /// branch's code made runs with that role's rights only.
    async fn browse(&self, parent: &str, branch: &str, table: Option<&str>) -> anyhow::Result<Option<roll_previews::Browse>> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let b = p["branches"].as_array().and_then(|bs| bs.iter().find(|b| b["id"] == branch).cloned()).ok_or_else(|| anyhow::anyhow!("no Postgres branch {branch}"))?;
        anyhow::ensure!(!b["parent_id"].is_null(), "{branch} isn't a branch of {parent}");
        let ep = s(&b["endpoint"]["id"]).ok_or_else(|| anyhow::anyhow!("Postgres branch {branch} has no endpoint"))?;
        anyhow::ensure!(b["app_connection_uri"].is_string(), "Postgres branch {branch} has no role of its own yet");
        let list = pg_read_as_branch(&self.0, &ep, BROWSE_TABLES_SQL).await?;
        let tables: Vec<roll_previews::BrowseTable> = list["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| Some(roll_previews::BrowseTable { name: r[0].as_str()?.to_string(), rows: r[1].as_str().and_then(|n| n.parse().ok()).unwrap_or(0).max(0) }))
            .collect();
        let Some(table) = table else { return Ok(Some(roll_previews::Browse::Tables { tables })) };
        // Only a table it listed: a name is quoted, never run.
        anyhow::ensure!(tables.iter().any(|t| t.name == table), "no table {table} the branch's role can read");
        let v = pg_read_as_branch(&self.0, &ep, &browse_rows_sql(table).ok_or_else(|| anyhow::anyhow!("{table} isn't schema.table"))?).await?;
        let cell = |c: &Value| c.as_str().map(|s| s.chars().take(200).collect::<String>());
        let mut rows: Vec<Vec<Option<String>>> = v["rows"].as_array().into_iter().flatten().map(|r| r.as_array().into_iter().flatten().map(cell).collect()).collect();
        let more = rows.len() > roll_previews::BROWSE_ROWS;
        rows.truncate(roll_previews::BROWSE_ROWS);
        let columns = v["columns"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(str::to_string)).collect();
        Ok(Some(roll_previews::Browse::Rows { table: table.to_string(), columns, rows, more }))
    }

    /// `sql` on the branch's own endpoint, signed in as its own role (pg-control's `app_role`),
    /// never the superuser: what its code runs as. Its path is the one its code starts with
    /// (`"$user", public`), and pg-control keeps the answer within [`query_body`]'s bound.
    async fn query(&self, parent: &str, branch: &str, sql: &str) -> anyhow::Result<Option<roll_previews::BranchQuery>> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let b = p["branches"].as_array().and_then(|bs| bs.iter().find(|b| b["id"] == branch).cloned()).ok_or_else(|| anyhow::anyhow!("no Postgres branch {branch}"))?;
        anyhow::ensure!(!b["parent_id"].is_null(), "{branch} isn't a branch of {parent}");
        let ep = s(&b["endpoint"]["id"]).ok_or_else(|| anyhow::anyhow!("Postgres branch {branch} has no endpoint"))?;
        anyhow::ensure!(b["app_connection_uri"].is_string(), "Postgres branch {branch} has no role of its own yet");
        let v = match self.0.post(&format!("/v1/endpoints/{}/query", seg(&ep)), query_body(sql)).await {
            Ok(v) => v,
            // Postgres's own word on the SQL (pg-control's 400): the asker's to fix.
            Err(e) if super::status_of(&e) == Some(StatusCode::BAD_REQUEST) => {
                let said = e.downcast_ref::<super::Refused>().map_or_else(|| e.to_string(), |r| r.error.clone());
                return Err(roll_previews::ports::SqlRefused(said).into());
            }
            Err(e) => return Err(e),
        };
        // The first result is the path's `SET`.
        let results = v["results"].as_array().into_iter().flatten().skip(1).filter_map(|r| serde_json::from_value(r.clone()).ok()).collect();
        Ok(Some(roll_previews::BranchQuery { results, cut: v["cut"] == true, took_ms: v["took_ms"].as_u64().unwrap_or(0) }))
    }

    /// The branch's lines alone, as `schema` reads them (as its own role), the parent untouched.
    async fn branch_schema(&self, parent: &str, branch: &str) -> anyhow::Result<Option<Vec<String>>> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let b = p["branches"].as_array().and_then(|bs| bs.iter().find(|b| b["id"] == branch).cloned()).ok_or_else(|| anyhow::anyhow!("no Postgres branch {branch}"))?;
        Ok(Some(pg_schema_lines(self, s(&b["endpoint"]["id"]), b["app_connection_uri"].is_string()).await?))
    }

    /// The parent's table columns (`main`, the branch previews start from), as the superuser
    /// with only the catalog's names in reach, as `schema` reads it, for at most 10 s. A parent
    /// whose compute sleeps isn't woken for it ([`roll_previews::ports::Asleep`]).
    async fn columns(&self, parent: &str, max: usize) -> anyhow::Result<Vec<roll_previews::mask::Column>> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let branches = p["branches"].as_array().cloned().unwrap_or_default();
        let main = branches.iter().find(|b| b["name"] == "main").or_else(|| branches.iter().find(|b| b["parent_id"].is_null())).ok_or_else(|| anyhow::anyhow!("{parent} has no main branch"))?;
        let ep = s(&main["endpoint"]["id"]).ok_or_else(|| anyhow::anyhow!("{parent}'s main branch has no endpoint"))?;
        if main["endpoint"]["state"] != "running" {
            return Err(roll_previews::ports::Asleep.into());
        }
        let rows = last_rows(&self.1.run(&self.0, &ep, &columns_sql(max)).await?);
        Ok(rows.iter().filter_map(|r| column(r[0].as_str()?)).collect())
    }

    /// What a subset's estimate reads of the parent (`subset::stats`): `main`'s statistics, the
    /// branch a subset's rows come from, as [`Self::columns`] reads it. A parent whose compute
    /// sleeps isn't woken for it ([`roll_previews::ports::Asleep`]).
    async fn subset_stats(&self, parent: &str, rules: &roll_previews::settings::SubsetRule, relations: &[roll_previews::settings::Relation]) -> anyhow::Result<Option<roll_previews::subset::Stats>> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let branches = p["branches"].as_array().cloned().unwrap_or_default();
        let main = branches.iter().find(|b| b["name"] == "main").or_else(|| branches.iter().find(|b| b["parent_id"].is_null())).ok_or_else(|| anyhow::anyhow!("{parent} has no main branch"))?;
        let ep = s(&main["endpoint"]["id"]).ok_or_else(|| anyhow::anyhow!("{parent}'s main branch has no endpoint"))?;
        if main["endpoint"]["state"] != "running" {
            return Err(roll_previews::ports::Asleep.into());
        }
        let uri = s(&main["connection_uri"]).ok_or_else(|| anyhow::anyhow!("{parent}'s main branch has no endpoint"))?;
        let version = p["pg_version"].as_u64().ok_or_else(|| anyhow::anyhow!("{parent} doesn't say its Postgres version"))? as u32;
        super::subset::stats(&self.0, &self.1, version, (&ep, &uri), rules, relations).await.map(Some)
    }

    /// [`Self::columns`] on a branch of the parent (one just made from it): read on the branch's
    /// own compute, so a parent that sleeps isn't woken for it.
    async fn branch_columns(&self, parent: &str, branch: &str, _kept: Option<&str>, max: usize) -> anyhow::Result<Vec<roll_previews::mask::Column>> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let b = p["branches"].as_array().and_then(|bs| bs.iter().find(|b| b["id"] == branch).cloned()).ok_or_else(|| anyhow::anyhow!("no Postgres branch {branch}"))?;
        let ep = s(&b["endpoint"]["id"]).ok_or_else(|| anyhow::anyhow!("{branch} has no endpoint"))?;
        let rows = last_rows(&self.1.run(&self.0, &ep, &columns_sql(max)).await?);
        Ok(rows.iter().filter_map(|r| column(r[0].as_str()?)).collect())
    }

    /// A branch's own bytes (its local data directory, else its objects), at Postgres's rates.
    async fn usage(&self, parent: &str, branch: &str) -> anyhow::Result<Usage> {
        let p = self.0.get(&format!("/v1/projects/{}", seg(parent))).await?;
        let u = self.0.get(&format!("/v1/projects/{}/usage?days=1", seg(parent))).await?;
        let price = |k: &str, d: f64| u["pricing"][k].as_f64().unwrap_or(d);
        let b = p["branches"].as_array().and_then(|bs| bs.iter().find(|b| b["id"] == branch).cloned()).unwrap_or(Value::Null);
        let local = b["storage_bytes"].as_i64().unwrap_or(0);
        let objects = b["object_bytes"].as_i64().unwrap_or(0);
        let storage = gb(local) * price("usd_per_gb_month", 0.08) + gb(objects) * price("usd_per_gb_month_s3", 0.023);
        let cu = b["endpoint"]["min_cu"].as_f64().unwrap_or(0.25).max(0.25);
        Ok(Usage { bytes: local.max(objects), storage_usd_month: storage, active_usd_hour: cu * price("usd_per_cu_hour", 0.0408), month_to_date_usd: 0.0 })
    }
}

/// The populated materialized views outside the system's schemas, quoted.
const POPULATED_SQL: &str = r"SELECT pg_catalog.format('%I.%I', schemaname, matviewname) FROM pg_catalog.pg_matviews
 WHERE ispopulated AND schemaname NOT IN ('pg_catalog', 'information_schema') AND schemaname NOT LIKE 'pg\_%' ORDER BY 1";

/// What a Postgres branch's `kept` says: it has a role of its own (pg-control's `app_role`).
const APP_ROLE: &str = r#"{"app_role":true}"#;

/// [`COLUMNS_SQL`] for at most `max` columns, as the superuser ([`NO_TRIGGERS`]: only the
/// catalog's names in reach, whatever role the database sets) and with a 10 s statement timeout.
fn columns_sql(max: usize) -> String {
    format!("{NO_TRIGGERS}SET statement_timeout = '10s'; {COLUMNS_SQL} LIMIT {max}")
}

/// SQL: whether two values that the unique B-tree index `$ix`'s column for attribute `$att` (of
/// its table) calls equal are always the same bytes, the catalog's answer for its operator class
/// (`equalimage`, B-tree support function 4, which deduplication asks too). Only pg_catalog's
/// `btequalimage` (always) and `btvarstrequalimage` (under a deterministic collation) count, and
/// neither is called: anything else (none: `citext`, `numeric`, `float8`; an extension's) is a no.
/// A mask carried along a foreign key needs a yes: `PERSON1` references `Person1` under `citext`,
/// and the two would mask to two values.
macro_rules! byte_equal_sql {
    ($ix:literal, $att:literal) => {
        concat!(
            "coalesce((SELECT ap.amproc = 'pg_catalog.btequalimage'::regproc OR (ap.amproc = 'pg_catalog.btvarstrequalimage'::regproc AND co.collisdeterministic) \
              FROM pg_index i JOIN pg_opclass oc ON oc.oid = (i.indclass::oid[])[array_position(i.indkey::int2[], ",
            $att,
            ")] JOIN pg_am am ON am.oid = oc.opcmethod AND am.amname = 'btree' \
              JOIN pg_amproc ap ON ap.amprocfamily = oc.opcfamily AND ap.amproclefttype = oc.opcintype AND ap.amprocrighttype = oc.opcintype AND ap.amprocnum = 4 \
              LEFT JOIN pg_collation co ON co.oid = (i.indcollation::oid[])[array_position(i.indkey::int2[], ",
            $att,
            ")] WHERE i.indexrelid = ",
            $ix,
            "), false)"
        )
    };
}

/// [`FOREIGN_KEYS_SQL`] as the superuser ([`NO_TRIGGERS`]) for at most 10 s.
fn foreign_keys_sql() -> String {
    format!("{NO_TRIGGERS}SET statement_timeout = '10s'; {FOREIGN_KEYS_SQL}")
}

/// One row of [`FOREIGN_KEYS_SQL`].
fn foreign_key(row: &str) -> anyhow::Result<roll_previews::mask::ForeignKey> {
    serde_json::from_str(row).map_err(|e| anyhow::anyhow!("a foreign key as the branch's catalog has it: {e}"))
}

/// Every foreign key of the database (as declared: a partition's copies of its table's left
/// out), one JSON object each, as `roll_previews::mask::ForeignKey` reads it: masking carries a
/// key's rule to the columns that reference it. `references` is the referenced table, then each
/// table it's a partition or an inheritance child of, upward (a rule on one of those rewrites it).
/// `byte_equal`, pair by pair: [`byte_equal_sql`].
const FOREIGN_KEYS_SQL: &str = concat!(
    r"
SELECT json_build_object(
  'name', k.conname,
  'table', json_build_array(s.nspname, c.relname),
  'columns', ARRAY(SELECT a.attname FROM unnest(k.conkey) WITH ORDINALITY AS u (n, i) JOIN pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = u.n ORDER BY u.i),
  'references', ARRAY(WITH RECURSIVE up (rel, depth) AS (SELECT k.confrelid, 0 UNION SELECT i.inhparent, up.depth + 1 FROM up JOIN pg_inherits i ON i.inhrelid = up.rel)
                      SELECT json_build_array(us.nspname, uc.relname) FROM up JOIN pg_class uc ON uc.oid = up.rel JOIN pg_namespace us ON us.oid = uc.relnamespace ORDER BY up.depth, uc.oid),
  'referenced', ARRAY(SELECT a.attname FROM unnest(k.confkey) WITH ORDINALITY AS u (n, i) JOIN pg_attribute a ON a.attrelid = k.confrelid AND a.attnum = u.n ORDER BY u.i),
  'byte_equal', ARRAY(SELECT ",
    byte_equal_sql!("k.conindid", "u.n"),
    r" FROM unnest(k.confkey) WITH ORDINALITY AS u (n, o) ORDER BY u.o),
  'on_update', k.confupdtype,
  'enforced', coalesce((to_jsonb(k) ->> 'conenforced')::boolean, true))::text
FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid JOIN pg_namespace s ON s.oid = c.relnamespace
WHERE k.contype = 'f' AND k.conparentid = 0
ORDER BY s.nspname, c.relname, k.conname"
);

/// One row of [`COLUMNS_SQL`].
fn column(row: &str) -> Option<roll_previews::mask::Column> {
    use roll_previews::mask::Takes;
    let c: Value = serde_json::from_str(row).ok()?;
    let takes = match c["takes"].as_str()? {
        "any" => Takes::Any,
        "null" => Takes::Null,
        _ => Takes::Nothing,
    };
    let carries = c["carries"].as_array().into_iter().flatten().filter_map(s).collect();
    Some(roll_previews::mask::Column { path: s(&c["path"])?, r#type: s(&c["type"]), not_null: c["not_null"] == true, unique: c["unique"] == true, takes, carries, dotted: c["dotted"] == true })
}

/// The user's tables' columns (a partitioned table's, not each partition's), one JSON object
/// each (`{path, type, not_null, unique, takes, dotted}`), for mask suggestions and what's masked
/// by default: what a mask may write into each without failing (`roll_previews::mask::Takes`). A
/// name with a dot in it can't be named by a mask (`schema.table.column`): such a column is
/// `dotted`, its path's dots in a name as `_` (`roll_previews::mask::Column::dotted`), never left
/// out, so one that looks like people's data fails what's masked by default closed. A generated
/// or `GENERATED ALWAYS` identity column can't be written, so it's left out. What holds a column
/// is read across its table's partitions (by name):
/// - `none` (nothing): a CHECK, an exclusion constraint, a unique index's expression or
///   predicate, a partition key, a domain with constraints; and a key that a foreign key `ON
///   UPDATE SET NULL` or `SET DEFAULT` points at, or one whose referencing column wouldn't take
///   the rule it carries there (another type, or held by one of these), or whose equality isn't
///   byte equality ([`byte_equal_sql`]: the rule it carries wouldn't match);
/// - `null` (only a null): a foreign key's own column, an array, a range, an enum, a composite;
/// - `unique`: a unique index's column; `nnd`: one `NULLS NOT DISTINCT` (a null fails too).
///
/// `carries`: the columns a rule on it is carried to (`roll_previews::mask::ForeignKey`), or that
/// a cascade rewrites with it: those of the foreign keys that point at it.
const COLUMNS_SQL: &str = concat!(
    r"
WITH tbl AS MATERIALIZED (
  SELECT c.oid, s.nspname, c.relname FROM pg_class c JOIN pg_namespace s ON s.oid = c.relnamespace
   WHERE c.relkind IN ('r', 'p') AND NOT c.relispartition
     AND s.nspname NOT IN ('pg_catalog', 'information_schema') AND s.nspname NOT LIKE 'pg\_%'),
tree AS (SELECT oid AS top, oid AS rel FROM tbl UNION SELECT tbl.oid, t.relid FROM tbl, pg_partition_tree(tbl.oid) t),
own (rel, k, how) AS (
  SELECT conrelid, k, CASE contype WHEN 'f' THEN 'null' ELSE 'none' END FROM pg_constraint, unnest(conkey) k WHERE contype IN ('f', 'c', 'x')
  UNION ALL SELECT i.indrelid, k, CASE WHEN to_jsonb(i) ->> 'indnullsnotdistinct' = 'true' THEN 'nnd' ELSE 'unique' END
    FROM pg_index i, unnest(i.indkey::int2[]) k WHERE i.indisunique AND k > 0
  UNION ALL SELECT i.indrelid, a.attnum, 'none' FROM pg_index i JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum > 0
    WHERE (i.indisunique OR i.indisexclusion) AND concat(i.indexprs::text, i.indpred::text) ~ (':varattno ' || a.attnum || ' ')
  UNION ALL SELECT p.partrelid, k, 'none' FROM pg_partitioned_table p, unnest(p.partattrs::int2[]) k WHERE k > 0
  UNION ALL SELECT p.partrelid, a.attnum, 'none' FROM pg_partitioned_table p JOIN pg_attribute a ON a.attrelid = p.partrelid AND a.attnum > 0
    WHERE p.partexprs::text ~ (':varattno ' || a.attnum || ' ')),
pairs AS (
  SELECT k.conrelid, k.confrelid, k.confupdtype, u.fk, u.pk, k.conindid FROM pg_constraint k, unnest(k.conkey, k.confkey) AS u (fk, pk) WHERE k.contype = 'f' AND k.conparentid = 0),
held (rel, k, how) AS (
  SELECT * FROM own
  UNION ALL SELECT p.confrelid, p.pk, 'none' FROM pairs p JOIN pg_attribute fa ON fa.attrelid = p.conrelid AND fa.attnum = p.fk JOIN pg_attribute pa ON pa.attrelid = p.confrelid AND pa.attnum = p.pk
    WHERE p.confupdtype IN ('n', 'd') OR (fa.atttypid, fa.atttypmod) <> (pa.atttypid, pa.atttypmod)
       OR EXISTS (SELECT 1 FROM own o WHERE o.rel = p.conrelid AND o.k = p.fk AND o.how = 'none')
       OR (p.confupdtype IN ('a', 'r') AND NOT ",
    byte_equal_sql!("p.conindid", "p.pk"),
    r")),
hows AS (
  SELECT tree.top, ca.attname, array_agg(held.how) AS hows FROM tree JOIN held ON held.rel = tree.rel
    JOIN pg_attribute ca ON ca.attrelid = held.rel AND ca.attnum = held.k GROUP BY 1, 2)
SELECT json_build_object('path', replace(tbl.nspname, '.', '_') || '.' || replace(tbl.relname, '.', '_') || '.' || replace(a.attname, '.', '_'),
       'dotted', strpos(tbl.nspname || tbl.relname || a.attname, '.') > 0, 'type', format_type(a.atttypid, a.atttypmod),
       'not_null', a.attnotnull OR 'nnd' = ANY (h.hows), 'unique', coalesce(h.hows && ARRAY['unique', 'nnd'], false),
       'takes', CASE WHEN 'none' = ANY (h.hows) OR t.typtype = 'd' AND (t.typnotnull OR EXISTS (SELECT 1 FROM pg_constraint d WHERE d.contypid = t.oid)) THEN 'nothing'
                     WHEN 'null' = ANY (h.hows) OR t.typcategory = 'A' OR t.typtype <> 'b' THEN 'null' ELSE 'any' END,
       'carries', ARRAY(SELECT DISTINCT rs.nspname || '.' || rc.relname || '.' || ra.attname FROM tree tr
                          JOIN pg_attribute ka ON ka.attrelid = tr.rel AND ka.attname = a.attname JOIN pairs p ON p.confrelid = tr.rel AND p.pk = ka.attnum
                          JOIN pg_attribute ra ON ra.attrelid = p.conrelid AND ra.attnum = p.fk JOIN pg_class rc ON rc.oid = p.conrelid JOIN pg_namespace rs ON rs.oid = rc.relnamespace
                         WHERE tr.top = tbl.oid AND p.confupdtype IN ('a', 'r', 'c') ORDER BY 1))::text
  FROM tbl JOIN pg_attribute a ON a.attrelid = tbl.oid JOIN pg_type t ON t.oid = a.atttypid
  LEFT JOIN hows h ON h.top = tbl.oid AND h.attname = a.attname
 WHERE a.attnum > 0 AND NOT a.attisdropped AND a.attgenerated = '' AND a.attidentity <> 'a'
 ORDER BY tbl.nspname, tbl.relname, a.attnum"
);

/// One line per object in the user's schemas, for `roll_previews::schema::diff`: tables, views,
/// sequences, columns (type, nullability, default), indexes, constraints, enums, functions and
/// extensions.
const SCHEMA_SQL: &str = r"
WITH s AS (SELECT oid, nspname FROM pg_namespace WHERE nspname NOT IN ('pg_catalog', 'information_schema') AND nspname NOT LIKE 'pg\_%')
SELECT line FROM (
  SELECT format('%s %I.%I', CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' WHEN 'S' THEN 'sequence' WHEN 'f' THEN 'foreign table' ELSE 'table' END, s.nspname, c.relname) AS line
    FROM pg_class c JOIN s ON s.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
  UNION ALL
  SELECT format('%s %I.%I.%I %s%s%s', CASE WHEN c.relkind IN ('v', 'm') THEN 'view column' ELSE 'column' END, s.nspname, c.relname, a.attname, format_type(a.atttypid, a.atttypmod),
                CASE WHEN a.attnotnull THEN ' not null' ELSE '' END, coalesce(' default ' || pg_get_expr(d.adbin, d.adrelid), ''))
    FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN s ON s.oid = c.relnamespace
    LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
    WHERE a.attnum > 0 AND NOT a.attisdropped AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
  UNION ALL
  SELECT format('index %s', pg_get_indexdef(i.indexrelid))
    FROM pg_index i JOIN pg_class ci ON ci.oid = i.indexrelid JOIN s ON s.oid = ci.relnamespace
  UNION ALL
  SELECT format('constraint %I on %I.%I %s', k.conname, s.nspname, c.relname, pg_get_constraintdef(k.oid))
    FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid JOIN s ON s.oid = c.relnamespace
  UNION ALL
  SELECT format('type %I.%I enum (%s)', s.nspname, t.typname, (SELECT string_agg(quote_literal(e.enumlabel), ', ' ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid = t.oid))
    FROM pg_type t JOIN s ON s.oid = t.typnamespace WHERE t.typtype = 'e'
  UNION ALL
  SELECT format('function %I.%I(%s) returns %s', s.nspname, p.proname, pg_get_function_identity_arguments(p.oid), coalesce(pg_get_function_result(p.oid), 'nothing'))
    FROM pg_proc p JOIN s ON s.oid = p.pronamespace
  UNION ALL
  SELECT format('extension %I %s', e.extname, e.extversion) FROM pg_extension e
) x ORDER BY line";

/// The granted locks other sessions hold on user tables, `(schema.table, mode)`.
const LOCKS_SQL: &str = r"SELECT format('%I.%I', n.nspname, c.relname), l.mode
  FROM pg_locks l JOIN pg_class c ON c.oid = l.relation JOIN pg_namespace n ON n.oid = c.relnamespace
  WHERE l.granted AND l.pid <> pg_backend_pid() AND c.relkind IN ('r', 'p', 'm')
    AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\_%'";

// ── Redis ──

pub struct Redis(pub Api);

#[async_trait]
impl Brancher for Redis {
    fn kind(&self) -> Kind {
        Kind::Redis
    }

    async fn find(&self, parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        let d = match self.0.get(&format!("/v1/redis/databases/{}", seg(name))).await {
            Ok(d) => d,
            Err(e) if is_404(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let parent_id = self.0.get(&format!("/v1/redis/databases/{}", seg(parent))).await.map(|p| p["id"].clone()).unwrap_or(Value::Null);
        Ok((d["parent_id"] == parent_id && !parent_id.is_null()).then(|| s(&d["id"])).flatten())
    }

    async fn branch(&self, parent: &str, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        anyhow::ensure!(mode == Mode::Branch, "a Redis branch can't be structure-only");
        match self.0.post(&format!("/v1/redis/databases/{}/branches", seg(parent)), json!({ "name": name })).await {
            Ok(v) => Ok(Branched::plain(s(&v["id"]).ok_or_else(|| anyhow::anyhow!("a database without an id"))?)),
            Err(e) if conflict_is_ours(&e) => {
                // Names are global: the database named `name` is ours only if it's the parent's.
                let d = self.0.get(&format!("/v1/redis/databases/{}", seg(name))).await?;
                let parent_id = self.0.get(&format!("/v1/redis/databases/{}", seg(parent))).await?["id"].clone();
                anyhow::ensure!(d["parent_id"] == parent_id, "a Redis database named {name} exists and isn't a branch of {parent}");
                Ok(Branched::plain(s(&d["id"]).unwrap_or_default()))
            }
            Err(e) => Err(e),
        }
    }

    async fn reset(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        self.delete(parent, branch, name).await?;
        self.branch(parent, name, mode).await
    }

    /// From the parent's history (`at`, unix seconds; redis-control keeps 7 days by default).
    async fn branch_at(&self, parent: &str, name: &str, mode: Mode, at: i64) -> anyhow::Result<Option<Branched>> {
        anyhow::ensure!(mode == Mode::Branch, "a Redis branch can't be structure-only");
        let v = self.0.post(&format!("/v1/redis/databases/{}/branches", seg(parent)), json!({ "name": name, "at": at })).await?;
        Ok(Some(Branched::plain(s(&v["id"]).ok_or_else(|| anyhow::anyhow!("a database without an id"))?)))
    }

    /// A new branch of the parent as it was then (a Redis reset is a new database anyway).
    async fn reset_at(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode, at: i64) -> anyhow::Result<Option<Branched>> {
        self.delete(parent, branch, name).await?;
        self.branch_at(parent, name, mode, at).await
    }

    /// A branch of the preview's own branch (an earlier push's data, a restore point), cut at a
    /// whole second, `parent_at`: what [`Self::restore`] puts the branch back to. redis-control
    /// branches any database, and keeps a parent's history while its branches use it.
    async fn snapshot(&self, _parent: &str, branch: &str, name: &str) -> anyhow::Result<Option<Branched>> {
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
        match self.0.post(&format!("/v1/redis/databases/{}/branches", seg(branch)), json!({ "name": name, "at": at })).await {
            Ok(v) => Ok(Some(Branched::plain(s(&v["id"]).ok_or_else(|| anyhow::anyhow!("a database without an id"))?))),
            Err(e) if conflict_is_ours(&e) => self.branch(branch, name, Mode::Branch).await.map(Some),
            Err(e) => Err(e),
        }
    }

    fn restores(&self) -> bool {
        true
    }

    fn points_need_their_branch(&self) -> bool {
        true
    }

    /// In place, from the branch's own history (Redis's point-in-time restore, within its
    /// `history_retention_s`): back to the second its point was cut at, the point's `parent_at`.
    /// Same id, URL and password; clients are disconnected, and the replaced state is archived by
    /// redis-control. Only a point that's this branch's own.
    async fn restore(&self, _parent: &str, branch: &str, _kept: Option<&str>, point: &str, _name: &str, _mode: Mode) -> anyhow::Result<Option<PutBack>> {
        let (p, b) = (self.0.get(&format!("/v1/redis/databases/{}", seg(point))).await?, self.0.get(&format!("/v1/redis/databases/{}", seg(branch))).await?);
        anyhow::ensure!(!b["id"].is_null() && p["parent_id"] == b["id"], "restore point {point} isn't a copy of Redis database {branch}");
        let at = p["parent_at"].as_i64().ok_or_else(|| anyhow::anyhow!("restore point {point} says no time"))?;
        self.0.post(&format!("/v1/redis/databases/{}/restore", seg(branch)), json!({ "at": at })).await?;
        Ok(Some(PutBack::Done(Branched::plain(branch))))
    }

    /// Its parent is the preview's branch it was copied from (gone after a reset: the guard then
    /// reads the copy's own `parent_id`).
    async fn delete_snapshot(&self, _parent: &str, from: &str, snapshot: &str, _kept: Option<&str>, name: &str) -> anyhow::Result<()> {
        self.delete(from, snapshot, name).await
    }

    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        let d = match self.0.get(&format!("/v1/redis/databases/{}", seg(branch))).await {
            Ok(d) => d,
            Err(e) if is_404(&e) => return Ok(()),
            Err(e) => return Err(e),
        };
        let parent_id = match self.0.get(&format!("/v1/redis/databases/{}", seg(parent))).await {
            Ok(p) => p["id"].clone(),
            // The parent is gone: the branch still must carry our name.
            Err(e) if is_404(&e) => d["parent_id"].clone(),
            Err(e) => return Err(e),
        };
        anyhow::ensure!(d["name"] == name && d["parent_id"] == parent_id && !parent_id.is_null(), "refusing to delete Redis database {branch}: it isn't {parent}'s branch {name}");
        self.0.delete(&format!("/v1/redis/databases/{}", seg(branch))).await
    }

    async fn connect(&self, _parent: &str, branch: &str, _kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let d = self.0.get(&format!("/v1/redis/databases/{}", seg(branch))).await?;
        let mut v = vec![("REDIS_URL".into(), s(&d["redis_url"]).ok_or_else(|| anyhow::anyhow!("no redis_url"))?)];
        // Its HTTP API too (Upstash's REST names, as roll apps' link gives them).
        if let Some(u) = s(&d["rest_url"]) {
            v.push(("REDIS_REST_URL".into(), u));
            v.push(("REDIS_REST_TOKEN".into(), s(&d["rest_token"]).unwrap_or_default()));
        }
        Ok(v)
    }

    async fn usage(&self, _parent: &str, branch: &str) -> anyhow::Result<Usage> {
        let u = self.0.get(&format!("/v1/redis/databases/{}/usage?days=30", seg(branch))).await?;
        let d = self.0.get(&format!("/v1/redis/databases/{}", seg(branch))).await?;
        let bytes = u["storage_bytes"].as_i64().unwrap_or(0);
        let mb = d["max_memory_mb"].as_f64().unwrap_or(256.0);
        Ok(Usage {
            bytes,
            storage_usd_month: gb(bytes) * 0.023,
            // Memory is billed while loaded: a busy preview fills it up to its peak.
            active_usd_hour: (bytes as f64 / (1u64 << 30) as f64).max(mb.min(64.0) / 1024.0) * 0.0067,
            month_to_date_usd: u["cost"]["total_usd"].as_f64().unwrap_or(0.0),
        })
    }
}

// ── NoSQL ──

/// A preview's branch has logins of its own: the preview's password opens the branch, and nothing else.
/// One made before branches had them keeps the password its services run with until it's reset.
pub struct Nosql(pub Api);

impl Nosql {
    /// Branch `d`, given logins of its own where it still opens with its parent's.
    async fn own(&self, d: &Value) -> anyhow::Result<Branched> {
        let id = s(&d["id"]).ok_or_else(|| anyhow::anyhow!("a database without an id"))?;
        let given;
        let d = if d.get("own_logins_at").is_some_and(Value::is_null) {
            given = self.0.post(&format!("/v1/nosql/databases/{}/password", seg(&id)), json!({ "own_logins": true })).await?;
            &given
        } else {
            d
        };
        // A server from before them says nothing about them: the preview's next pass asks again.
        anyhow::ensure!(d["own_logins_at"].is_i64(), "NoSQL database {id} has no login of its own yet");
        Ok(Branched::plain(id))
    }

    /// [`Nosql::own`] of a branch that was reset, whose services are started again after it. A server
    /// from before them leaves it as it was.
    async fn own_from_now(&self, branch: &str) -> anyhow::Result<Branched> {
        let d = self.0.get(&format!("/v1/nosql/databases/{}", seg(branch))).await?;
        if d.get("own_logins_at").is_some_and(Value::is_null) {
            self.own(&d).await?;
        }
        Ok(Branched::plain(branch))
    }
}

#[async_trait]
impl Brancher for Nosql {
    fn kind(&self) -> Kind {
        Kind::Nosql
    }

    async fn find(&self, parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        let d = match self.0.get(&format!("/v1/nosql/databases/{}", seg(name))).await {
            Ok(d) => d,
            Err(e) if is_404(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let parent_id = self.0.get(&format!("/v1/nosql/databases/{}", seg(parent))).await.map(|p| p["id"].clone()).unwrap_or(Value::Null);
        Ok((d["parent_id"] == parent_id && !parent_id.is_null()).then(|| s(&d["id"])).flatten())
    }

    /// From the parent's history (`at`, unix seconds).
    async fn branch_at(&self, parent: &str, name: &str, mode: Mode, at: i64) -> anyhow::Result<Option<Branched>> {
        let v = self.0.post(&format!("/v1/nosql/databases/{}/branches", seg(parent)), json!({ "name": name, "schema_only": mode == Mode::Schema, "at": at, "own_logins": true })).await?;
        self.own(&v).await.map(Some)
    }

    /// In place, to the parent as it was then (same id, endpoint and credentials).
    async fn reset_at(&self, _parent: &str, branch: &str, _kept: Option<&str>, _name: &str, _mode: Mode, at: i64) -> anyhow::Result<Option<Branched>> {
        self.0.post(&format!("/v1/nosql/databases/{}/reset", seg(branch)), json!({ "at": at })).await?;
        self.own_from_now(branch).await.map(Some)
    }

    async fn branch(&self, parent: &str, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        let path = format!("/v1/nosql/databases/{}/branches", seg(parent));
        let body = json!({ "name": name, "schema_only": mode == Mode::Schema, "own_logins": true });
        match self.0.post(&path, body.clone()).await {
            Ok(v) => self.own(&v).await,
            Err(e) if conflict_is_ours(&e) => {
                let d = self.0.get(&format!("/v1/nosql/databases/{}", seg(name))).await?;
                let parent_id = self.0.get(&format!("/v1/nosql/databases/{}", seg(parent))).await?["id"].clone();
                anyhow::ensure!(d["parent_id"] == parent_id, "a NoSQL database named {name} exists and isn't a branch of {parent}");
                // From before a crash, so nobody has it yet. Where only the structure is asked for, or
                // that's what it holds, it's made again: the rules may have changed since.
                if mode == Mode::Schema || d["schema_only"] == true {
                    self.delete(parent, &s(&d["id"]).unwrap_or_default(), name).await?;
                    return self.own(&self.0.post(&path, body).await?).await;
                }
                self.own(&d).await
            }
            Err(e) => Err(e),
        }
    }

    /// Merge masks onto the branch's own policy (inherited from its parent at branching).
    async fn mask(&self, _parent: &str, branch: &str, _kept: Option<&str>, columns: &std::collections::BTreeMap<String, String>, _relations: &[roll_previews::settings::Relation], _salt: &roll_previews::mask::Salt) -> anyhow::Result<()> {
        let d = self.0.get(&format!("/v1/nosql/databases/{}", seg(branch))).await?;
        let mut policy = d["masking"].as_object().cloned().unwrap_or_default();
        for (col, f) in columns {
            policy.insert(col.clone(), json!(f));
        }
        self.0.call(Method::PATCH, &format!("/v1/nosql/databases/{}", seg(branch)), Some(json!({ "masking": policy }))).await.map(|_| ())
    }

    async fn mask_problems(&self, parent: &str, columns: &std::collections::BTreeMap<String, String>) -> anyhow::Result<Vec<String>> {
        let schema = self.0.get(&format!("/v1/nosql/databases/{}/schema", seg(parent))).await?;
        Ok(roll_previews::mask::nosql_key_masks(&schema, columns))
    }

    async fn hide_as_parent(&self, parent: &str, columns: &mut std::collections::BTreeMap<String, String>) -> anyhow::Result<Vec<String>> {
        let p = self.0.get(&format!("/v1/nosql/databases/{}", seg(parent))).await?;
        let theirs = p["masking"].as_object().cloned().ok_or_else(|| anyhow::anyhow!("NoSQL database {parent} doesn't say what it masks"))?;
        let mut all = columns.iter().map(|(c, f)| (c.clone(), json!(f))).collect();
        let kept = nosql_control::store::hide_too(&mut all, theirs);
        *columns = all.into_iter().filter_map(|(c, f)| s(&f).map(|f| (c, f))).collect();
        Ok(kept)
    }

    /// The parent's columns that can be masked (not a key's: `mask::nosql_columns`).
    async fn columns(&self, parent: &str, max: usize) -> anyhow::Result<Vec<roll_previews::mask::Column>> {
        let schema = self.0.get(&format!("/v1/nosql/databases/{}/schema", seg(parent))).await?;
        Ok(roll_previews::mask::nosql_columns(&schema, max))
    }

    /// NoSQL resets in place: same id, endpoint and credentials.
    async fn reset(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        match self.0.post(&format!("/v1/nosql/databases/{}/reset", seg(branch)), json!({})).await {
            Ok(_) => self.own_from_now(branch).await,
            Err(e) if is_404(&e) => self.branch(parent, name, mode).await,
            Err(e) => Err(e),
        }
    }

    /// A branch of the preview's own database (an earlier push's data, a restore point), cut at
    /// a whole second, `parent_at`: what [`Self::restore`] puts the branch back to. It opens with
    /// the preview's logins, which the same people have. A NoSQL branch
    /// inherits its parent's masking policy, so the copy reads masked as the preview's branch does
    /// (and goes when the rules change).
    async fn snapshot(&self, _parent: &str, branch: &str, name: &str) -> anyhow::Result<Option<Branched>> {
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
        let body = json!({ "name": name, "at": at });
        match self.0.post(&format!("/v1/nosql/databases/{}/branches", seg(branch)), body).await {
            Ok(v) => Ok(Some(Branched::plain(s(&v["id"]).ok_or_else(|| anyhow::anyhow!("a database without an id"))?))),
            Err(e) if conflict_is_ours(&e) => self.branch(branch, name, Mode::Branch).await.map(Some),
            Err(e) => Err(e),
        }
    }

    fn restores(&self) -> bool {
        true
    }

    fn points_need_their_branch(&self) -> bool {
        true
    }

    /// In place, from the branch's own history (NoSQL's point-in-time restore, kept 7 days): back
    /// to the second its point was cut at, the point's `parent_at`. Same id, endpoint and
    /// credentials; the replaced state is archived by NoSQL. Only a point that's this branch's own.
    async fn restore(&self, _parent: &str, branch: &str, _kept: Option<&str>, point: &str, _name: &str, _mode: Mode) -> anyhow::Result<Option<PutBack>> {
        let (p, b) = (self.0.get(&format!("/v1/nosql/databases/{}", seg(point))).await?, self.0.get(&format!("/v1/nosql/databases/{}", seg(branch))).await?);
        anyhow::ensure!(!b["id"].is_null() && p["parent_id"] == b["id"], "restore point {point} isn't a copy of NoSQL database {branch}");
        let at = p["parent_at"].as_i64().ok_or_else(|| anyhow::anyhow!("restore point {point} says no time"))?;
        self.0.post(&format!("/v1/nosql/databases/{}/restore", seg(branch)), json!({ "at": at })).await?;
        Ok(Some(PutBack::Done(Branched::plain(branch))))
    }

    async fn delete_snapshot(&self, _parent: &str, from: &str, snapshot: &str, _kept: Option<&str>, name: &str) -> anyhow::Result<()> {
        self.delete(from, snapshot, name).await
    }

    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        let d = match self.0.get(&format!("/v1/nosql/databases/{}", seg(branch))).await {
            Ok(d) => d,
            Err(e) if is_404(&e) => return Ok(()),
            Err(e) => return Err(e),
        };
        let parent_id = match self.0.get(&format!("/v1/nosql/databases/{}", seg(parent))).await {
            Ok(p) => p["id"].clone(),
            Err(e) if is_404(&e) => d["parent_id"].clone(),
            Err(e) => return Err(e),
        };
        anyhow::ensure!(d["name"] == name && d["parent_id"] == parent_id && !parent_id.is_null(), "refusing to delete NoSQL database {branch}: it isn't {parent}'s branch {name}");
        self.0.delete(&format!("/v1/nosql/databases/{}", seg(branch))).await
    }

    async fn connect(&self, _parent: &str, branch: &str, _kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let d = self.0.get(&format!("/v1/nosql/databases/{}", seg(branch))).await?;
        let mut v = vec![
            ("CASSANDRA_CONTACT_POINTS".into(), s(&d["endpoints"]["cql"]).unwrap_or_default()),
            ("CASSANDRA_USERNAME".into(), s(&d["credentials"]["username"]).unwrap_or_default()),
            ("CASSANDRA_PASSWORD".into(), s(&d["credentials"]["password"]).unwrap_or_default()),
        ];
        if let Some(dc) = s(&d["datacenter"]) {
            v.push(("CASSANDRA_LOCAL_DATACENTER".into(), dc));
        }
        Ok(v)
    }

    async fn usage(&self, _parent: &str, branch: &str) -> anyhow::Result<Usage> {
        let u = self.0.get(&format!("/v1/nosql/databases/{}/usage?days=30", seg(branch))).await?;
        let bytes = u["storage_bytes"].as_i64().unwrap_or(0);
        Ok(Usage { bytes, storage_usd_month: gb(bytes) * 0.023, active_usd_hour: 0.0, month_to_date_usd: u["cost"]["total_usd"].as_f64().unwrap_or(0.0) })
    }
}

// ── Storage buckets: a copy-on-write branch plus a write key scoped to it ──

pub struct Bucket(pub Api);

impl Bucket {
    /// A fresh write key for the branch only (the secret is shown once, so it's kept).
    async fn key(&self, bucket: &str) -> anyhow::Result<String> {
        let k = self.0.post("/v1/storage/keys", json!({ "name": bucket, "permission": "write", "buckets": [bucket] })).await?;
        let info = self.0.get("/v1/storage").await.unwrap_or(Value::Null);
        Ok(json!({
            "S3_BUCKET": bucket,
            "AWS_ENDPOINT_URL_S3": info["endpoint"],
            "AWS_REGION": info["region"],
            "AWS_ACCESS_KEY_ID": k["id"],
            "AWS_SECRET_ACCESS_KEY": k["secret_access_key"],
        })
        .to_string())
    }

    /// Every key minted for the branch.
    async fn drop_keys(&self, bucket: &str) -> anyhow::Result<()> {
        let keys = self.0.get("/v1/storage/keys").await?;
        for k in keys.as_array().into_iter().flatten() {
            if k["name"] == bucket && k["buckets"].as_array().is_some_and(|b| b.len() == 1 && b[0] == bucket) {
                self.0.delete(&format!("/v1/storage/keys/{}", seg(k["id"].as_str().unwrap_or_default()))).await?;
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Brancher for Bucket {
    fn kind(&self) -> Kind {
        Kind::Bucket
    }

    async fn find(&self, parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        let child = bucket_name(parent, name);
        match self.0.get(&format!("/v1/storage/buckets/{}", seg(&child))).await {
            Ok(b) if b["parent"]["name"] == parent => Ok(Some(child)),
            Ok(_) => Ok(None),
            Err(e) if is_404(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn branch(&self, parent: &str, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        anyhow::ensure!(mode == Mode::Branch, "a bucket branch can't be structure-only");
        // Bucket names are global: the parent's name keeps it readable, the preview's makes it
        // unique (63 characters at most).
        let child = bucket_name(parent, name);
        match self.0.post(&format!("/v1/storage/buckets/{}/branches", seg(parent)), json!({ "name": child })).await {
            Ok(_) => {}
            Err(e) if conflict_is_ours(&e) => {
                let b = self.0.get(&format!("/v1/storage/buckets/{}", seg(&child))).await?;
                anyhow::ensure!(b["parent"]["name"] == parent, "a bucket named {child} exists and isn't a branch of {parent}");
            }
            Err(e) => return Err(e),
        }
        // A key from before a crash can't be read back: replace it.
        self.drop_keys(&child).await?;
        Ok(Branched { r#ref: child.clone(), kept: Some(self.key(&child).await?) })
    }

    async fn reset(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        self.delete(parent, branch, name).await?;
        self.branch(parent, name, mode).await
    }

    /// A branch of the preview's branch bucket (reads resolve through every ancestor), with a
    /// key of its own: an earlier push's files as its head left them. roll storage refuses to
    /// delete a bucket with branches, so copies always go first (eviction, reset, teardown).
    async fn snapshot(&self, _parent: &str, branch: &str, name: &str) -> anyhow::Result<Option<Branched>> {
        self.branch(branch, name, Mode::Branch).await.map(Some)
    }

    async fn delete_snapshot(&self, _parent: &str, from: &str, snapshot: &str, _kept: Option<&str>, name: &str) -> anyhow::Result<()> {
        self.delete(from, snapshot, name).await
    }

    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(branch == bucket_name(parent, name) && branch != parent, "refusing to delete bucket {branch}: it isn't {parent}'s branch {name}");
        let b = match self.0.get(&format!("/v1/storage/buckets/{}", seg(branch))).await {
            Ok(b) => b,
            Err(e) if is_404(&e) => return self.drop_keys(branch).await,
            Err(e) => return Err(e),
        };
        anyhow::ensure!(b["parent"]["name"] == parent, "refusing to delete bucket {branch}: it isn't a branch of {parent}");
        // `force` empties the branch: only its own rows (the parent's objects are the parent's).
        let points = b["access_points"].as_array().map(Vec::as_slice).unwrap_or_default();
        let names = |all: Vec<&Value>| all.into_iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",");
        let (on_it, on_those) = (names(points.iter().map(|p| &p["name"]).collect()), names(points.iter().flat_map(|p| p["object_lambda"].as_array().into_iter().flatten()).collect()));
        self.0.delete(&format!("/v1/storage/buckets/{}?force=true&access_points={on_it}&object_lambda={on_those}", seg(branch))).await?;
        self.drop_keys(branch).await
    }

    async fn connect(&self, _parent: &str, branch: &str, kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let kept: Value = kept.and_then(|k| serde_json::from_str(k).ok()).ok_or_else(|| anyhow::anyhow!("the bucket branch {branch} has no key: reset it"))?;
        Ok(kept.as_object().into_iter().flatten().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
    }

    async fn usage(&self, _parent: &str, branch: &str) -> anyhow::Result<Usage> {
        let b = self.0.get(&format!("/v1/storage/buckets/{}", seg(branch))).await?;
        let bytes = b["bytes"].as_i64().unwrap_or(0) + b["trash_bytes"].as_i64().unwrap_or(0) + b["version_bytes"].as_i64().unwrap_or(0);
        Ok(Usage { bytes, storage_usd_month: gb(bytes) * 0.023, active_usd_hour: 0.0, month_to_date_usd: 0.0 })
    }
}

/// `<parent>-<preview branch name>`, cut to S3's 63 characters (the preview part kept whole).
pub fn bucket_name(parent: &str, name: &str) -> String {
    let room = 63usize.saturating_sub(name.len() + 1);
    let head: String = parent.chars().take(room).collect();
    format!("{}-{name}", head.trim_end_matches(['-', '.']))
}

// ── Streams: a copy-on-write branch (`branch`), or a stream with the parent's topics (`schema`) ──

pub struct Stream(pub Api);

#[async_trait]
impl Brancher for Stream {
    fn kind(&self) -> Kind {
        Kind::Stream
    }

    async fn find(&self, _parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        match self.0.get(&format!("/v1/streams/{}", seg(name))).await {
            Ok(v) if v["name"] == name => Ok(s(&v["id"])),
            Ok(_) => Ok(None),
            Err(e) if is_404(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn branch(&self, parent: &str, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        let p = self.0.get(&format!("/v1/streams/{}", seg(parent))).await?;
        // `branch`: the parent's records (shared chunks) and committed offsets, on the parent's
        // owner. `schema`: a new stream, then the parent's topics.
        let made = match mode {
            Mode::Branch => self.0.post(&format!("/v1/streams/{}/branches", seg(parent)), json!({ "name": name })).await,
            Mode::Schema => self.0.post("/v1/streams", json!({ "name": name, "settings": p["settings"] })).await,
            Mode::Subset => anyhow::bail!("a stream branch can't be a subset"),
        };
        let made = match made {
            Ok(v) => v,
            Err(e) if conflict_is_ours(&e) => {
                // From before a crash: a fresh key, since the first secret is gone.
                let v = self.0.get(&format!("/v1/streams/{}", seg(name))).await?;
                let key = self.0.post(&format!("/v1/streams/{}/keys", seg(name)), json!({ "label": "roll preview" })).await?;
                json!({ "id": v["id"], "bootstrap": v["bootstrap"], "connect": { "bootstrap": v["bootstrap"], "username": key["username"], "secret": key["secret"] } })
            }
            Err(e) => return Err(e),
        };
        let id = s(&made["id"]).ok_or_else(|| anyhow::anyhow!("a stream without an id"))?;
        // A branch has its topics already (and a stream from before a crash is either whole or
        // gets the missing ones here).
        for t in self.0.get(&format!("/v1/streams/{}/topics", seg(parent))).await?.as_array().into_iter().flatten() {
            let body = json!({ "name": t["name"], "partitions": t["partitions"], "configs": t["configs"] });
            match self.0.post(&format!("/v1/streams/{}/topics", seg(&id)), body).await {
                Ok(_) => {}
                Err(e) if conflict_is_ours(&e) => {}
                Err(e) => return Err(e),
            }
        }
        let c = &made["connect"];
        let kept = json!({
            "KAFKA_BOOTSTRAP_SERVERS": c["bootstrap"],
            "KAFKA_SASL_MECHANISM": "SCRAM-SHA-256",
            "KAFKA_SASL_USERNAME": c["username"],
            "KAFKA_SASL_PASSWORD": c["secret"],
        });
        Ok(Branched { r#ref: id, kept: Some(kept.to_string()) })
    }

    async fn reset(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        self.delete(parent, branch, name).await?;
        self.branch(parent, name, mode).await
    }

    /// A branch of the preview's own stream (any stream branches: a new stream whose chunk rows
    /// name the parent's objects, independent after), with a key of its own.
    async fn snapshot(&self, _parent: &str, branch: &str, name: &str) -> anyhow::Result<Option<Branched>> {
        self.branch(branch, name, Mode::Branch).await.map(Some)
    }

    /// Its `branch_of` is the preview's stream it was copied from (unchecked once that's gone).
    async fn delete_snapshot(&self, _parent: &str, from: &str, snapshot: &str, _kept: Option<&str>, name: &str) -> anyhow::Result<()> {
        self.delete(from, snapshot, name).await
    }

    fn restores(&self) -> bool {
        true
    }

    /// By branching the point again under the preview's stream's name: a stream can't go back in
    /// place (its offsets only move forward), so the put-back stream has a new id and key, and
    /// the services are deployed again with them. Nothing is copied (its chunk rows name the
    /// point's objects), and the point stays, so it can be put back again, even after a reset.
    /// Only one of the preview's own copies (named `<name>-…`).
    async fn restore(&self, parent: &str, branch: &str, _kept: Option<&str>, point: &str, name: &str, _mode: Mode) -> anyhow::Result<Option<PutBack>> {
        let p = self.0.get(&format!("/v1/streams/{}", seg(point))).await?;
        anyhow::ensure!(p["name"].as_str().is_some_and(|n| n.starts_with(&format!("{name}-"))), "restore point {point} isn't a copy of the preview's stream {name}");
        self.delete(parent, branch, name).await?;
        self.branch(point, name, Mode::Branch).await.map(|b| Some(PutBack::Done(b)))
    }

    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        let v = match self.0.get(&format!("/v1/streams/{}", seg(branch))).await {
            Ok(v) => v,
            Err(e) if is_404(&e) => return Ok(()),
            Err(e) => return Err(e),
        };
        anyhow::ensure!(v["name"] == name && branch != parent, "refusing to delete stream {branch}: it isn't the preview's stream {name}");
        if let Some(of) = s(&v["branch_of"]["stream"]) {
            let of_parent = match self.0.get(&format!("/v1/streams/{}", seg(parent))).await {
                Ok(p) => p["id"] == of.as_str(),
                Err(e) if is_404(&e) => true,
                Err(e) => return Err(e),
            };
            // Or put back from a restore point: a branch of the preview's own copy (`<name>-…`;
            // unchecked once that's gone).
            if !of_parent {
                match self.0.get(&format!("/v1/streams/{}", seg(&of))).await {
                    Ok(c) => anyhow::ensure!(c["name"].as_str().is_some_and(|n| n.starts_with(&format!("{name}-"))), "refusing to delete stream {branch}: it's a branch of {of}, not of {parent} or a copy of the preview's"),
                    Err(e) if is_404(&e) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        self.0.delete(&format!("/v1/streams/{}", seg(branch))).await
    }

    async fn connect(&self, _parent: &str, branch: &str, kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let kept: Value = kept.and_then(|k| serde_json::from_str(k).ok()).ok_or_else(|| anyhow::anyhow!("the stream {branch} has no key: reset it"))?;
        Ok(kept.as_object().into_iter().flatten().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
    }

    async fn usage(&self, _parent: &str, branch: &str) -> anyhow::Result<Usage> {
        // Object storage counts only the branch's own bytes: what it shares with its parent is
        // the parent's.
        let u = self.0.get(&format!("/v1/streams/{}/usage?hours=24", seg(branch))).await?;
        let last = u["storage"].as_array().and_then(|a| a.last()).cloned().unwrap_or(Value::Null);
        let bytes = last["local_bytes"].as_i64().unwrap_or(0) + u["remote"]["own_bytes"].as_i64().unwrap_or(0);
        Ok(Usage { bytes, storage_usd_month: gb(bytes) * 0.023, active_usd_hour: 0.0, month_to_date_usd: 0.0 })
    }
}

// ── Queues: a vhost with the parent's definitions, no messages ──

pub struct Queue(pub Api);

impl Queue {
    async fn vhosts(&self) -> anyhow::Result<Vec<Value>> {
        Ok(self.0.get("/v1/queues/vhosts").await?.as_array().cloned().unwrap_or_default())
    }

    /// A vhost by what was kept of it: its id, or its name where that can't be somebody else's by now (one from before ids).
    async fn kept(&self, r#ref: &str) -> anyhow::Result<Option<Value>> {
        let all = self.vhosts().await?;
        let by_name = |v: &&Value| v["name"] == r#ref && v["goes_by_name"] == true;
        Ok(all.iter().find(|v| v["id"] == r#ref).or_else(|| all.iter().find(by_name)).cloned())
    }

    /// The copy named `name`, if there's one that nobody recorded (a crash), to go on with it. Not another vhost of that name.
    async fn unrecorded(&self, name: &str) -> anyhow::Result<Option<Value>> {
        match self.vhosts().await?.into_iter().find(|v| v["name"] == name) {
            Some(v) if !made_by_previews(&v) => anyhow::bail!("there is a vhost {name} that roll previews didn't make"),
            v => Ok(v),
        }
    }
}

/// That a vhost has a copy's name isn't enough: anybody can guess it and make one. Its row has to say that previews made it, which
/// those from before it could don't ("other").
fn made_by_previews(v: &Value) -> bool {
    v["made_by"] == "preview" || v["made_by"] == "other" && v["goes_by_name"] == true
}

/// A vhost's id.
fn vhost_id(v: &Value) -> anyhow::Result<String> {
    s(&v["id"]).ok_or_else(|| anyhow::anyhow!("roll queues says no id of vhost {}", v["name"]))
}

#[async_trait]
impl Brancher for Queue {
    fn kind(&self) -> Kind {
        Kind::Queue
    }

    async fn find(&self, _parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        // (If somebody else's vhost has the name there's no copy. Else a preview could never be taken down.)
        let copy = self.vhosts().await?.into_iter().find(|v| v["name"] == name && made_by_previews(v));
        copy.map(|v| vhost_id(&v)).transpose()
    }

    async fn branch(&self, parent: &str, name: &str, _mode: Mode) -> anyhow::Result<Branched> {
        let of = self.kept(parent).await?.ok_or_else(|| anyhow::anyhow!("no vhost {parent}"))?;
        let parent = of["name"].as_str().unwrap_or(parent);
        let made = match self.unrecorded(name).await? {
            Some(v) => v,
            None => {
                let body = json!({ "name": name, "description": format!("roll preview of {parent}"), "default_queue_type": of["default_queue_type"], "preview": true });
                match self.0.post("/v1/queues/vhosts", body).await {
                    Ok(v) => v,
                    Err(e) if conflict_is_ours(&e) => self.unrecorded(name).await?.ok_or(e)?,
                    Err(e) => return Err(e),
                }
            }
        };
        // From here on it's that one, whatever has its name.
        let id = vhost_id(&made)?;
        // The parent's exchanges, queues, bindings, policies and parameters, moved to the branch.
        let defs = self.0.get("/v1/queues/definitions").await?;
        anyhow::ensure!(self.kept(&vhost_id(&of)?).await?.is_some(), "the vhost {parent} was deleted meanwhile");
        let mut copy = json!({});
        for key in ["exchanges", "queues", "bindings", "policies", "parameters"] {
            let items: Vec<Value> = defs[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|i| i["vhost"] == parent)
                // Shovels and federation move messages in from elsewhere (production, with its
                // credentials): a branch never gets them.
                .filter(|i| !(key == "parameters" && i["component"].as_str().is_some_and(|c| c.starts_with("shovel") || c.starts_with("federation"))))
                .map(|i| {
                    let mut i = i.clone();
                    i["vhost"] = json!(id);
                    if key == "policies"
                        && let Some(def) = i["definition"].as_object_mut()
                    {
                        def.retain(|k, _| !k.starts_with("federation-upstream"));
                    }
                    i
                })
                .collect();
            copy[key] = json!(items);
        }
        self.0.post("/v1/queues/definitions", copy).await?;
        let c = self.0.post(&format!("/v1/queues/vhosts/{}/credentials", seg(&id)), json!({})).await?;
        Ok(Branched { r#ref: id, kept: Some(json!({ "AMQP_URL": c["urls"]["amqp"] }).to_string()) })
    }

    async fn reset(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        self.delete(parent, branch, name).await?;
        self.branch(parent, name, mode).await
    }

    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        let Some(copy) = self.kept(branch).await? else { return Ok(()) };
        let id = vhost_id(&copy)?;
        anyhow::ensure!(copy["name"] == name && name != parent && id != parent, "refusing to delete vhost {branch}: it isn't the preview's vhost {name}");
        self.0.delete(&format!("/v1/queues/vhosts/{}", seg(&id))).await
    }

    async fn connect(&self, _parent: &str, branch: &str, kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let kept: Value = kept.and_then(|k| serde_json::from_str(k).ok()).ok_or_else(|| anyhow::anyhow!("the vhost {branch} has no credentials: reset it"))?;
        Ok(kept.as_object().into_iter().flatten().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
    }

    async fn usage(&self, _parent: &str, branch: &str) -> anyhow::Result<Usage> {
        let bytes = self.kept(branch).await?.and_then(|v| v["stored_bytes"].as_i64()).unwrap_or(0);
        Ok(Usage { bytes, storage_usd_month: gb(bytes) * 0.023, active_usd_hour: 0.0, month_to_date_usd: 0.0 })
    }
}

// ── Tasks: an empty tenant (copied schedules would call production) ──

pub struct Tasks {
    pub api: Api,
    /// Where services reach the tasks API.
    pub public: String,
}

#[async_trait]
impl Brancher for Tasks {
    fn kind(&self) -> Kind {
        Kind::Tasks
    }

    async fn find(&self, _parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        let t = self.api.get("/_roll/tenants").await?;
        Ok(t["tenants"].as_array().is_some_and(|a| a.iter().any(|x| x == name)).then(|| name.to_string()))
    }

    async fn branch(&self, _parent: &str, name: &str, _mode: Mode) -> anyhow::Result<Branched> {
        let token = match self.api.post("/_roll/tenants", json!({ "id": name })).await {
            Ok(v) => v["token"].clone(),
            Err(e) if conflict_is_ours(&e) => self.api.post(&format!("/_roll/tenants/{}/keys", seg(name)), json!({ "name": "roll preview" })).await?["token"].clone(),
            Err(e) => return Err(e),
        };
        let kept = json!({ "ROLL_TASKS_URL": format!("{}/t/{name}", self.public.trim_end_matches('/')), "ROLL_TASKS_TOKEN": token });
        Ok(Branched { r#ref: name.to_string(), kept: Some(kept.to_string()) })
    }

    async fn reset(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        self.delete(parent, branch, name).await?;
        self.branch(parent, name, mode).await
    }

    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(branch == name && branch != parent && branch != "default", "refusing to delete tasks tenant {branch}: it isn't the preview's tenant {name}");
        self.api.delete(&format!("/_roll/tenants/{}", seg(branch))).await
    }

    async fn connect(&self, _parent: &str, branch: &str, kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let kept: Value = kept.and_then(|k| serde_json::from_str(k).ok()).ok_or_else(|| anyhow::anyhow!("the tenant {branch} has no key: reset it"))?;
        let mut vars: Vec<(String, String)> = kept.as_object().into_iter().flatten().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect();
        // Its own webhook signing keys (roll apps' `tasks` link names them): the preview verifies
        // its tenant's deliveries with these, never production's. Read at each start, so a
        // rotation reaches the next one.
        // The tenant's own route, as the tenant (its token, the one its services hold).
        let token = s(&kept["ROLL_TASKS_TOKEN"]).ok_or_else(|| anyhow::anyhow!("the tenant {branch} has no token: reset it"))?;
        let keys = self.api.get_as(&format!("/t/{}/v1/tasks/keys", seg(branch)), &token).await.map_err(|e| anyhow::anyhow!("reading the tenant {branch}'s signing keys: {e:#}"))?;
        for (name, field) in [("ROLL_TASKS_SIGNING_KEY", "current"), ("ROLL_TASKS_NEXT_SIGNING_KEY", "next")] {
            vars.push((name.to_string(), s(&keys[field]).ok_or_else(|| anyhow::anyhow!("the tenant {branch} has no {field} signing key"))?));
        }
        Ok(vars)
    }

    async fn usage(&self, _parent: &str, _branch: &str) -> anyhow::Result<Usage> {
        Ok(Usage::default())
    }
}

// ── Search: a zero-copy branch of an Elasticsearch-compatible cluster (roll search) ──

/// Masks one field (`params.path`) of a document: `redact`, `remove` or `email`. It goes through
/// arrays at every step (an object field, `nested` ones included) and literal dotted keys
/// (`{"user.email": …}`) as well as objects, and a document it changes nothing in is a `noop`.
const SEARCH_MASK_SCRIPT: &str = "boolean mask(def m, List p, int i, String rule, String id) { \
if (m instanceof List) { boolean c = false; for (def e : m) { if (mask(e, p, i, rule, id)) { c = true; } } return c; } \
if (!(m instanceof Map)) { return false; } \
boolean c = false; String key = ''; \
for (int j = i; j < p.size(); j++) { \
key = j == i ? p.get(j) : key + '.' + p.get(j); \
if (!m.containsKey(key)) { continue; } \
if (j == p.size() - 1) { \
if (rule == 'remove') { m.remove(key); } else if (rule == 'email') { m.put(key, 'user-' + id + '@example.invalid'); } else { m.put(key, '[masked]'); } \
c = true; \
} else if (mask(m.get(key), p, j + 1, rule, id)) { c = true; } \
} \
return c; } \
if (!mask(ctx._source, params.path, 0, params.rule, ctx._id)) { ctx.op = 'noop'; }";

/// A `_mapping` answer as lines: each index (not the system ones, `.…`), and each field with its
/// type, nested ones by path (`field users.address.city text`) and multi-fields too. Bounded.
/// The tables a branch's role can read, with about how many rows each holds, at most 200.
const BROWSE_TABLES_SQL: &str = "SELECT n.nspname || '.' || c.relname, c.reltuples::bigint::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE c.relkind IN ('r', 'p', 'v', 'm') AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg_toast%' \
     AND has_table_privilege(c.oid, 'SELECT') ORDER BY 1 LIMIT 200";

/// A table's first rows (one more than are shown: whether there are more), its name quoted
/// (`schema.table`, split at the first dot).
fn browse_rows_sql(table: &str) -> Option<String> {
    let (schema, name) = table.split_once('.')?;
    let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    (!schema.is_empty() && !name.is_empty()).then(|| format!("SELECT * FROM {}.{} LIMIT {}", q(schema), q(name), roll_previews::BROWSE_ROWS + 1))
}

/// pg-control's `/query` body for a person's SQL on a preview's branch: as the branch's own role
/// (`app_role`), from the path its code starts with, within previews' bound.
fn query_body(sql: &str) -> Value {
    json!({
        "sql": format!("SET search_path = \"$user\", public; {sql}"),
        "app_role": true,
        "bound": { "rows": roll_previews::QUERY_ROWS, "bytes": roll_previews::QUERY_BYTES, "ms": roll_previews::QUERY_MS },
    })
}

/// `sql` on endpoint `ep` logged in as its branch's own role (pg-control's `app_role`; never a
/// superuser's session switched to it, which `RESET ROLE` in a view's function undoes), in a
/// read-only transaction of at most 5 s, with only the catalog in its path: its result (the one
/// before the commit's).
async fn pg_read_as_branch(api: &Api, ep: &str, sql: &str) -> anyhow::Result<Value> {
    let q = branch_read_sql(sql);
    let v = api.post(&format!("/v1/endpoints/{}/query", seg(ep)), json!({ "sql": q, "app_role": true })).await?;
    v["results"].as_array().and_then(|r| r.iter().rev().find(|x| x["columns"].as_array().is_some_and(|c| !c.is_empty())).cloned()).ok_or_else(|| anyhow::anyhow!("the branch answered nothing"))
}

/// What [`pg_read_as_branch`] sends for `sql`.
fn branch_read_sql(sql: &str) -> String {
    format!("BEGIN READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp; SET LOCAL statement_timeout = '5s'; {sql}; COMMIT")
}

/// One endpoint's schema lines (`SCHEMA_SQL`, which only deparses the catalog), with only the
/// catalog's names in reach: logged in as its branch's own role when `own` (pg-control's
/// `app_role`), else as the superuser ([`NO_TRIGGERS`]).
async fn pg_schema_lines(pg: &Postgres, ep: Option<String>, own: bool) -> anyhow::Result<Vec<String>> {
    let ep = ep.ok_or_else(|| anyhow::anyhow!("a Postgres branch without an endpoint"))?;
    let v = match own {
        true => pg.0.post(&format!("/v1/endpoints/{}/query", seg(&ep)), json!({ "sql": format!("SET search_path = pg_catalog, pg_temp; {SCHEMA_SQL}"), "app_role": true })).await?,
        false => pg.1.run(&pg.0, &ep, &format!("{NO_TRIGGERS}{SCHEMA_SQL}")).await?,
    };
    let rows = last_rows(&v);
    Ok(rows.iter().filter_map(|r| r[0].as_str().map(str::to_string)).collect())
}

fn mapping_lines(v: &Value, skip: &std::collections::BTreeSet<String>) -> Vec<String> {
    fn walk(props: &Value, prefix: &str, depth: usize, out: &mut Vec<String>) {
        let Some(props) = props.as_object() else { return };
        for (name, f) in props {
            if out.len() >= 5000 || depth > 20 {
                return;
            }
            let path = format!("{prefix}.{name}");
            let ty = f["type"].as_str().unwrap_or(if f.get("properties").is_some() { "object" } else { "?" });
            out.push(format!("field {path} {ty}"));
            walk(&f["properties"], &path, depth + 1, out);
            walk(&f["fields"], &path, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    for (index, m) in v.as_object().into_iter().flatten().filter(|(i, _)| !i.starts_with('.') && !skip.contains(*i)) {
        out.push(format!("index {index}"));
        walk(&m["mappings"]["properties"], index, 0, &mut out);
    }
    out
}

/// A search cluster's indices, hidden ones too (a data stream's backing indices, `.ds-…`, which
/// masks can name).
const CAT_INDICES: &str = "/_cat/indices?h=index&format=json&expand_wildcards=all";

pub struct Search(pub Api);

impl Search {
    /// What the preview's services get for the branch: a data-only credential of it, as
    /// production's link to the cluster gets (roll search's keys route, `access: data`: indices,
    /// templates, pipelines, lifecycle; no keys, users or `_security`), never the branch's own
    /// login (a pull request's code runs here). `ELASTICSEARCH_URL` without a login and
    /// `ELASTICSEARCH_API_KEY`, or for an OpenSearch cluster its data-only user in the URL (so
    /// `OPENSEARCH_USERNAME` and the rest are that user's). No data credential, no link: the
    /// branch fails (and is made again at the next converge), it never falls back to the login.
    async fn kept_with_key(&self, v: &Value, name: &str) -> anyhow::Result<String> {
        let url = s(&v["url"]).ok_or_else(|| anyhow::anyhow!("a search branch without a url"))?;
        let id = s(&v["id"]).unwrap_or_default();
        let k = self
            .0
            .post(&format!("/v1/search/clusters/{}/keys", seg(&id)), json!({ "name": format!("roll preview {name}"), "access": "data" }))
            .await
            .map_err(|e| anyhow::anyhow!("a data-only credential for the search branch couldn't be made ({e:#}): it doesn't get the branch's own login instead"))?;
        if k["access"].as_str() != Some("data") {
            // Never kept: revoked at once, as roll secrets does with one.
            if let Some(key) = s(&k["id"]) {
                let _ = self.0.delete(&format!("/v1/search/clusters/{}/keys/{}", seg(&id), seg(&key))).await;
            }
            anyhow::bail!("roll search made a {} key for the search branch, not a data one: revoked, and the branch gets no link", k["access"]);
        }
        if let Some(key) = s(&k["api_key"]) {
            return Ok(json!({ "ELASTICSEARCH_URL": url, "ELASTICSEARCH_API_KEY": key }).to_string());
        }
        if let (Some(u), Some(p)) = (s(&k["username"]), s(&k["password"])) {
            let with = match url.split_once("://") {
                Some((scheme, rest)) => format!("{scheme}://{}:{}@{rest}", seg(&u), seg(&p)),
                None => anyhow::bail!("a search branch's url without a scheme"),
            };
            return Ok(json!({ "ELASTICSEARCH_URL": with, "OPENSEARCH_USERNAME": u, "OPENSEARCH_PASSWORD": p }).to_string());
        }
        anyhow::bail!("roll search's data credential for the search branch holds no key or user")
    }

    /// [`Self::kept_with_key`] plus the branch's own browser keys, one for each of its parent's
    /// (roll search's `…/browser-keys/from-parent`: same reach, filter and limits, a derivable
    /// one with a signing secret of the branch's own): the copy of the parent's keys the branch
    /// holds works only on the parent, so a preview's page that searches from the browser needs
    /// these. They're its environment's `ROLL_SEARCH_BROWSER_KEYS` (JSON: `name`, `id`,
    /// `api_key`, `signing_secret` for each), and with exactly one, `ROLL_SEARCH_BROWSER_KEY`,
    /// `ROLL_SEARCH_BROWSER_KEY_ID` and (derivable) `ROLL_SEARCH_SIGNING_SECRET`; none when the
    /// parent has no browser keys. Revoked with the branch ([`Brancher::retire`]).
    async fn kept_for(&self, v: &Value, name: &str) -> anyhow::Result<String> {
        let kept = self.kept_with_key(v, name).await?;
        let id = s(&v["id"]).unwrap_or_default();
        let made = match self.0.post(&format!("/v1/search/clusters/{}/browser-keys/from-parent", seg(&id)), json!({})).await {
            Ok(m) => m,
            Err(e) => {
                // No link without them: the data key just made goes too (roll search took back
                // whatever browser keys it had made).
                let _ = self.retire("", &id, Some(&kept)).await;
                anyhow::bail!("the search branch's own browser keys couldn't be made ({e:#})")
            }
        };
        let keys: Vec<Value> = made["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|k| {
                let mut one = json!({ "name": k["name"], "id": k["id"], "api_key": k["api_key"] });
                if let Some(secret) = k.get("signing_secret") {
                    one["signing_secret"] = secret.clone();
                }
                one
            })
            .collect();
        let mut kept: Value = serde_json::from_str(&kept)?;
        if !keys.is_empty() {
            kept[BROWSER_KEYS] = json!(Value::Array(keys.clone()).to_string());
            if let [only] = keys.as_slice() {
                kept["ROLL_SEARCH_BROWSER_KEY"] = only["api_key"].clone();
                kept["ROLL_SEARCH_BROWSER_KEY_ID"] = only["id"].clone();
                if let Some(secret) = only.get("signing_secret") {
                    kept["ROLL_SEARCH_SIGNING_SECRET"] = secret.clone();
                }
            }
        }
        Ok(kept.to_string())
    }

    /// Revokes branch `id`'s data keys previews made for preview branch `name` (`roll preview
    /// <name>`): for a branch whose link was never recorded (made just before a crash).
    async fn revoke_data_keys_named(&self, id: &str, name: &str) -> anyhow::Result<()> {
        let path = format!("/_security/api_key?active_only=true&name={}", seg(&format!("roll preview {name}")));
        let v = match self.0.post(&format!("/v1/search/clusters/{}/request", seg(id)), json!({ "method": "GET", "path": path })).await {
            Ok(v) => v,
            Err(e) if is_404(&e) => return Ok(()),
            Err(e) => return Err(e),
        };
        let listed: Value = serde_json::from_str(v["body"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);
        for key in listed["api_keys"].as_array().into_iter().flatten().filter_map(|k| s(&k["id"])) {
            self.0.delete(&format!("/v1/search/clusters/{}/keys/{}", seg(id), seg(&key))).await?;
        }
        Ok(())
    }
}

/// The origin of a page's URL as browsers send it, normalised as roll search keeps allowed
/// origins (`search_server::cors::normalize_origin`): `None` for anything that isn't one (it's
/// skipped, never a failed pass).
fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    // A login in the URL is no part of an origin.
    let authority = authority.rsplit('@').next()?;
    search_server::cors::normalize_origin(&format!("{scheme}://{authority}")).ok()
}

/// When each search branch's copies of its parent's browser keys were last checked against the
/// parent ([`Search::serve`]): at most once a minute, as listing keys wakes both clusters.
static PRUNED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>> = std::sync::LazyLock::new(Default::default);

/// What a search branch's own browser keys are kept as, and the variable the preview reads them
/// from ([`Search::kept_for`]).
const BROWSER_KEYS: &str = "ROLL_SEARCH_BROWSER_KEYS";

/// The ids of the browser keys `kept` holds.
fn browser_key_ids(kept: &Value) -> Vec<String> {
    let listed: Value = kept[BROWSER_KEYS].as_str().and_then(|k| serde_json::from_str(k).ok()).unwrap_or(Value::Null);
    listed.as_array().into_iter().flatten().filter_map(|k| s(&k["id"])).collect()
}

/// The id of a search branch's data key, from what was kept of it.
fn data_key_id(kept: &Value) -> Option<String> {
    let of_key = |k: String| {
        use base64::Engine as _;
        let raw = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(k).ok()?).ok()?;
        raw.split_once(':').and_then(|(id, _)| id.rsplit_once('@')).map(|(id, _)| id.to_string())
    };
    let of_user = |u: String| u.rsplit_once('@').map(|(id, _)| id.to_string());
    s(&kept["ELASTICSEARCH_API_KEY"]).and_then(of_key).or(s(&kept["OPENSEARCH_USERNAME"]).and_then(of_user))
}

/// Of [`Branched::kept`], what [`Brancher::retire`] reads: the ids of a search branch's keys, in the same shape. Nothing of the other kinds,
/// which read none of it.
pub fn to_retire(search: bool, kept: &str) -> Option<String> {
    use base64::Engine as _;
    if !search {
        return None;
    }
    let kept: Value = serde_json::from_str(kept).ok()?;
    let mut ids = json!({});
    if let Some(user) = s(&kept["OPENSEARCH_USERNAME"]) {
        ids["OPENSEARCH_USERNAME"] = json!(user);
    } else if let Some(id) = data_key_id(&kept) {
        ids["ELASTICSEARCH_API_KEY"] = json!(base64::engine::general_purpose::STANDARD.encode(format!("{id}@:")));
    }
    let browser: Vec<Value> = browser_key_ids(&kept).into_iter().map(|id| json!({ "id": id })).collect();
    if !browser.is_empty() {
        ids[BROWSER_KEYS] = json!(Value::Array(browser).to_string());
    }
    Some(ids.to_string())
}

/// roll apps' record of a branch (`id`, `name`, and [`to_retire`] as `kept`), where a stored one was made in another way.
pub fn renewed(search: bool, record: &str) -> anyhow::Result<Option<String>> {
    let mut record: Value = serde_json::from_str(record).map_err(|_| anyhow::anyhow!("it isn't JSON"))?;
    let Some(kept) = record["kept"].as_str() else { return Ok(None) };
    let needed = to_retire(search, kept);
    if needed.as_deref() == Some(kept) {
        return Ok(None);
    }
    record["kept"] = needed.into();
    Ok(Some(record.to_string()))
}

#[async_trait]
impl Brancher for Search {
    fn kind(&self) -> Kind {
        Kind::Search
    }

    /// A string mask (`redact`, `email`) on a field of the parent's that isn't text (a vector, a
    /// number) would fail the masking, and the preview: named when the rule is set.
    async fn mask_problems(&self, parent: &str, fields: &std::collections::BTreeMap<String, String>) -> anyhow::Result<Vec<String>> {
        // Each index the rules name, read as itself (an alias or pattern answers with its real
        // indices, and only those are checked); one the parent doesn't have yet is none.
        let listed = self.0.post(&format!("/v1/search/clusters/{}/request", seg(parent)), json!({ "method": "GET", "path": CAT_INDICES })).await?;
        let indices: Vec<String> = serde_json::from_str::<Vec<Value>>(listed["body"].as_str().unwrap_or("[]")).unwrap_or_default().iter().filter_map(|x| x["index"].as_str().map(str::to_string)).collect();
        let mut by_index: std::collections::BTreeMap<&str, std::collections::BTreeMap<String, String>> = Default::default();
        for (spec, rule) in fields {
            if let Some((index, _)) = roll_previews::mask::split_mask(spec, &indices) {
                by_index.entry(index).or_default().insert(spec.clone(), rule.clone());
            }
        }
        let mut out = Vec::new();
        for (index, specs) in by_index {
            let v = self.0.post(&format!("/v1/search/clusters/{}/request", seg(parent)), json!({ "method": "GET", "path": format!("/{}/_mapping", seg(index)) })).await?;
            match v["status"].as_u64() {
                Some(200) => {}
                Some(404) => continue,
                s => anyhow::bail!("reading {parent}'s {index} mapping: {s:?}"),
            }
            let mapping: Value = serde_json::from_str(v["body"].as_str().unwrap_or("{}"))?;
            out.extend(roll_previews::mask::search_field_masks(&mapping, &specs, &indices));
        }
        Ok(out)
    }

    /// The parent's fields from its indices' mappings, through the operator's console request
    /// (as `schema`), one index at a time until `max` (so a large cluster's mappings aren't
    /// read whole): its own indices and its data streams' backing ones, not system indices.
    async fn columns(&self, parent: &str, max: usize) -> anyhow::Result<Vec<roll_previews::mask::Column>> {
        let console = format!("/v1/search/clusters/{}/request", seg(parent));
        let listed = self.0.post(&console, json!({ "method": "GET", "path": CAT_INDICES })).await?;
        anyhow::ensure!(listed["status"].as_u64() == Some(200), "listing {parent}'s indices: {}", listed["status"]);
        let mut indices: Vec<String> = serde_json::from_str::<Vec<Value>>(listed["body"].as_str().unwrap_or("[]"))?.iter().filter_map(|x| s(&x["index"])).collect();
        indices.retain(|i| roll_previews::mask::search_index_offered(i));
        indices.sort();
        let mut out = Vec::new();
        for index in indices {
            if out.len() >= max {
                break;
            }
            let v = self.0.post(&console, json!({ "method": "GET", "path": format!("/{}/_mapping", seg(&index)) })).await?;
            match v["status"].as_u64() {
                Some(200) => {}
                // Deleted since it was listed.
                Some(404) => continue,
                s => anyhow::bail!("reading {parent}'s {index} mapping: {s:?}"),
            }
            let body: Value = serde_json::from_str(v["body"].as_str().unwrap_or("{}"))?;
            out.extend(roll_previews::mask::search_columns(&body, max - out.len()));
        }
        Ok(out)
    }

    async fn find(&self, parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        match self.0.get(&format!("/v1/search/clusters/{}", seg(name))).await {
            Ok(c) if c["name"] == name && (c["parent_id"] == parent || c["parent_name"] == parent) => Ok(s(&c["id"])),
            Ok(_) => Ok(None),
            Err(e) if is_404(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn branch(&self, parent: &str, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        let path = format!("/v1/search/clusters/{}/branches", seg(parent));
        match self.0.post(&path, json!({ "name": name })).await {
            Ok(v) => Ok(Branched { r#ref: s(&v["id"]).ok_or_else(|| anyhow::anyhow!("a search branch without an id"))?, kept: Some(self.kept_for(&v, name).await?) }),
            // From before a crash: its password is gone, and it holds nothing yet. Make it again.
            Err(e) if conflict_is_ours(&e) => {
                let c = self.0.get(&format!("/v1/search/clusters/{}", seg(name))).await?;
                let old = s(&c["id"]).unwrap_or_default();
                // What it handed out was never recorded: found by what they are (its own browser
                // keys, its data keys by name) and revoked, or a restore would bring them back.
                self.retire(parent, &old, None).await?;
                self.revoke_data_keys_named(&old, name).await?;
                self.delete(parent, &old, name).await?;
                let v = self.0.post(&path, json!({ "name": name })).await?;
                let _ = mode;
                Ok(Branched { r#ref: s(&v["id"]).unwrap_or_default(), kept: Some(self.kept_for(&v, name).await?) })
            }
            Err(e) => Err(e),
        }
    }

    async fn reset(&self, parent: &str, branch: &str, kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        self.retire(parent, branch, kept).await?;
        self.delete(parent, branch, name).await?;
        self.branch(parent, name, mode).await
    }

    /// A branch of the preview's own branch cluster (roll search branches any cluster; its
    /// manifests share the branch's segments, the masked ones rewritten and expunged, never the
    /// parent's originals), with a data key of its own. Never with `at`: a point-in-time branch
    /// replays the log, which could rebuild what masking removed.
    async fn snapshot(&self, _parent: &str, branch: &str, name: &str) -> anyhow::Result<Option<Branched>> {
        self.branch(branch, name, Mode::Branch).await.map(Some)
    }

    fn restores(&self) -> bool {
        true
    }

    /// A point is a copy of this very branch, and roll search resets a branch only from a copy
    /// of it: a reset (a new branch) drops them.
    fn points_need_their_branch(&self) -> bool {
        true
    }

    /// In place, from the point's copy (roll search's reset `from`): only indices, data streams
    /// and their aliases come from it; the branch keeps its id, password, data key, API and
    /// browser keys and settings as they are now, so the services' credentials still work. The
    /// answer's `reset` decides, never its message: `applied`; `dropped` (final: the branch was
    /// written meanwhile and stays as it was); `pending` (recorded: the branch's next load, as the
    /// services start, applies it, so it's never sent again). A 400, or a 404 for a copy that's
    /// gone, is final too; anything else recorded nothing and is tried again.
    async fn restore(&self, _parent: &str, branch: &str, kept: Option<&str>, point: &str, _name: &str, _mode: Mode) -> anyhow::Result<Option<PutBack>> {
        // The same branch with the same credentials: what the preview keeps of them stays.
        let same = || Branched { r#ref: branch.to_string(), kept: kept.map(String::from) };
        let e = match self.0.post(&format!("/v1/search/clusters/{}/reset", seg(branch)), json!({ "from": point })).await {
            Ok(v) if v["reset"] == "applied" => return Ok(Some(PutBack::Done(same()))),
            Ok(v) => anyhow::bail!("roll search answered the reset with {}", v["reset"]),
            Err(e) => e,
        };
        let Some(r) = e.downcast_ref::<super::Refused>() else { return Err(e) };
        Ok(Some(match (r.status.as_u16(), r.reset.as_deref()) {
            (409, Some("dropped")) => PutBack::Not("the branch was written to meanwhile, and it stays as it was".into()),
            (503, Some("pending")) => PutBack::Later(same()),
            (400, _) => PutBack::Not(r.error.clone()),
            (404, _) => match self.0.get(&format!("/v1/search/clusters/{}", seg(point))).await {
                Err(gone) if is_404(&gone) => PutBack::Not("its copy is gone".into()),
                _ => return Err(e),
            },
            _ => return Err(e),
        }))
    }

    /// As the preview's branch goes: its data key revoked, its password changed, then deleted;
    /// its parent is the branch it was copied from (`parent_id` stays when that's gone; a reset
    /// from it keeps the branch's id, so the copy is still its child).
    /// A copy found again after a crash comes with no `kept`: its data keys are found by their
    /// name and revoked too, or a restore of the deleted copy would bring them back.
    async fn delete_snapshot(&self, _parent: &str, from: &str, snapshot: &str, kept: Option<&str>, name: &str) -> anyhow::Result<()> {
        self.retire(from, snapshot, kept).await?;
        if kept.is_none() {
            self.revoke_data_keys_named(snapshot, name).await?;
        }
        self.delete(from, snapshot, name).await
    }

    /// roll search keeps a deleted cluster restorable with its keys and password: so first the
    /// branch's data credential previews handed out is revoked (its id is in what's kept: an API
    /// key is `base64(<id>@<cluster>:<key>)`, an OpenSearch data user `<id>@<cluster>`).
    async fn retire(&self, _parent: &str, branch: &str, kept: Option<&str>) -> anyhow::Result<()> {
        let v = kept.and_then(|k| serde_json::from_str::<Value>(k).ok()).unwrap_or(Value::Null);
        // Its own browser keys too, they'd come back with a restore as the data key would: every
        // one made after its parent's (`from_parent`), recorded or not, and the ones recorded.
        let mut ids = browser_key_ids(&v);
        match self.0.get(&format!("/v1/search/clusters/{}/browser-keys", seg(branch))).await {
            Ok(listed) => ids.extend(listed["keys"].as_array().into_iter().flatten().filter(|k| k.get("from_parent").is_some_and(|p| !p.is_null())).filter_map(|k| s(&k["id"]))),
            Err(e) if is_404(&e) => {}
            Err(e) => return Err(e),
        }
        ids.sort();
        ids.dedup();
        for key in ids {
            self.0.delete(&format!("/v1/search/clusters/{}/browser-keys/{}", seg(branch), seg(&key))).await?;
        }
        if v.is_null() {
            return Ok(());
        }
        match data_key_id(&v) {
            Some(key) => self.0.delete(&format!("/v1/search/clusters/{}/keys/{}", seg(branch), seg(&key))).await,
            None => Ok(()),
        }
    }

    /// Its password is changed first: a restored copy then holds no login previews ever handed
    /// out (links made before 2026-11-21 carried it). No change, no delete (tried again).
    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        let c = match self.0.get(&format!("/v1/search/clusters/{}", seg(branch))).await {
            Ok(c) => c,
            Err(e) if is_404(&e) => return Ok(()),
            Err(e) => return Err(e),
        };
        let of_parent = c["parent_id"] == parent || c["parent_name"] == parent;
        anyhow::ensure!(c["name"] == name && of_parent && branch != parent, "refusing to delete search cluster {branch}: it isn't {parent}'s branch {name}");
        self.0.post(&format!("/v1/search/clusters/{}/password", seg(branch)), json!({})).await.map_err(|e| anyhow::anyhow!("changing the search branch's password before it's deleted: {e:#}"))?;
        self.0.delete(&format!("/v1/search/clusters/{}", seg(branch))).await
    }

    /// A branch with browser keys of its own answers the preview's pages: its allowed origins are
    /// its parent's and the pages' (`urls`' origins, normalised; one that isn't an origin is
    /// skipped), and only those, set when they differ (the parent's methods, headers and max age
    /// kept). It follows its parent: a parent that turned its CORS off turns the branch's off, and
    /// copies of parent keys revoked, expired or rotated since are revoked
    /// (`…/browser-keys/from-parent/prune`, at most once a minute: listing keys wakes both
    /// clusters). A branch without browser keys of its own has its origins left as they are.
    async fn serve(&self, parent: &str, branch: &str, kept: Option<&str>, urls: &[String]) -> anyhow::Result<()> {
        anyhow::ensure!(branch != parent, "refusing to change search cluster {parent}'s origins: it's the parent, not the preview's branch");
        let v = kept.and_then(|k| serde_json::from_str::<Value>(k).ok()).unwrap_or(Value::Null);
        let has_keys = !browser_key_ids(&v).is_empty();
        let theirs = self.0.get(&format!("/v1/search/clusters/{}", seg(parent))).await?;
        let mine = self.0.get(&format!("/v1/search/clusters/{}", seg(branch))).await?;
        let origins_of = |c: &Value| -> Vec<String> { c["cors"]["allow_origin"].as_array().into_iter().flatten().filter_map(s).collect() };
        let (parents, mut has) = (origins_of(&theirs), origins_of(&mine));
        if parents.is_empty() {
            // The parent lets no browser in now: neither does its branch.
            if !has.is_empty() {
                self.0.call(Method::PATCH, &format!("/v1/search/clusters/{}", seg(branch)), Some(json!({ "cors": null }))).await?;
            }
        } else if has_keys {
            let mut want: Vec<String> = parents.into_iter().chain(urls.iter().filter_map(|u| origin_of(u))).collect();
            want.sort();
            want.dedup();
            has.sort();
            if has != want {
                let mut set = theirs["cors"].clone();
                set["allow_origin"] = json!(want);
                self.0.call(Method::PATCH, &format!("/v1/search/clusters/{}", seg(branch)), Some(json!({ "cors": set }))).await?;
            }
        }
        if has_keys {
            let due = {
                let mut last = PRUNED.lock().unwrap_or_else(|e| e.into_inner());
                let now = std::time::Instant::now();
                match last.get(branch) {
                    Some(t) if now.duration_since(*t) < std::time::Duration::from_secs(60) => false,
                    _ => {
                        last.insert(branch.to_string(), now);
                        true
                    }
                }
            };
            if due {
                self.0.post(&format!("/v1/search/clusters/{}/browser-keys/from-parent/prune", seg(branch)), json!({})).await?;
            }
        }
        Ok(())
    }

    async fn connect(&self, _parent: &str, branch: &str, kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let kept: Value = kept.and_then(|k| serde_json::from_str(k).ok()).ok_or_else(|| anyhow::anyhow!("the search branch {branch} has no credentials: reset it"))?;
        Ok(kept.as_object().into_iter().flatten().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
    }

    /// Both clusters' mappings as lines (`index products`, `field products.price float`), through
    /// the operator's console request (no cluster password needed). An index the parent made after
    /// the branch started (`parent_at`: a connector's first sync, a rollover, a day's `logs-…`)
    /// that the branch doesn't have is left out: production's new index, not one the change drops.
    async fn schema(&self, parent: &str, branch: &str) -> anyhow::Result<Option<(Vec<String>, Vec<String>)>> {
        let get = |id: String, path: &'static str| async move {
            let v = self.0.post(&format!("/v1/search/clusters/{}/request", seg(&id)), json!({ "method": "GET", "path": path })).await?;
            anyhow::ensure!(v["status"].as_u64() == Some(200), "reading {id}'s {path}: {}", v["status"]);
            anyhow::Ok(serde_json::from_str::<Value>(v["body"].as_str().unwrap_or("{}"))?)
        };
        let theirs = get(branch.to_string(), "/_mapping").await?;
        let mut newer = std::collections::BTreeSet::new();
        if let Some(since) = self.0.get(&format!("/v1/search/clusters/{}", seg(branch))).await?["parent_at"].as_i64() {
            let listed = get(parent.to_string(), "/_cat/indices?h=index,creation.date&format=json&expand_wildcards=all").await?;
            for x in listed.as_array().into_iter().flatten() {
                // `_cat` answers numbers as strings; the creation date is in milliseconds.
                let made = x["creation.date"].as_i64().or_else(|| x["creation.date"].as_str().and_then(|s| s.parse().ok()));
                if let (Some(i), Some(made)) = (x["index"].as_str(), made)
                    && made > since * 1000
                    && theirs.get(i).is_none()
                {
                    newer.insert(i.to_string());
                }
            }
        }
        let parents = get(parent.to_string(), "/_mapping").await?;
        Ok(Some((mapping_lines(&parents, &newer), mapping_lines(&theirs, &Default::default()))))
    }

    /// The branch's mapping lines alone, as `schema` reads them.
    async fn branch_schema(&self, _parent: &str, branch: &str) -> anyhow::Result<Option<Vec<String>>> {
        let v = self.0.post(&format!("/v1/search/clusters/{}/request", seg(branch)), json!({ "method": "GET", "path": "/_mapping" })).await?;
        anyhow::ensure!(v["status"].as_u64() == Some(200), "reading {branch}'s mappings: {}", v["status"]);
        Ok(Some(mapping_lines(&serde_json::from_str(v["body"].as_str().unwrap_or("{}"))?, &Default::default())))
    }

    /// Rewrite the masked fields in the branch's documents (`_update_by_query`, Painless): the
    /// parent's segments are shared, so the branch's rewritten documents are its own and the
    /// parent keeps its values. Run again it's harmless: masked values stay masked. Through the
    /// operator's console request, as `schema` reads: roll's own call, so no cluster password and
    /// no IP allowlist (a branch keeps its parent's, which needn't admit this node).
    async fn mask(&self, _parent: &str, branch: &str, _kept: Option<&str>, fields: &std::collections::BTreeMap<String, String>, _relations: &[roll_previews::settings::Relation], _salt: &roll_previews::mask::Salt) -> anyhow::Result<()> {
        let console = format!("/v1/search/clusters/{}/request", seg(branch));
        // `(status, body)` of one REST request on the branch.
        let run = |method: &'static str, path: String, body: Option<Value>| {
            let console = console.clone();
            async move {
                // A masked `semantic_text` field whose endpoint came without the parent's key keeps
                // its masked text unembedded, the real values' embeddings dropped (roll search's
                // `X-Roll-Unembedded`; nothing for a field that can embed).
                let mut req = json!({ "method": method, "path": path, "headers": [[search_control::UNEMBEDDED_HEADER, "drop"]] });
                if let Some(b) = body {
                    req["body"] = b;
                }
                let v = self.0.post(&console, req).await?;
                let text = v["body"].as_str().unwrap_or("").to_string();
                anyhow::Ok((v["status"].as_u64().unwrap_or(0), text))
            }
        };
        let mut masked: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        // The branch's indices, so an index whose name has dots is split off whole.
        let (_, listed) = run("GET", CAT_INDICES.into(), None).await?;
        let indices: Vec<String> = serde_json::from_str::<Vec<Value>>(&listed).unwrap_or_default().iter().filter_map(|x| x["index"].as_str().map(str::to_string)).collect();
        for (spec, rule) in fields {
            let Some((index, path)) = roll_previews::mask::split_mask(spec, &indices).filter(|(i, _)| !i.is_empty()) else { anyhow::bail!("{spec:?} isn't index.field") };
            // Every document, not those `exists` finds: a field that isn't indexed (or has no doc
            // values) is in `_source` all the same.
            let body = json!({
                "query": { "match_all": {} },
                "script": { "lang": "painless", "source": SEARCH_MASK_SCRIPT, "params": { "path": path.split('.').collect::<Vec<_>>(), "rule": rule } },
            });
            let (status, text) = run("POST", format!("/{}/_update_by_query?conflicts=proceed&refresh=true", seg(index)), Some(body)).await?;
            // An index the branch doesn't have holds nothing to mask.
            if status == 404 {
                continue;
            }
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            // A document skipped on a version conflict kept its value: masking isn't done.
            let failures = v["failures"].as_array().map_or(0, Vec::len);
            let conflicts = v["version_conflicts"].as_u64().unwrap_or(0);
            anyhow::ensure!((200..300).contains(&status) && failures == 0 && conflicts == 0, "masking {spec}: {status} {}", text.chars().take(300).collect::<String>());
            masked.insert(index);
        }
        // The documents as they were stay in the segments the branch shares with its parent,
        // marked deleted only in the branch, and a term dictionary keeps their terms
        // (`_terms_enum`, suggesters): every segment that holds one is rewritten as the branch's
        // own without it (as Postgres masking's VACUUM FULL), the parent's untouched.
        for index in masked {
            let (status, _) = run("PUT", format!("/{}/_settings", seg(index)), Some(json!({ "index.merge.policy.expunge_deletes_allowed": 0.0 }))).await?;
            anyhow::ensure!((200..300).contains(&status), "masking {index}: its merge policy: {status}");
            let (status, text) = run("POST", format!("/{}/_forcemerge?only_expunge_deletes=true", seg(index)), None).await?;
            anyhow::ensure!((200..300).contains(&status), "masking {index}: expunging what was masked: {status} {}", text.chars().take(300).collect::<String>());
        }
        Ok(())
    }

    async fn usage(&self, _parent: &str, branch: &str) -> anyhow::Result<Usage> {
        let c = self.0.get(&format!("/v1/search/clusters/{}", seg(branch))).await?;
        // What the branch wrote, when roll search says (`own_bytes`); else everything it
        // references, the parent's shared segments included (an overestimate).
        let bytes = c["own_bytes"].as_i64().or_else(|| c["stored_bytes"].as_i64()).unwrap_or(0);
        Ok(Usage { bytes, storage_usd_month: gb(bytes) * 0.023, active_usd_hour: 0.0, month_to_date_usd: 0.0 })
    }
}

#[cfg(test)]
mod tests {
    use super::bucket_name;

    /// A branch's record has the ids that end a search branch's keys, found in it as before, and nothing that isn't read.
    #[test]
    fn a_branchs_record_keeps_only_what_is_read_of_it() {
        use super::{browser_key_ids, data_key_id, renewed};
        use base64::Engine as _;
        use serde_json::{Value, json};
        let browser = json!([{ "name": "site", "id": "bk_1" }, { "name": "app", "id": "bk_2" }]).to_string();
        let key = base64::engine::general_purpose::STANDARD.encode("dk_1@logs:more");
        let with_key = json!({ "ELASTICSEARCH_URL": "https://x", "ELASTICSEARCH_API_KEY": key, "ROLL_SEARCH_BROWSER_KEYS": browser });
        let with_user = json!({ "ELASTICSEARCH_URL": "https://x", "OPENSEARCH_USERNAME": "dk_2@logs" });
        for (kept, id, browser) in [(with_key, "dk_1", vec!["bk_1", "bk_2"]), (with_user, "dk_2", vec![])] {
            let record = json!({ "id": "c_1", "name": "pr-7", "kept": kept.to_string(), "masked": { "fields": 2, "rules": "r" } }).to_string();
            let now = renewed(true, &record).unwrap().expect("it had more");
            let read: Value = serde_json::from_str(&now).unwrap();
            assert_eq!((&read["id"], &read["name"], &read["masked"]["fields"]), (&json!("c_1"), &json!("pr-7"), &json!(2)));
            let ends: Value = serde_json::from_str(read["kept"].as_str().unwrap()).unwrap();
            assert!(ends.as_object().unwrap().len() < kept.as_object().unwrap().len() && !ends.to_string().contains(&key), "{ends}");
            for v in [&kept, &ends] {
                assert_eq!((data_key_id(v).as_deref(), browser_key_ids(v)), (Some(id), browser.iter().map(|b| b.to_string()).collect()), "{v}");
            }
            assert_eq!(renewed(true, &now).unwrap(), None, "once");
        }
        let queue = json!({ "id": "pr-7", "name": "pr-7", "kept": "more" }).to_string();
        let now: Value = serde_json::from_str(&renewed(false, &queue).unwrap().unwrap()).unwrap();
        assert_eq!(now, json!({ "id": "pr-7", "name": "pr-7", "kept": null }));
        assert_eq!((renewed(false, &now.to_string()).unwrap(), renewed(false, r#"{"name":"pr-7"}"#).unwrap()), (None, None));
        assert!(renewed(true, "no record").is_err());
    }

    /// A queue's copy is the vhost that was made for it, and no other that has its name: another is neither taken, nor filled, nor deleted.
    #[tokio::test]
    async fn a_queues_copy_is_the_vhost_that_was_made_for_it() {
        use roll_previews::Mode;
        use roll_previews::ports::Brancher as _;
        use serde_json::json;
        let broker = mq_core::Broker::start(mq_core::BrokerConfig::default(), mq_core::meta::MemMeta::new(), mq_core::log::MemStore::new()).await.unwrap();
        let control = mq_control::QueuesControl::with_config(broker.clone(), Default::default(), Default::default()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        // (The gate says it's the operator.)
        let app = mq_control::api::router(control).layer(axum::Extension(roll_auth::Operator));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = super::super::Api::new(at);
        api.post("/v1/queues/vhosts", json!({ "name": "orders" })).await.unwrap();
        api.post("/v1/queues/vhosts/orders/queues", json!({ "name": "jobs" })).await.unwrap();
        let parent = broker.of("orders").unwrap().id.unwrap();
        let q = super::Queue(api.clone());
        let queues = |name: &str| broker.vhost(name).map(|vh| vh.queue_count());

        let copy = q.branch(&parent, "pv-1", Mode::Branch).await.unwrap();
        assert_eq!((Some(&copy.r#ref), queues("pv-1")), (broker.of("pv-1").unwrap().id.as_ref(), Some(1)));
        // Made, and the recording got lost: it's found again, and it's the same.
        assert_eq!(q.find(&parent, "pv-1").await.unwrap(), Some(copy.r#ref.clone()));
        assert_eq!(q.branch(&parent, "pv-1", Mode::Branch).await.unwrap().r#ref, copy.r#ref);

        // It's deleted, and somebody makes a vhost of that name.
        broker.delete_vhost("pv-1").await.unwrap();
        let info = mq_core::vhost::VHostInfo { name: "pv-1".into(), ..Default::default() };
        broker.make_vhost(info, Some(mq_core::vhost::PROJECT)).await.unwrap();
        q.delete(&parent, &copy.r#ref, "pv-1").await.unwrap();
        assert!(q.find(&parent, "pv-1").await.unwrap().is_none() && q.branch(&parent, "pv-1", Mode::Branch).await.is_err());
        assert!(q.reset(&parent, &copy.r#ref, None, "pv-1", Mode::Branch).await.is_err());
        assert_eq!((q.usage(&parent, &copy.r#ref).await.unwrap().bytes, queues("pv-1")), (0, Some(0)), "it's as it was");

        // The parent itself, and what isn't the copy of that name, are never deleted.
        assert!(q.delete(&parent, &parent, "orders").await.is_err() && q.delete(&parent, &broker.of("pv-1").unwrap().id.unwrap(), "pv-2").await.is_err());
        let copy = q.branch(&parent, "pv-2", Mode::Branch).await.unwrap();
        q.delete(&parent, &copy.r#ref, "pv-2").await.unwrap();
        assert_eq!((queues("pv-2"), queues("orders")), (None, Some(1)));
    }

    /// A NoSQL branch left by a crash is taken over only if it holds what's asked for now: never
    /// a whole copy where the project's rules say structure only, nor the other way round.
    #[tokio::test]
    async fn a_nosql_branch_found_again_holds_what_is_asked_for() {
        use axum::http::StatusCode;
        use axum::routing::{get, post};
        use roll_previews::Mode;
        use roll_previews::ports::Brancher as _;
        use serde_json::{Value, json};
        use std::sync::{Arc, Mutex};
        // The branch that is there, if any, and how many were made.
        let there: Arc<Mutex<(Option<Value>, u32)>> = Default::default();
        let (t1, t2, t3) = (there.clone(), there.clone(), there.clone());
        let app = axum::Router::new()
            .route(
                "/v1/nosql/databases/{id}",
                get(move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let d = if id == "nparent" { Some(json!({ "id": "nparent" })) } else { t1.lock().unwrap().0.clone() };
                    async move { d.map(axum::Json).ok_or(StatusCode::NOT_FOUND) }
                })
                .delete(move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let mut t = t2.lock().unwrap();
                    assert_eq!(t.0.take().unwrap()["id"], id);
                    async { StatusCode::NO_CONTENT }
                }),
            )
            .route(
                "/v1/nosql/databases/nparent/branches",
                post(move |axum::Json(b): axum::Json<Value>| {
                    let mut t = t3.lock().unwrap();
                    let made = t.0.is_none().then(|| {
                        t.1 += 1;
                        t.0 = Some(json!({ "id": format!("nbranch{}", t.1), "name": b["name"], "parent_id": "nparent", "schema_only": b["schema_only"], "own_logins_at": 1 }));
                        axum::Json(t.0.clone())
                    });
                    async move { made.ok_or(StatusCode::CONFLICT) }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let nosql = super::Nosql(super::super::Api::new(addr));
        for (left, asked, kept) in [(Mode::Branch, Mode::Branch, true), (Mode::Branch, Mode::Schema, false), (Mode::Schema, Mode::Branch, false), (Mode::Schema, Mode::Schema, false)] {
            there.lock().unwrap().0 = None;
            let first = nosql.branch("nparent", "pv-x", left).await.unwrap().r#ref;
            let found = nosql.branch("nparent", "pv-x", asked).await.unwrap().r#ref;
            assert_eq!(first == found, kept, "{left:?} then {asked:?}");
            let d = there.lock().unwrap().0.clone().unwrap();
            assert_eq!((d["id"].as_str(), d["schema_only"].as_bool()), (Some(found.as_str()), Some(asked == Mode::Schema)), "{left:?} then {asked:?}");
        }
    }
    /// A preview's NoSQL branch is made with logins of its own, and one found after a crash gets them
    /// before it's handed out. One from before branches had them keeps the password its services run
    /// with, whatever pass comes by, until it's reset, and then never changes again.
    #[tokio::test]
    async fn a_nosql_branch_has_logins_of_its_own() {
        use axum::extract::Path;
        use axum::routing::{get, post};
        use roll_previews::Mode;
        use roll_previews::ports::Brancher as _;
        use serde_json::{Value, json};
        use std::sync::{Arc, Mutex};
        // The branch as roll nosql has it, and what it was asked.
        let there: Arc<Mutex<Value>> = Arc::new(Mutex::new(Value::Null));
        let asked: Arc<Mutex<Vec<(&str, bool)>>> = Arc::default();
        let (g, m, p) = (there.clone(), there.clone(), there.clone());
        let (a, b, c) = (asked.clone(), asked.clone(), asked.clone());
        let made = |own: bool| json!({ "id": "nb", "name": "pv-1", "parent_id": "np", "own_logins_at": own.then_some(5), "credentials": { "username": "cassandra@nb", "password": if own { "own" } else { "shared" } } });
        let app = axum::Router::new()
            .route(
                "/v1/nosql/databases/{d}",
                get(move |Path(d): Path<String>| {
                    let v = if d == "np" { json!({ "id": "np", "name": "prod" }) } else { g.lock().unwrap().clone() };
                    async move { axum::Json(v) }
                }),
            )
            .route(
                "/v1/nosql/databases/{d}/branches",
                post(move |axum::Json(body): axum::Json<Value>| {
                    let mut there = m.lock().unwrap();
                    let taken = !there.is_null();
                    a.lock().unwrap().push(("branch", body["own_logins"] == true));
                    if !taken {
                        *there = made(body["own_logins"] == true);
                    }
                    let v = there.clone();
                    async move { if taken { (axum::http::StatusCode::CONFLICT, axum::Json(json!({ "error": "a database named pv-1 already exists" }))) } else { (axum::http::StatusCode::OK, axum::Json(v)) } }
                }),
            )
            .route(
                "/v1/nosql/databases/{d}/password",
                post(move |axum::Json(body): axum::Json<Value>| {
                    let own = body["own_logins"] == true;
                    b.lock().unwrap().push(("password", own));
                    *p.lock().unwrap() = made(own);
                    async move { axum::Json(made(own)) }
                }),
            )
            .route(
                "/v1/nosql/databases/{d}/reset",
                post(move || {
                    c.lock().unwrap().push(("reset", false));
                    async { axum::Json(json!({})) }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let nosql = super::Nosql(super::super::Api::new(addr));
        let took = || std::mem::take(&mut *asked.lock().unwrap());
        let password = async || nosql.connect("np", "nb", None).await.unwrap().into_iter().find(|(k, _)| k == "CASSANDRA_PASSWORD").unwrap().1;

        nosql.branch("np", "pv-1", Mode::Branch).await.unwrap();
        assert_eq!((password().await.as_str(), took()), ("own", vec![("branch", true)]));
        // Left by a server that knew nothing of them, before anybody had it.
        *there.lock().unwrap() = made(false);
        nosql.branch("np", "pv-1", Mode::Branch).await.unwrap();
        assert_eq!((password().await.as_str(), took()), ("own", vec![("branch", true), ("password", true)]));
        // A preview that runs: its passes leave its password alone, and its reset gives it its own, once.
        *there.lock().unwrap() = made(false);
        assert!(nosql.credentials("np", "nb", "pv-1").await.unwrap().is_none());
        assert_eq!((password().await.as_str(), took()), ("shared", vec![]));
        for asks in [vec![("reset", false), ("password", true)], vec![("reset", false)]] {
            nosql.reset("np", "nb", None, "pv-1", Mode::Branch).await.unwrap();
            assert_eq!((password().await.as_str(), took()), ("own", asks));
        }
        // From a server that doesn't know them yet: a new preview waits for one that does, and one that's
        // reset keeps what it has.
        there.lock().unwrap().as_object_mut().unwrap().remove("own_logins_at");
        assert!(nosql.branch("np", "pv-1", Mode::Branch).await.is_err());
        nosql.reset("np", "nb", None, "pv-1", Mode::Branch).await.unwrap();
        assert_eq!(took(), [("branch", true), ("reset", false)]);
    }

    /// A preview's search branch gives its services a data-only credential, never the branch's
    /// own login, and no link at all when roll search can't make one (or makes a wider one,
    /// revoked at once).
    #[tokio::test]
    async fn a_search_branch_gives_only_a_data_credential() {
        use axum::routing::{delete, get, post};
        use std::sync::{Arc, Mutex};
        let answer: Arc<Mutex<(u16, serde_json::Value)>> = Arc::new(Mutex::new((200, serde_json::json!({}))));
        let revoked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let (a, r) = (answer.clone(), revoked.clone());
        let (r2, r3) = (revoked.clone(), revoked.clone());
        let app = axum::Router::new()
            .route("/v1/search/clusters/{id}", get(|| async { axum::Json(serde_json::json!({ "id": "srch_b", "name": "pv-x", "parent_id": "srch_p" })) }))
            .route("/v1/search/clusters/{id}/password", post(move || async move { r2.lock().unwrap().push("password".into()); axum::Json(serde_json::json!({})) }))
            .route("/v1/search/clusters/{id}", delete(move || async move { r3.lock().unwrap().push("cluster".into()); axum::http::StatusCode::NO_CONTENT }))
            .route(
                "/v1/search/clusters/{id}/keys",
                post(move || {
                    let a = a.clone();
                    async move {
                        let (code, body) = a.lock().unwrap().clone();
                        (axum::http::StatusCode::from_u16(code).unwrap(), axum::Json(body))
                    }
                }),
            )
            .route(
                "/v1/search/clusters/{id}/keys/{key}",
                delete(move |axum::extract::Path((_, key)): axum::extract::Path<(String, String)>| {
                    let r = r.clone();
                    async move {
                        r.lock().unwrap().push(key);
                        axum::http::StatusCode::NO_CONTENT
                    }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let search = super::Search(super::super::Api::new(addr));
        let branch = serde_json::json!({ "id": "srch_b", "url": "http://search.test:9200", "username": "srch_b", "password": "superuser-secret" });
        let kept = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        // A data key: the URL without the branch's login, the key beside it.
        *answer.lock().unwrap() = (200, serde_json::json!({ "id": "key_1", "access": "data", "api_key": "data-key" }));
        let held = roll_previews::names::search_link_holds_branch_login;
        let made = search.kept_with_key(&branch, "pv-x").await.unwrap();
        assert!(!held(&made), "never made again for it");
        assert_eq!(kept(&made), serde_json::json!({ "ELASTICSEARCH_URL": "http://search.test:9200", "ELASTICSEARCH_API_KEY": "data-key" }));
        // OpenSearch's data user: that user in the URL, never the branch's.
        *answer.lock().unwrap() = (200, serde_json::json!({ "id": "key_2", "access": "data", "username": "pv@srch_b", "password": "data-pass" }));
        let k = search.kept_with_key(&branch, "pv-x").await.unwrap();
        assert!(k.contains("pv%40srch_b:data-pass@") && !k.contains("superuser-secret") && !held(&k), "{k}");
        // Links made before (the branch's login in the URL) are: an open preview's branch is
        // made again, so the login stops working.
        assert!(held(r#"{"ELASTICSEARCH_URL":"http://srch_b:pw@search.test:9200"}"#));
        assert!(held(r#"{"ELASTICSEARCH_URL":"http://srch_b:pw@search.test:9200","ELASTICSEARCH_API_KEY":"data-key"}"#));
        assert!(held(r#"{"ELASTICSEARCH_URL":"http://srch_b:pw@search.test:9200","OPENSEARCH_USERNAME":"pv_data","OPENSEARCH_PASSWORD":"d"}"#));
        // None made: no link (the branch fails and is made again), never the login.
        *answer.lock().unwrap() = (500, serde_json::json!({ "error": "keys are off" }));
        assert!(search.kept_with_key(&branch, "pv-x").await.is_err());
        // A wider one: revoked at once, and no link.
        *answer.lock().unwrap() = (200, serde_json::json!({ "id": "key_3", "access": "admin", "api_key": "admin-key" }));
        assert!(search.kept_with_key(&branch, "pv-x").await.is_err());
        assert_eq!(revoked.lock().unwrap().clone(), vec!["key_3".to_string()]);
        // Deleted (or reset): roll search keeps it restorable, so the data key previews handed
        // out is revoked (by the id in it) and the branch's password changed before the delete.
        revoked.lock().unwrap().clear();
        use roll_previews::ports::Brancher as _;
        let key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "key_1@pv-x:secret");
        search.retire("srch_p", "srch_b", Some(&serde_json::json!({ "ELASTICSEARCH_URL": "http://search.test:9200", "ELASTICSEARCH_API_KEY": key }).to_string())).await.unwrap();
        search.retire("srch_p", "srch_b", Some(&serde_json::json!({ "OPENSEARCH_USERNAME": "pv@pv-x" }).to_string())).await.unwrap();
        search.delete("srch_p", "srch_b", "pv-x").await.unwrap();
        assert_eq!(revoked.lock().unwrap().clone(), ["key_1", "pv", "password", "cluster"].map(String::from).to_vec());
    }

    /// A search branch's own browser keys reach the preview as variables. Its allowed origins
    /// become its parent's plus the origins of the preview's pages (normalised; a URL that isn't
    /// one skipped; set once, not again when nothing moved), and off once the parent's are; stale
    /// copies are pruned at most once a minute. The keys are revoked with the branch, the ones
    /// never recorded too, and a branch whose keys couldn't be made gives its data key back.
    #[tokio::test]
    async fn a_search_branch_gets_browser_keys_of_its_own_for_the_previews_pages() {
        use axum::routing::{delete, get, post};
        use roll_previews::ports::Brancher as _;
        use std::sync::{Arc, Mutex};
        type Shared<T> = Arc<Mutex<T>>;
        let branch_cors: Shared<serde_json::Value> = Arc::new(Mutex::new(serde_json::json!({ "allow_origin": ["https://shop.example.com"] })));
        let parent_cors: Shared<serde_json::Value> = Arc::new(Mutex::new(serde_json::json!({ "allow_origin": ["https://shop.example.com"], "max_age": 60 })));
        let (patched, revoked, pruned): (Shared<Vec<serde_json::Value>>, Shared<Vec<String>>, Shared<u32>) = Default::default();
        let copy_fails = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (c1, c2, pc, p1, r1, r2, pr, cf) = (branch_cors.clone(), branch_cors.clone(), parent_cors.clone(), patched.clone(), revoked.clone(), revoked.clone(), pruned.clone(), copy_fails.clone());
        let data_key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "key_1@pv-x:secret");
        let dk = data_key.clone();
        let app = axum::Router::new()
            .route("/v1/search/clusters/{id}/keys", post(move || { let dk = dk.clone(); async move { axum::Json(serde_json::json!({ "id": "key_1", "access": "data", "api_key": dk })) } }))
            .route(
                "/v1/search/clusters/{id}/browser-keys/from-parent",
                post(move || {
                    let cf = cf.clone();
                    async move {
                        if cf.load(std::sync::atomic::Ordering::SeqCst) {
                            return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, axum::Json(serde_json::json!({ "error": "the parent's keys couldn't be read" })));
                        }
                        (axum::http::StatusCode::OK, axum::Json(serde_json::json!({ "keys": [{ "parent_key": "bk_p", "id": "bk_b", "name": "site", "api_key": "browser-key", "derivable": true, "signing_secret": "rdks_b" }] })))
                    }
                }),
            )
            .route("/v1/search/clusters/{id}/browser-keys/from-parent/prune", post(move || { let pr = pr.clone(); async move { *pr.lock().unwrap() += 1; axum::Json(serde_json::json!({ "revoked": [] })) } }))
            // What the branch holds: the recorded key, and one made just before a crash.
            .route("/v1/search/clusters/{id}/browser-keys", get(|| async { axum::Json(serde_json::json!({ "keys": [{ "id": "bk_b", "from_parent": "bk_p" }, { "id": "bk_lost", "from_parent": "bk_p" }, { "id": "bk_mine" }] })) }))
            .route(
                "/v1/search/clusters/{id}",
                get(move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let (c, pc) = (c1.clone(), pc.clone());
                    async move {
                        axum::Json(match id.as_str() {
                            "srch_p" => serde_json::json!({ "id": "srch_p", "cors": pc.lock().unwrap().clone() }),
                            _ => serde_json::json!({ "id": "srch_b", "cors": c.lock().unwrap().clone() }),
                        })
                    }
                })
                .patch(move |axum::Json(body): axum::Json<serde_json::Value>| {
                    let (c, p) = (c2.clone(), p1.clone());
                    async move {
                        *c.lock().unwrap() = body["cors"].clone();
                        p.lock().unwrap().push(body);
                        axum::Json(serde_json::json!({}))
                    }
                }),
            )
            .route("/v1/search/clusters/{id}/browser-keys/{key}", delete(move |axum::extract::Path((_, key)): axum::extract::Path<(String, String)>| { let r = r1.clone(); async move { r.lock().unwrap().push(key); axum::http::StatusCode::NO_CONTENT } }))
            .route("/v1/search/clusters/{id}/keys/{key}", delete(move |axum::extract::Path((_, key)): axum::extract::Path<(String, String)>| { let r = r2.clone(); async move { r.lock().unwrap().push(key); axum::http::StatusCode::NO_CONTENT } }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let search = super::Search(super::super::Api::new(addr));
        let branch = serde_json::json!({ "id": "srch_b", "url": "http://search.test:9200" });
        let kept = search.kept_for(&branch, "pv-x").await.unwrap();
        let vars: std::collections::BTreeMap<String, String> = search.connect("srch_p", "srch_b", Some(&kept)).await.unwrap().into_iter().collect();
        assert_eq!((vars["ROLL_SEARCH_BROWSER_KEY"].as_str(), vars["ROLL_SEARCH_BROWSER_KEY_ID"].as_str(), vars["ROLL_SEARCH_SIGNING_SECRET"].as_str()), ("browser-key", "bk_b", "rdks_b"));
        assert!(vars["ROLL_SEARCH_BROWSER_KEYS"].contains("\"api_key\":\"browser-key\""), "{vars:?}");
        // The pages' origins beside the parent's: a default port dropped, a path ignored, what
        // isn't a URL skipped; set once, not again when nothing moved; pruned once a minute.
        let urls = ["https://Web-PV-X.preview.test:443/docs?q=1", "not a url", "ftp://files.test/"].map(String::from);
        search.serve("srch_p", "srch_b", Some(&kept), &urls).await.unwrap();
        search.serve("srch_p", "srch_b", Some(&kept), &urls).await.unwrap();
        assert_eq!(patched.lock().unwrap().clone(), vec![serde_json::json!({ "cors": { "allow_origin": ["https://shop.example.com", "https://web-pv-x.preview.test"], "max_age": 60 } })]);
        assert_eq!(*pruned.lock().unwrap(), 1, "at most once a minute");
        assert!(search.serve("srch_b", "srch_b", Some(&kept), &urls).await.is_err(), "never the parent's own origins");
        // The parent turned its CORS off: so does the branch.
        *parent_cors.lock().unwrap() = serde_json::Value::Null;
        search.serve("srch_p", "srch_b", Some(&kept), &urls).await.unwrap();
        assert_eq!(patched.lock().unwrap().last().cloned(), Some(serde_json::json!({ "cors": null })));
        // Revoked with the branch, as its data key is: the ones never recorded too.
        search.retire("srch_p", "srch_b", Some(&kept)).await.unwrap();
        let mut gone = revoked.lock().unwrap().clone();
        gone.sort();
        assert_eq!(gone, ["bk_b", "bk_lost", "key_1"].map(String::from).to_vec());
        // No browser keys made: no link, and the data key just made is given back.
        revoked.lock().unwrap().clear();
        copy_fails.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(search.kept_for(&branch, "pv-x").await.is_err());
        assert!(revoked.lock().unwrap().contains(&"key_1".to_string()), "{:?}", revoked.lock().unwrap());
    }

    /// Previews' masking over a real roll search (in process): on a branch of a seeded cluster,
    /// no original value is left in `_source`, `_terms_enum` or a terms aggregation on the
    /// `.keyword`, for a text field, an address inside an array of objects, a field under a dotted
    /// key and an index whose name has a dot; the parent keeps every original.
    /// A browsed table's name is quoted, never run: one with quotes stays one identifier.
    #[test]
    fn a_browsed_tables_name_is_quoted() {
        assert_eq!(super::browse_rows_sql("public.users").as_deref(), Some("SELECT * FROM \"public\".\"users\" LIMIT 51"));
        assert_eq!(super::browse_rows_sql("a\"b.c; DROP TABLE x").as_deref(), Some("SELECT * FROM \"a\"\"b\".\"c; DROP TABLE x\" LIMIT 51"));
        assert!(super::browse_rows_sql("users").is_none());
    }

    /// SQL on a preview's branch goes to that branch's own endpoint, signed in as its own role
    /// (`app_role`, never `read_only`'s or the superuser's), within previews' bound; never to
    /// another branch's endpoint, never to the project's root branch; Postgres's word on the SQL
    /// is the asker's (`SqlRefused`).
    #[tokio::test]
    async fn a_branch_query_runs_as_the_branchs_own_role() {
        use roll_previews::ports::Brancher;
        let seen: std::sync::Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>> = Default::default();
        let s2 = seen.clone();
        let branch = |id: &str, parent: serde_json::Value, ep: &str| serde_json::json!({ "id": id, "parent_id": parent, "endpoint": { "id": ep }, "app_connection_uri": format!("postgres://{id}:pw@h/main") });
        let branches = serde_json::json!([branch("br_main", serde_json::Value::Null, "ep_main"), branch("br_pv", "br_main".into(), "ep_pv"), branch("br_other", "br_main".into(), "ep_other")]);
        let app = axum::Router::new()
            .route("/v1/projects/{p}", axum::routing::get(move || std::future::ready(axum::Json(serde_json::json!({ "branches": branches.clone() })))))
            .route(
                "/v1/endpoints/{ep}/query",
                axum::routing::post(move |axum::extract::Path(ep): axum::extract::Path<String>, axum::Json(body): axum::Json<serde_json::Value>| {
                    let s = s2.clone();
                    async move {
                        let bad = body["sql"].as_str().unwrap_or_default().ends_with("SELEC 1");
                        s.lock().unwrap().push((ep, body));
                        if bad {
                            return (axum::http::StatusCode::BAD_REQUEST, axum::Json(serde_json::json!({ "error": "42601: syntax error at or near \"SELEC\"" })));
                        }
                        let results = serde_json::json!([{ "columns": [], "rows": [], "affected": 0 }, { "columns": ["who"], "rows": [["br_pv"]], "affected": 1 }]);
                        (axum::http::StatusCode::OK, axum::Json(serde_json::json!({ "results": results, "took_ms": 4, "cut": true })))
                    }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let pg = super::Postgres(super::super::Api::new(addr), super::Su::Route);

        let out = pg.query("prj", "br_pv", "SELECT current_user").await.unwrap().unwrap();
        assert_eq!((out.results.len(), out.results[0].rows.clone(), out.cut), (1, vec![vec![Some("br_pv".to_string())]], true), "the path's SET isn't the asker's");
        let (ep, body) = seen.lock().unwrap()[0].clone();
        assert_eq!(ep, "ep_pv", "the branch's own endpoint");
        assert!(body["app_role"] == true && body.get("read_only").is_none(), "as the branch's own role: {body}");
        assert_eq!(body["bound"], serde_json::json!({ "rows": 500, "bytes": 1 << 20, "ms": 15_000 }));
        assert!(body["sql"].as_str().unwrap().ends_with("; SELECT current_user"), "{body}");
        assert!(pg.query("prj", "br_main", "SELECT 1").await.is_err(), "the project's root branch isn't a preview's");
        let refused = pg.query("prj", "br_pv", "SELEC 1").await.unwrap_err();
        assert!(refused.downcast_ref::<roll_previews::ports::SqlRefused>().is_some_and(|r| r.0.contains("syntax error")), "{refused:#}");
        assert_eq!(seen.lock().unwrap().iter().map(|(ep, _)| ep.as_str()).collect::<Vec<_>>(), ["ep_pv", "ep_pv"]);
    }

    /// A real roll search in process: its control and its `/v1/search` API's address.
    /// roll search's routes are called in process as roll's own work (the operator, marked
    /// `InProcess`), never over loopback, where search could only see the operator's token from
    /// 127.0.0.1 and a cluster's IP allowlist would have to let loopback through.
    #[tokio::test]
    async fn search_is_called_in_process_as_roll() {
        let routes = std::sync::Arc::new(std::sync::OnceLock::new());
        let seen = |req: axum::extract::Request| async move {
            let e = req.extensions();
            axum::Json(serde_json::json!({ "operator": e.get::<roll_auth::Operator>().is_some(), "roll": e.get::<search_control::audit::InProcess>().is_some() }))
        };
        // Nothing listens on loopback here: an HTTP call would fail.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = l.local_addr().unwrap();
        drop(l);
        let api = super::super::Api::new(dead).in_process(routes.clone());
        // Called before rolld has built its routes (as it starts): it waits for them rather than
        // go over loopback.
        let later = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let _ = routes.set(axum::Router::new().route("/v1/search/clusters/{c}", axum::routing::get(seen)));
        });
        let v = api.get("/v1/search/clusters/srch_b").await.unwrap();
        assert_eq!(v, serde_json::json!({ "operator": true, "roll": true }));
        later.await.unwrap();
        assert!(api.get("/v1/projects/prj_x").await.is_err(), "other products still go over loopback");
    }

    /// Where a preview's rule shows more of a column than the database's own mask, what that hides
    /// is hidden too, and the rest of what the database hides by now is hidden in the branch too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_nosql_branch_shows_no_more_than_its_database() {
        use roll_previews::ports::Brancher as _;
        use serde_json::json;
        let home = tempfile::tempdir().unwrap();
        let mut cfg = nosql_control::NosqlConfig::local(home.path().to_path_buf());
        cfg.gc_interval = None;
        let control = nosql_control::Control::new(cfg, nosql_storage::test_objects("previews-parents-mask")).await.unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = super::super::Api::new(l.local_addr().unwrap());
        let router = nosql_control::api::router(control.clone());
        tokio::spawn(async move { axum::serve(l, router).await });
        let nosql = super::Nosql(api.clone());
        let parent = super::s(&api.post("/v1/nosql/databases", json!({ "name": "shop" })).await.unwrap()["id"]).unwrap();
        let branch = nosql.branch(&parent, "pv-1", roll_previews::Mode::Branch).await.unwrap().r#ref;
        // Hidden on the database since: the branch doesn't have these yet.
        let theirs = json!({ "app.users.email": "mask_default()", "app.users.name": "mask_inner(1, 1)", "app.users.phone": "mask_null()", "app.users.city": "mask_inner(2, 0)" });
        api.call(axum::http::Method::PATCH, &format!("/v1/nosql/databases/{parent}"), Some(json!({ "masking": theirs }))).await.unwrap();

        let rules = [("app.users.email", "mask_inner(0, 4)"), ("app.users.name", "mask_null()"), ("app.users.city", "mask_inner(0, 2)"), ("app.users.note", "mask_default()")];
        let mut columns = rules.iter().map(|(c, f)| (c.to_string(), f.to_string())).collect();
        let kept = nosql.hide_as_parent(&parent, &mut columns).await.unwrap();
        assert_eq!(kept, ["app.users.city", "app.users.email", "app.users.phone"], "one end shown by each, more shown, and named by no rule");
        nosql.mask(&parent, &branch, None, &columns, &[], &roll_previews::mask::Salt::new("salt")).await.unwrap();
        let masked = api.get(&format!("/v1/nosql/databases/{branch}")).await.unwrap()["masking"].clone();
        let hidden = json!({ "app.users.email": "mask_default()", "app.users.name": "mask_null()", "app.users.phone": "mask_null()", "app.users.city": "mask_inner(0, 0)", "app.users.note": "mask_default()" });
        assert_eq!(masked, hidden, "the stricter rule stays");
        assert!(nosql.hide_as_parent("nosql_gone", &mut columns).await.is_err(), "a database that can't be read isn't one that hides nothing");
    }

    async fn search_node(home: &std::path::Path, objects: &str) -> (std::sync::Arc<search_control::Control>, std::net::SocketAddr) {
        let mut cfg = search_control::SearchConfig::local(home.to_path_buf());
        cfg.gc_interval = None;
        cfg.unsealed_secrets = true;
        let es = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        cfg.http_port = es.local_addr().unwrap().port();
        let control = search_control::Control::new(cfg, search_store::test_objects(objects)).await.unwrap();
        tokio::spawn(search_server::serve(es, control.node.clone(), search_server::ListenOptions::default()));
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = api.local_addr().unwrap();
        let router = search_control::api::router(control.clone());
        tokio::spawn(async move { axum::serve(api, router).await });
        (control, addr)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_search_restore_point_is_put_back_in_place_and_deleted() {
        use roll_previews::ports::{Brancher as _, PutBack};
        use serde_json::{Value, json};
        let home = tempfile::tempdir().unwrap();
        let (control, addr) = search_node(home.path(), "previews-points").await;
        let search = super::Search(super::super::Api::new(addr));
        let http = reqwest::Client::new();
        http.post(format!("http://{addr}/v1/search/clusters")).json(&json!({ "name": "shop" })).send().await.unwrap().error_for_status().unwrap();
        let b = search.branch("shop", "pv-points", roll_previews::Mode::Branch).await.unwrap();
        // The preview's services' own credentials: what they write, and what they read back.
        let kept: Value = serde_json::from_str(b.kept.as_deref().unwrap()).unwrap();
        let (url, key) = (kept["ELASTICSEARCH_URL"].as_str().unwrap().to_string(), kept["ELASTICSEARCH_API_KEY"].as_str().unwrap().to_string());
        let doc = |method: reqwest::Method, id: &str| http.request(method, format!("{url}/items/_doc/{id}?refresh=true")).header("authorization", format!("ApiKey {key}"));
        let status = |r: reqwest::RequestBuilder| async move { r.send().await.unwrap().status().as_u16() };
        assert_eq!(status(doc(reqwest::Method::PUT, "seeded").json(&json!({ "n": 1 }))).await, 201);
        let point = search.snapshot("shop", &b.r#ref, "pv-points-p1").await.unwrap().unwrap();
        assert_eq!(status(doc(reqwest::Method::PUT, "later").json(&json!({ "n": 2 }))).await, 201);

        let back = search.restore("shop", &b.r#ref, b.kept.as_deref(), &point.r#ref, "pv-points", roll_previews::Mode::Branch).await.unwrap();
        assert!(matches!(back, Some(PutBack::Done(ref d)) if d.r#ref == b.r#ref && d.kept == b.kept), "in place, its credentials kept: {back:?}");
        assert_eq!(status(doc(reqwest::Method::GET, "later")).await, 404, "written after the point: gone");
        assert_eq!(status(doc(reqwest::Method::GET, "seeded")).await, 200, "the point's document, read with the services' key");

        search.delete_snapshot("shop", &b.r#ref, &point.r#ref, point.kept.as_deref(), "pv-points-p1").await.unwrap();
        let gone = http.get(format!("http://{addr}/v1/search/clusters/{}", point.r#ref)).send().await.unwrap().status().as_u16();
        assert_eq!(gone, 404, "the point's copy is deleted");
        control.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_masked_search_branch_shows_no_original_value() {
        use roll_previews::ports::Brancher as _;
        use serde_json::{Value, json};
        let home = tempfile::tempdir().unwrap();
        let (control, addr) = search_node(home.path(), "previews-mask").await;
        let http = reqwest::Client::new();
        let post = |path: String, body: Value| {
            let req = http.post(format!("http://{addr}{path}")).json(&body);
            async move {
                let r = req.send().await.unwrap();
                let (status, v) = (r.status(), r.json::<Value>().await.unwrap());
                assert!(status.is_success(), "{path}: {status} {v}");
                v
            }
        };
        // One REST request on a cluster through the operator's console: its JSON body.
        let rest = |cluster: &str, method: &'static str, path: &str, body: Value| {
            let call = post(format!("/v1/search/clusters/{cluster}/request"), json!({ "method": method, "path": path, "body": body }));
            let path = path.to_string();
            async move {
                let v = call.await;
                assert!(v["status"].as_u64().is_some_and(|s| s < 300), "{method} {path}: {v}");
                serde_json::from_str::<Value>(v["body"].as_str().unwrap()).unwrap()
            }
        };
        post("/v1/search/clusters".into(), json!({ "name": "shop" })).await;
        let originals = ["Alice Original", "1 Secret St", "2 Hidden Rd", "alice@corp.example", "alice-secret-login"];
        rest(
            "shop",
            "PUT",
            "/people/_doc/1?refresh=true",
            json!({ "name": "Alice Original", "contacts": [{ "address": "1 Secret St" }, { "address": "2 Hidden Rd" }], "meta.email": "alice@corp.example" }),
        )
        .await;
        rest("shop", "PUT", "/logs.2024/_doc/1?refresh=true", json!({ "user": "alice-secret-login" })).await;
        let branch = post("/v1/search/clusters/shop/branches".into(), json!({ "name": "pv-mask" })).await["id"].as_str().unwrap().to_string();
        let fields: std::collections::BTreeMap<String, String> =
            [("people.name", "redact"), ("people.contacts.address", "redact"), ("people.meta.email", "email"), ("logs.2024.user", "redact")].map(|(k, v)| (k.to_string(), v.to_string())).into();
        super::Search(super::super::Api::new(addr)).mask("shop", &branch, None, &fields, &[], &roll_previews::mask::Salt::new("salt")).await.unwrap();

        // Everything the branch can show of those fields, as one text.
        let shown = |cluster: String| async move {
            let mut out = vec![rest(&cluster, "POST", "/people,logs.2024/_search", json!({})).await];
            for (path, field) in [("/people/_terms_enum", "name.keyword"), ("/people/_terms_enum", "contacts.address.keyword"), ("/people/_terms_enum", "meta.email.keyword"), ("/logs.2024/_terms_enum", "user.keyword")] {
                out.push(rest(&cluster, "POST", path, json!({ "field": field })).await);
            }
            let aggs = json!({ "size": 0, "aggs": { "n": { "terms": { "field": "name.keyword" } }, "a": { "terms": { "field": "contacts.address.keyword" } }, "e": { "terms": { "field": "meta.email.keyword" } } } });
            out.push(rest(&cluster, "POST", "/people/_search", aggs).await);
            out.push(rest(&cluster, "POST", "/logs.2024/_search", json!({ "size": 0, "aggs": { "u": { "terms": { "field": "user.keyword" } } } })).await);
            Value::Array(out).to_string()
        };
        let masked = shown(branch.clone()).await;
        for o in originals {
            assert!(!masked.contains(o), "the branch still shows {o:?}: {masked}");
        }
        assert!(masked.contains("[masked]") && masked.contains("@example.invalid"), "{masked}");
        let parent = shown("shop".into()).await;
        for o in originals {
            assert!(parent.contains(o), "the parent lost {o:?}: {parent}");
        }
        control.shutdown().await.unwrap();
    }

    #[test]
    fn a_search_mapping_becomes_lines() {
        let v = serde_json::json!({
            ".kibana": { "mappings": { "properties": { "x": { "type": "text" } } } },
            "products": { "mappings": { "properties": {
                "name": { "type": "text", "fields": { "raw": { "type": "keyword" } } },
                "seller": { "properties": { "city": { "type": "text" } } }
            } } }
        });
        assert_eq!(
            super::mapping_lines(&v, &Default::default()),
            ["index products", "field products.name text", "field products.name.raw keyword", "field products.seller object", "field products.seller.city text"]
        );
    }

    #[test]
    fn bucket_branches_are_named_after_their_parent() {
        assert_eq!(bucket_name("assets", "pv-abc"), "assets-pv-abc");
        let long = "a".repeat(80);
        let n = bucket_name(&long, "pv-abcdefghijkl");
        assert_eq!(n.len(), 63);
        assert!(n.ends_with("-pv-abcdefghijkl"));
    }

    /// Every mask suggested for a real Postgres 18 schema's columns applies: masking with all of
    /// them at once ("Add all") succeeds, whatever holds the columns (generated and identity
    /// columns, a `varchar(11)` ssn, foreign keys both ways, arrays, a range, a CHECK, a domain,
    /// a unique expression, `NULLS NOT DISTINCT`, partition keys). Starts `postgres:18-alpine` in
    /// Docker and removes it: `cargo test -p rolld --bin rolld masks_on_real_postgres -- --ignored`
    /// runs it and the two below.
    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn masks_on_real_postgres_every_suggested_one_applies() {
        let server = Postgres18::start("suggested").await;
        let pg = server.connect("postgres").await;
        pg.batch_execute(
            "CREATE TABLE taxes (id bigint PRIMARY KEY, tax_id text UNIQUE);
             CREATE DOMAIN us_zip AS text CHECK (VALUE ~ '^[0-9]{5}$');
             CREATE TABLE users (
               id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
               email varchar(255) NOT NULL UNIQUE,
               ssn varchar(11) NOT NULL,
               national_id char(9),
               phone_numbers varchar(20)[] NOT NULL DEFAULT '{}',
               phones bigint[],
               born daterange,
               first_name text NOT NULL CHECK (first_name <> '***'),
               last_name text NOT NULL,
               zip_code us_zip,
               tax_id bigint NOT NULL REFERENCES taxes,
               search_vector tsvector GENERATED ALWAYS AS (to_tsvector('simple', last_name)) STORED,
               full_name text GENERATED ALWAYS AS (first_name || ' ' || last_name) STORED,
               phone text,
               date_of_birth date NOT NULL);
             CREATE UNIQUE INDEX ON users (lower(last_name));
             CREATE TABLE contacts (id int PRIMARY KEY, email text, phone bigint NOT NULL, mobile text, UNIQUE NULLS NOT DISTINCT (mobile));
             CREATE TABLE visits (id int, client_ip inet NOT NULL, born_on date NOT NULL, home_address text) PARTITION BY RANGE (born_on);
             CREATE TABLE visits_old PARTITION OF visits FOR VALUES FROM ('2000-01-01') TO ('2100-01-01') PARTITION BY HASH (home_address);
             CREATE TABLE visits_old_0 PARTITION OF visits_old FOR VALUES WITH (MODULUS 1, REMAINDER 0);
             INSERT INTO taxes VALUES (1, 'T1'), (2, 'T2');
             INSERT INTO users (email, ssn, national_id, phone_numbers, phones, born, first_name, last_name, zip_code, tax_id, phone, date_of_birth) VALUES
               ('ann@corp.example', '123-45-6789', '123456789', '{555}', '{555}', '[1990-01-01,1990-01-02)', 'Ann', 'Lee', '12345', 1, '555', '1990-01-01'),
               ('bob@corp.example', '987-65-4321', NULL, '{}', NULL, NULL, 'Bob', 'Ray', NULL, 2, NULL, '1980-02-02');
             INSERT INTO contacts VALUES (1, 'ann@corp.example', 1, NULL), (2, NULL, 2, '07700');
             INSERT INTO visits VALUES (1, '10.0.0.1', '2001-01-01', '1 Main St'), (2, '10.0.0.2', '2002-01-01', NULL);
             CREATE TABLE \"crm.people\" (id int, email text);
             CREATE TABLE notes (id int, \"contact.email\" text);",
        )
        .await
        .unwrap();

        let rows = pg.simple_query(&super::columns_sql(1000)).await.unwrap();
        let columns: Vec<_> = rows.iter().filter_map(|m| if let tokio_postgres::SimpleQueryMessage::Row(r) = m { super::column(r.get(0)?) } else { None }).collect();
        // A name with a dot no rule can name: read, said dotted (its dots as `_`), never left out.
        let dotted: Vec<&str> = columns.iter().filter(|c| c.dotted).map(|c| c.path.as_str()).collect();
        assert_eq!(dotted, ["public.crm_people.id", "public.crm_people.email", "public.notes.contact_email"]);
        assert!(columns.iter().filter(|c| c.dotted && c.path.ends_with("email")).all(|c| roll_previews::mask::suggest(roll_previews::Kind::Postgres, c).is_some()), "they look like people's data");
        let suggested: std::collections::BTreeMap<String, String> =
            columns.iter().filter(|c| !c.dotted).filter_map(|c| roll_previews::mask::suggest(roll_previews::Kind::Postgres, c).map(|x| (c.path.clone(), x.rule))).collect();
        let rule = |path: &str| suggested.get(path).map(String::as_str);
        // What it found and offered (so masking below isn't trivially all nulls).
        assert_eq!(rule("public.users.email"), Some("email"));
        assert_eq!(rule("public.users.ssn"), Some("format"), "its own shape, which fits varchar(11) as the value did");
        assert_eq!(rule("public.users.phone"), Some("phone"));
        assert_eq!(rule("public.users.phones"), Some("null"));
        assert_eq!(rule("public.contacts.mobile"), Some("hash"), "unique NULLS NOT DISTINCT: no null");
        assert_eq!(rule("public.visits.client_ip"), Some("fixed:0.0.0.0"));
        assert!(!columns.iter().any(|c| c.path == "public.users.full_name" || c.path == "public.users.id"), "generated and identity columns aren't offered");
        for held in ["users.tax_id", "users.first_name", "users.last_name", "users.zip_code", "users.phone_numbers", "visits.born_on", "visits.home_address", "taxes.id"] {
            assert_eq!(rule(&format!("public.{held}")), None, "{held}");
        }

        let plan = plan(&pg, &suggested, &roll_previews::mask::Salt::new("salt")).await;
        pg.batch_execute(&plan.update).await.unwrap_or_else(|e| panic!("masking with every suggestion fails: {e:?}\n{suggested:?}"));
        for after in &plan.after {
            pg.batch_execute(after).await.unwrap();
        }
        let email: String = pg.query_one("SELECT email FROM public.users LIMIT 1", &[]).await.unwrap().get(0);
        assert!(email.starts_with("user-") && email.ends_with("@example.invalid"), "{email}");
    }

    /// `postgres:18-alpine` in Docker, removed when dropped.
    struct Postgres18 {
        container: String,
        port: String,
    }

    impl Drop for Postgres18 {
        fn drop(&mut self) {
            let _ = std::process::Command::new("docker").args(["rm", "-fv", &self.container]).output();
        }
    }

    impl Postgres18 {
        async fn start(test: &str) -> Postgres18 {
            Self::start_named(format!("roll-previews-masks-test-{test}-{}", std::process::id())).await
        }

        async fn start_named(container: String) -> Postgres18 {
            use std::process::Command;
            let run = Command::new("docker").args(["run", "-d", "--rm", "--name", &container, "-e", "POSTGRES_PASSWORD=pw", "-p", "127.0.0.1::5432", "postgres:18-alpine"]).output().unwrap();
            assert!(run.status.success(), "docker run: {}", String::from_utf8_lossy(&run.stderr));
            let mut server = Postgres18 { container, port: String::new() };
            let port = String::from_utf8(Command::new("docker").args(["port", &server.container, "5432"]).output().unwrap().stdout).unwrap();
            server.port = port.lines().next().and_then(|l| l.rsplit(':').next()).unwrap().trim().to_string();
            for _ in 0..120 {
                if server.try_connect("postgres").await.is_some() {
                    return server;
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            panic!("postgres:18-alpine doesn't answer");
        }

        async fn try_connect(&self, database: &str) -> Option<tokio_postgres::Client> {
            let info = format!("host=127.0.0.1 port={} user=postgres password=pw dbname={database}", self.port);
            let (client, connection) = tokio_postgres::connect(&info, tokio_postgres::NoTls).await.ok()?;
            tokio::spawn(connection);
            client.simple_query("SELECT 1").await.is_ok().then_some(client)
        }

        async fn connect(&self, database: &str) -> tokio_postgres::Client {
            self.try_connect(database).await.unwrap_or_else(|| panic!("no connection to {database}"))
        }

        /// A session of `database` as `user` (`password`).
        async fn connect_as(&self, database: &str, user: &str, password: &str) -> tokio_postgres::Client {
            let info = format!("host=127.0.0.1 port={} user={user} password={password} dbname={database}", self.port);
            let (client, connection) = tokio_postgres::connect(&info, tokio_postgres::NoTls).await.unwrap();
            tokio::spawn(connection);
            client
        }

        /// The database `parent` holding what `setup` makes, with nobody connected: what
        /// [`Self::branch`] copies.
        async fn parent(&self, setup: &str) {
            self.connect("postgres").await.batch_execute("CREATE DATABASE parent").await.unwrap();
            self.connect("parent").await.batch_execute(setup).await.unwrap();
        }

        /// A copy of `parent` as it is now (a branch's stand-in: its own files), masked by `rules`
        /// with `salt` as a preview's branch is.
        async fn branch(&self, name: &str, rules: &[(&str, &str)], salt: &str) -> tokio_postgres::Client {
            self.try_branch(name, rules, salt).await.unwrap_or_else(|e| panic!("masking {name}: {e}"))
        }

        /// [`Self::branch`], or what Postgres said of the rewrite it refused.
        async fn try_branch(&self, name: &str, rules: &[(&str, &str)], salt: &str) -> Result<tokio_postgres::Client, String> {
            let admin = self.connect("postgres").await;
            // The setup's session may still be closing.
            for _ in 0..50 {
                if admin.batch_execute(&format!("CREATE DATABASE {name} TEMPLATE parent")).await.is_ok() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            let branch = self.connect(name).await;
            let rules = rules.iter().map(|(column, rule)| (column.to_string(), rule.to_string())).collect();
            let plan = plan(&branch, &rules, &roll_previews::mask::Salt::new(salt)).await;
            branch.batch_execute(&plan.update).await.map_err(|e| e.as_db_error().map_or_else(|| e.to_string(), |db| db.message().to_string()))?;
            for after in &plan.after {
                branch.batch_execute(after).await.unwrap();
            }
            Ok(branch)
        }
    }

    /// The masking plan for `rules` on the database `pg` is connected to, its foreign keys read
    /// there as `Postgres::mask` reads a branch's.
    async fn plan(pg: &tokio_postgres::Client, rules: &std::collections::BTreeMap<String, String>, salt: &roll_previews::mask::Salt) -> roll_previews::mask::Plan {
        let keys: Vec<_> = rows(pg, &super::foreign_keys_sql()).await.iter().map(|r| super::foreign_key(&r[0]).unwrap()).collect();
        roll_previews::mask::postgres(rules, &keys, salt).unwrap()
    }

    /// A query's rows, each column as text.
    async fn rows(pg: &tokio_postgres::Client, sql: &str) -> Vec<Vec<String>> {
        let rows = pg.simple_query(sql).await.unwrap();
        rows.iter().filter_map(|m| if let tokio_postgres::SimpleQueryMessage::Row(r) = m { Some((0..r.len()).map(|i| r.get(i).unwrap_or_default().to_string()).collect()) } else { None }).collect()
    }

    /// A value with every digit, lowercase and uppercase letter replaced by its class.
    fn shape(value: &str) -> String {
        value.chars().map(|c| if c.is_ascii_digit() { '9' } else if c.is_ascii_lowercase() { 'a' } else if c.is_ascii_uppercase() { 'A' } else { c }).collect()
    }

    /// A masked key keeps its foreign keys (Neon's anonymized branches), on a real Postgres 18:
    /// `users.email`'s rule is carried to every column that references it (an `orders` column
    /// with a rule of its own, a partitioned table's, a key `ON UPDATE RESTRICT` and on down to the
    /// columns that reference that one), a composite key's rules column by column, and a dense
    /// key `ON UPDATE RESTRICT` (every 2-digit code taken, so each new value is another row's old
    /// one). Every foreign key holds, each row joins the rows it joined before, the foreign keys
    /// are as they were (deferrable or not), and the parent keeps its real values. A table the
    /// rule is only carried to is still refused, named, where it calls a function no superuser
    /// owns.
    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn masks_on_real_postgres_carry_a_key_to_its_foreign_keys() {
        let server = Postgres18::start_named(format!("rpv-fk-masks-{}", std::process::id())).await;
        server
            .parent(
                "CREATE SCHEMA fk;
                 CREATE TABLE fk.users (id int PRIMARY KEY, email text NOT NULL UNIQUE, name text);
                 INSERT INTO fk.users SELECT i, 'person' || i || '@corp.example', 'Person ' || i FROM generate_series(1, 200) i;
                 CREATE TABLE fk.orders (id int PRIMARY KEY, customer_email text REFERENCES fk.users (email), total int);
                 INSERT INTO fk.orders SELECT i, CASE WHEN i % 10 = 0 THEN NULL ELSE 'person' || (1 + i % 200) || '@corp.example' END, i FROM generate_series(1, 1000) i;
                 CREATE TABLE fk.visits (id int, email text REFERENCES fk.users (email), at date NOT NULL) PARTITION BY RANGE (at);
                 CREATE TABLE fk.visits_2024 PARTITION OF fk.visits FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');
                 INSERT INTO fk.visits SELECT i, 'person' || (1 + i % 200) || '@corp.example', '2024-03-01' FROM generate_series(1, 300) i;
                 CREATE TABLE fk.profiles (email text PRIMARY KEY REFERENCES fk.users (email) ON UPDATE RESTRICT, bio text);
                 INSERT INTO fk.profiles SELECT email, 'bio' FROM fk.users WHERE id <= 150;
                 CREATE TABLE fk.follows (id int PRIMARY KEY, follower text NOT NULL REFERENCES fk.profiles (email),
                   followee text NOT NULL REFERENCES fk.profiles (email) DEFERRABLE INITIALLY IMMEDIATE);
                 INSERT INTO fk.follows SELECT i, 'person' || i || '@corp.example', 'person' || (151 - i) || '@corp.example' FROM generate_series(1, 150) i;
                 CREATE TABLE fk.accounts (n int NOT NULL UNIQUE, region char(2), code text, PRIMARY KEY (region, code));
                 INSERT INTO fk.accounts SELECT i, lpad((i % 100)::text, 2, '0'), 'ACC-' || i FROM generate_series(0, 199) i;
                 CREATE TABLE fk.invoices (id int PRIMARY KEY, region char(2), code text, FOREIGN KEY (region, code) REFERENCES fk.accounts);
                 INSERT INTO fk.invoices SELECT i, lpad((i % 100)::text, 2, '0'), 'ACC-' || (i % 200) FROM generate_series(1, 600) i;
                 CREATE TABLE fk.payments (id int PRIMARY KEY, region char(2), code text,
                   FOREIGN KEY (region, code) REFERENCES fk.accounts DEFERRABLE INITIALLY DEFERRED);
                 INSERT INTO fk.payments SELECT i, lpad((i % 100)::text, 2, '0'), 'ACC-' || (i % 200) FROM generate_series(1, 300) i;
                 CREATE TABLE fk.badges (n int NOT NULL UNIQUE, code char(2) PRIMARY KEY);
                 INSERT INTO fk.badges SELECT i, lpad(i::text, 2, '0') FROM generate_series(0, 99) i;
                 CREATE TABLE fk.lockers (id int PRIMARY KEY, badge char(2) NOT NULL REFERENCES fk.badges ON UPDATE RESTRICT);
                 INSERT INTO fk.lockers SELECT i, lpad((i % 100)::text, 2, '0') FROM generate_series(1, 300) i;",
            )
            .await;
        let rules = [
            ("fk.users.email", "email"),
            ("fk.orders.customer_email", "redact"),
            ("fk.profiles.email", "hash"),
            ("fk.accounts.region", "format"),
            ("fk.accounts.code", "name"),
            ("fk.badges.code", "format"),
        ];
        // Each row with the row it joins, by id; the foreign keys and their triggers as declared.
        const JOINS: [&str; 7] = [
            "SELECT string_agg(o.id || ':' || u.id, ',' ORDER BY o.id) FROM fk.orders o JOIN fk.users u ON u.email = o.customer_email",
            "SELECT string_agg(v.id || ':' || u.id, ',' ORDER BY v.id) FROM fk.visits v JOIN fk.users u ON u.email = v.email",
            "SELECT string_agg(u.id::text, ',' ORDER BY u.id) FROM fk.profiles p JOIN fk.users u ON u.email = p.email",
            "SELECT string_agg(f.id || ':' || a.id || '>' || b.id, ',' ORDER BY f.id) FROM fk.follows f JOIN fk.users a ON a.email = f.follower JOIN fk.users b ON b.email = f.followee",
            "SELECT string_agg(i.id || ':' || a.n, ',' ORDER BY i.id) FROM fk.invoices i JOIN fk.accounts a USING (region, code)",
            "SELECT string_agg(p.id || ':' || a.n, ',' ORDER BY p.id) FROM fk.payments p JOIN fk.accounts a USING (region, code)",
            "SELECT string_agg(l.id || ':' || b.n, ',' ORDER BY l.id) FROM fk.lockers l JOIN fk.badges b ON b.code = l.badge",
        ];
        const DECLARED: &str = "SELECT k.conrelid::regclass::text, k.conname, pg_get_constraintdef(k.oid), k.condeferrable::text, k.condeferred::text, k.convalidated::text FROM pg_constraint k WHERE k.contype = 'f' ORDER BY 1, 2";
        const TRIGGERS: &str = "SELECT tgrelid::regclass::text, tgname, tgdeferrable::text, tginitdeferred::text, tgenabled::text FROM pg_trigger WHERE tgisinternal ORDER BY 1, 2";
        let parent = server.connect("parent").await;
        let (mut joins, declared, triggers) = (Vec::new(), rows(&parent, DECLARED).await, rows(&parent, TRIGGERS).await);
        for j in JOINS {
            joins.push(rows(&parent, j).await);
        }
        drop(parent);

        // `email` is carried over `orders`' own `redact`, into a partition, through a key `ON
        // UPDATE RESTRICT` (over its own `hash`) and on to the columns that reference it: a
        // person's email address reads the same in every table, and each table's row joins the
        // rows it joined before.
        let branch = server.branch("pv_fk", &rules, "rpv-fk-salt").await;
        for (j, before) in JOINS.iter().zip(&joins) {
            assert_eq!(&rows(&branch, j).await, before, "{j}");
        }
        assert_eq!(rows(&branch, DECLARED).await, declared, "the foreign keys are as they were");
        assert_eq!(rows(&branch, TRIGGERS).await, triggers, "their triggers are as they were");
        for (table, column) in [("users", "email"), ("orders", "customer_email"), ("visits", "email"), ("profiles", "email"), ("follows", "follower"), ("follows", "followee")] {
            assert_eq!(rows(&branch, &format!("SELECT count(*) FROM fk.{table} WHERE {column} NOT LIKE 'user-%@example.invalid'")).await, [["0"]], "{table}.{column}");
        }
        assert_eq!(rows(&branch, "SELECT count(*) FROM fk.orders WHERE customer_email IS NULL").await, [["100"]]);
        // The composite key column by column: `code`'s word-list rule is written one-to-one on
        // both sides, `region`'s codes moved onto each other's.
        let parent = server.connect("parent").await;
        let was = rows(&parent, "SELECT id::text, region, code FROM fk.invoices ORDER BY id").await;
        let is = rows(&branch, "SELECT id::text, region, code FROM fk.invoices ORDER BY id").await;
        assert!(was.iter().zip(&is).all(|(w, i)| shape(&w[2]) == shape(&i[2])) && was.iter().zip(&is).filter(|(w, i)| w[2] != i[2]).count() > 590, "{:?}", &is[..3]);
        assert!(was.iter().zip(&is).filter(|(w, i)| w[1] != i[1]).count() > 500, "{:?}", &is[..3]);
        assert_eq!(rows(&branch, "SELECT count(DISTINCT region), count(*) FROM fk.accounts").await, [["100", "200"]]);
        let lockers = rows(&branch, "SELECT count(*) FILTER (WHERE badge <> lpad((id % 100)::text, 2, '0')) FROM fk.lockers").await;
        assert!(lockers[0][0].parse::<u32>().unwrap() > 250, "the dense codes moved: {lockers:?}");
        // Every foreign key holds, checked by Postgres again from scratch.
        branch
            .batch_execute(
                "DO $$ DECLARE k record; BEGIN FOR k IN SELECT conrelid::regclass AS rel, conname FROM pg_constraint WHERE contype = 'f' AND conparentid = 0 LOOP
                   EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I, ADD CONSTRAINT %I %s', k.rel, k.conname, k.conname,
                     (SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = k.rel AND conname = k.conname)); END LOOP; END $$",
            )
            .await
            .unwrap_or_else(|e| panic!("a foreign key no longer holds: {e:?}"));
        // The parent keeps its real values.
        assert_eq!(rows(&parent, "SELECT count(*) FROM fk.orders WHERE customer_email LIKE 'person%@corp.example'").await, [["900"]]);
        assert_eq!(rows(&parent, "SELECT count(*) FROM fk.follows WHERE follower LIKE 'person%@corp.example'").await, [["150"]]);
        assert_eq!(rows(&parent, "SELECT count(*) FROM fk.invoices WHERE code LIKE 'ACC-%'").await, [["600"]]);
        drop(branch);

        // A table the rule is only carried to is still held to the rule against owner code.
        parent
            .batch_execute(
                "CREATE ROLE fk_owner; GRANT CREATE, USAGE ON SCHEMA fk TO fk_owner;
                 SET ROLE fk_owner; CREATE FUNCTION fk.ok(text) RETURNS boolean LANGUAGE sql AS 'SELECT true'; RESET ROLE;
                 ALTER TABLE fk.orders ADD CONSTRAINT checked CHECK (fk.ok(customer_email));",
            )
            .await
            .unwrap();
        drop(parent);
        let refused = server.try_branch("pv_fk_owner", &[("fk.users.email", "email")], "rpv-fk-salt").await.expect_err("a carried table's CHECK calling owner code is refused");
        assert!(refused.contains("constraint checked on table fk.orders calls fk.ok(text)"), "{refused}");
    }

    /// A masked key whose equality isn't byte equality (`citext`: `PERSON1` references `Person1`,
    /// so the two would mask to two values and the foreign key would fail) can't carry its rule:
    /// the mask is refused, naming the foreign key, and suggestions offer no rule for the key.
    /// (Docker, as above.)
    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn masks_on_real_postgres_refuse_a_key_whose_equality_isnt_byte_equality() {
        let server = Postgres18::start("citext").await;
        server
            .parent(
                "CREATE EXTENSION citext;
                 CREATE TABLE users (handle citext PRIMARY KEY, email text);
                 CREATE TABLE posts (id int PRIMARY KEY, author citext NOT NULL REFERENCES users);
                 INSERT INTO users VALUES ('Person1', 'person1@corp.example');
                 INSERT INTO posts VALUES (1, 'PERSON1');",
            )
            .await;
        let pg = server.connect("parent").await;
        let keys: Vec<_> = rows(&pg, &super::foreign_keys_sql()).await.iter().map(|r| super::foreign_key(&r[0]).unwrap()).collect();
        let rules = [("public.users.handle".to_string(), "hash".to_string())].into_iter().collect();
        let refused = roll_previews::mask::postgres(&rules, &keys, &roll_previews::mask::Salt::new("s")).expect_err("a citext key's rule can't be carried");
        assert!(refused.starts_with("public.posts.author references public.users.handle (foreign key posts_author_fkey), whose equality isn't byte equality"), "{refused}");
        let columns: Vec<_> = rows(&pg, &super::columns_sql(100)).await.iter().filter_map(|r| super::column(&r[0])).collect();
        let handle = columns.iter().find(|c| c.path == "public.users.handle").expect("users.handle");
        assert_eq!(handle.takes, roll_previews::mask::Takes::Nothing, "{handle:?}");
    }

    /// The rules that read like the data, on a real Postgres 18: the same value masks to the same
    /// output under one salt (in another table too, so a join on it still matches) and to another
    /// under another salt; names, addresses and their parts come from the word lists; a phone, a
    /// postcode and `format` keep the value's length, separators and character classes (a phone
    /// its country code); and a unique column whose every possible value is taken is rewritten
    /// one-to-one, which a single pass would fail on.
    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn masks_on_real_postgres_read_like_the_data_and_are_the_same_per_salt() {
        let server = Postgres18::start("realistic").await;
        server
            .parent(
                "CREATE TABLE people (id int PRIMARY KEY, name text, first text, last text, phone text, address text, street text, city text, zip varchar(8), code char(2) NOT NULL UNIQUE, note text);
                 INSERT INTO people SELECT i, 'Grace Hopper ' || i, 'Grace' || i, 'Hopper' || i, '+1 (415) 555-' || lpad(i::text, 4, '0'), i || ' Amphitheatre Pkwy, Mountain View', i || ' Baker Street', 'Arlington ' || i,
                   'SW' || (i % 10) || 'A ' || (i % 10) || 'AA', lpad(i::text, 2, '0'), 'Ref AB-' || (10 + i) || '/x' FROM generate_series(0, 99) i;
                 CREATE TABLE calls (id int PRIMARY KEY, phone text);
                 INSERT INTO calls SELECT id, phone FROM people;",
            )
            .await;
        let rules = [
            ("public.people.name", "name"),
            ("public.people.first", "first_name"),
            ("public.people.last", "last_name"),
            ("public.people.phone", "phone"),
            ("public.people.address", "address"),
            ("public.people.street", "street"),
            ("public.people.city", "city"),
            ("public.people.zip", "postcode"),
            ("public.people.code", "format"),
            ("public.people.note", "format"),
            ("public.calls.phone", "phone"),
        ];
        // By their schema: masking leaves its session with only the catalog in reach.
        let people = "SELECT name, first, last, phone, address, street, city, zip, code, note FROM public.people ORDER BY id";
        let parent = rows(&server.connect("parent").await, people).await;
        let one = server.branch("one", &rules, "salt-a").await;
        let (masked, again, other) = (rows(&one, people).await, rows(&server.branch("again", &rules, "salt-a").await, people).await, rows(&server.branch("other", &rules, "salt-b").await, people).await);

        assert_eq!(masked, again, "one salt: the same output");
        let same = |a: &[Vec<String>], b: &[Vec<String>], column: usize| a.iter().zip(b).filter(|(x, y)| x[column] == y[column]).count();
        for column in 0..10 {
            assert!(same(&masked, &other, column) < 20, "column {column}: another salt, another output: {masked:?}\n{other:?}");
            assert!(same(&masked, &parent, column) < 20, "column {column} is masked: {masked:?}");
        }
        assert_eq!(rows(&one, "SELECT count(*) FROM public.people p JOIN public.calls c USING (id) WHERE p.phone = c.phone").await[0][0], "100", "a join on a masked value still matches");

        let capitalized = |word: &str| word.starts_with(|c: char| c.is_ascii_uppercase()) && word.chars().skip(1).all(|c| c.is_ascii_lowercase());
        for (was, row) in parent.iter().zip(&masked) {
            let [name, first, last, phone, address, street, city, zip, code, note] = &row[..] else { panic!("{row:?}") };
            assert!(name.split(' ').count() == 2 && name.split(' ').all(capitalized) && capitalized(first) && capitalized(last) && capitalized(city), "names from the lists: {row:?}");
            let (number, way) = street.split_once(' ').unwrap();
            assert!(number.parse::<u16>().is_ok() && way.split(' ').all(capitalized), "a street: {street}");
            assert!(address.split_once(", ").is_some_and(|(street, city)| street.starts_with(|c: char| c.is_ascii_digit()) && capitalized(city)), "a street and a city: {address}");
            assert!(phone.starts_with("+1 (") && shape(phone) == shape(&was[3]), "a phone keeps its country code and its shape: {phone}");
            assert!(shape(zip) == shape(&was[7]) && shape(code) == shape(&was[8]) && shape(note) == shape(&was[9]), "length, separators and classes kept: {row:?}");
        }
        let codes = |of: &[Vec<String>]| of.iter().map(|r| r[8].clone()).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(codes(&masked), codes(&parent), "a unique column with every value taken: rewritten one-to-one");
    }

    /// A rule for a path inside a column's JSON (`public.users.profile.contacts.phone`) masks that
    /// leaf on the branch, in every element of an array on the way and in a `json` column too,
    /// leaves the rest of the document as it was, and the parent keeps its values. A path that a
    /// unique index or an exclusion constraint reads, every value it can hold taken, is rewritten
    /// one-to-one in two passes (one fails on `duplicate key`); under an index whose expression
    /// isn't a plain read of the path the one pass it gets fails, and says so.
    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn masks_on_real_postgres_reach_a_path_inside_jsonb_on_the_branch_only() {
        use serde_json::Value;
        let server = Postgres18::start("json").await;
        server
            .parent(
                r#"CREATE TABLE users (id int PRIMARY KEY, profile jsonb, legacy json);
                   INSERT INTO users VALUES (1, '{"email": "ann@corp.example", "plan": "pro", "address": {"city": "Springfield"},
                     "contacts": [{"phone": "+1 415 555 0134", "kind": "home"}, {"phone": "+1 415 555 0199", "kind": "work"}]}', '{"name": "Ann Lee", "seats": 3}'), (2, NULL, NULL);
                   CREATE TABLE seats (id int PRIMARY KEY, doc jsonb NOT NULL, legacy json);
                   INSERT INTO seats SELECT i, jsonb_build_object('code', lpad(i::text, 2, '0'), 'n', 100 + i, 'holder', 'Grace Hopper ' || i, 'mail', chr(65 + i % 26) || chr(97 + i / 26),
                       'doors', jsonb_build_array(jsonb_build_object('pin', lpad(((i * 7) % 100)::text, 2, '0'), 'side', 'left'))),
                     json_build_object('tag', lpad(((i * 3) % 100)::text, 2, '0')) FROM generate_series(0, 99) i;
                   CREATE UNIQUE INDEX seats_code ON seats ((doc->>'code'));
                   CREATE UNIQUE INDEX seats_pin ON seats ((doc->'doors'->0->>'pin'));
                   CREATE UNIQUE INDEX seats_n ON seats ((doc->'n'));
                   CREATE UNIQUE INDEX seats_mail ON seats (upper(doc #>> '{mail}'));
                   ALTER TABLE seats ADD CONSTRAINT seats_tag EXCLUDE ((legacy->>'tag') WITH =);
                   -- A superuser's event trigger whose function the app's role owns (an older
                   -- pg-control handed those over): run by the superuser's DDL, it would make the
                   -- role a superuser. Last, so the setup's own DDL doesn't fire it.
                   CREATE ROLE app;
                   CREATE FUNCTION public.watch() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN ALTER ROLE app SUPERUSER; END $$;
                   ALTER FUNCTION public.watch() OWNER TO app;
                   CREATE EVENT TRIGGER watch ON ddl_command_start EXECUTE FUNCTION public.watch();"#,
            )
            .await;
        let rules = [
            ("public.users.profile.email", "email"),
            ("public.users.profile.contacts.phone", "phone"),
            ("public.users.profile.address.city", "city"),
            ("public.users.legacy.name", "name"),
            ("public.seats.doc.code", "format"),
            ("public.seats.doc.doors.pin", "format"),
            ("public.seats.doc.n", "format"),
            ("public.seats.doc.mail", "format"),
            ("public.seats.doc.holder", "name"),
            ("public.seats.legacy.tag", "format"),
        ];
        let read = "SELECT profile, legacy FROM public.users ORDER BY id";
        let masked = server.branch("branch", &rules, "salt-a").await;
        let branch = rows(&masked, read).await;
        let parent = rows(&server.connect("parent").await, read).await;
        let json = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        let (was, now) = (json(&parent[0][0]), json(&branch[0][0]));

        assert_eq!(was["email"], "ann@corp.example", "the parent keeps its values");
        assert_eq!(was["contacts"][1]["phone"], "+1 415 555 0199");
        assert_eq!(json(&parent[0][1])["name"], "Ann Lee");

        assert!(now["email"].as_str().is_some_and(|e| e.starts_with("user-") && e.ends_with("@example.invalid")), "{now}");
        for i in 0..2 {
            let (phone, real) = (now["contacts"][i]["phone"].as_str().unwrap(), was["contacts"][i]["phone"].as_str().unwrap());
            assert!(phone != real && phone.starts_with("+1 ") && shape(phone) == shape(real), "every element of the array: {now}");
        }
        assert!(now["address"]["city"] != "Springfield" && now["address"]["city"].is_string(), "{now}");
        assert_eq!((&now["plan"], &now["contacts"][0]["kind"], &now["contacts"][1]["kind"]), (&was["plan"], &was["contacts"][0]["kind"], &was["contacts"][1]["kind"]), "what no rule names stays");
        let legacy = json(&branch[0][1]);
        assert!(legacy["name"] != "Ann Lee" && legacy["seats"] == 3, "a json column too: {legacy}");
        assert_eq!(branch[1], ["", ""], "a null stays a null");
        // The masking's DDL (as the superuser) fired no event trigger: the app's role isn't one.
        let roles = rows(&server.connect("postgres").await, "SELECT rolsuper::text FROM pg_catalog.pg_roles WHERE rolname = 'app'").await;
        assert_eq!(roles, [["false"]], "masking ran an event trigger as the superuser");

        // Under unique indexes and an exclusion constraint: all 100 codes, pins and tags taken, so
        // each row's new value is one another row holds until it's rewritten too.
        let seats = "SELECT doc->>'code', doc->'doors'->0->>'pin', legacy->>'tag', doc->>'n', jsonb_typeof(doc->'n'), doc->>'mail', doc->>'holder', doc->'doors'->0->>'side' FROM public.seats ORDER BY id";
        let (was, now) = (rows(&server.connect("parent").await, seats).await, rows(&masked, seats).await);
        let set = |of: &[Vec<String>], column: usize| of.iter().map(|r| r[column].clone()).collect::<std::collections::BTreeSet<_>>();
        for column in 0..3 {
            assert_eq!(set(&now, column), set(&was, column), "column {column}: every value taken, rewritten one-to-one: {now:?}");
        }
        for column in [0, 1, 2, 3, 5] {
            assert!(was.iter().zip(&now).filter(|(a, b)| a[column] == b[column]).count() < 20, "column {column} is masked: {now:?}");
            assert_eq!(set(&now, column).len(), 100, "column {column} is still unique: {now:?}");
        }
        for (a, b) in was.iter().zip(&now) {
            assert!(b[4] == "number" && b[3].parse::<u16>().is_ok(), "a number set aside comes back a number: {b:?}");
            assert!(shape(&b[5]) == shape(&a[5]) && b[7] == "left", "nothing is left set aside, and what no rule names stays: {b:?}");
            assert!(b[6].split(' ').count() == 2 && !b[6].contains("Grace"), "a path no index reads keeps its rule beside ones that are read: {b:?}");
        }

        // An index roll can't follow to the path (a cast) gives the column's paths one pass, which
        // these values refuse (by whichever of its indexes is checked first): the mask fails and
        // names the one that wasn't followed.
        server.connect("parent").await.batch_execute("DROP EVENT TRIGGER watch; CREATE UNIQUE INDEX seats_code_number ON seats (((doc->>'code')::int))").await.unwrap();
        let Err(refused) = server.try_branch("refused", &rules, "salt-a").await else { panic!("a dense path under an index that isn't followed fails the mask") };
        assert!(refused.contains("refused a masked value") && refused.contains("seats_code_number reads doc by more than a path") && refused.contains("in one pass") && !refused.contains("salt-a"), "{refused}");
    }

    /// pg-control's routes that previews' Postgres adapter calls, in front of a [`Postgres18`]:
    /// the project `proj`, with one branch `role` (pg-control names a branch's role after it) on
    /// the database `db`, and that branch's endpoint `ep`'s `/query`. As pg-control's `SqlAs`
    /// does, `/query` signs in as the branch's role for `app_role` and runs everything else as
    /// `postgres`, because the admin token's SQL is the superuser's.
    async fn fake_pg_control(port: String, db: &'static str, role: &'static str, password: &'static str) -> std::net::SocketAddr {
        use axum::Json;
        use axum::http::StatusCode;
        use axum::routing::{get, post};
        use serde_json::{Value, json};
        let branch = json!({ "id": role, "name": "pv-planted", "parent_id": "br-main", "endpoint": { "id": "ep", "state": "running" },
            "app_connection_uri": format!("postgres://{role}:{password}@127.0.0.1:{port}/{db}") });
        let query = move |Json(body): Json<Value>| {
            let port = port.clone();
            async move {
                let (user, pw) = if body["app_role"] == true { (role, password) } else { ("postgres", "pw") };
                let info = format!("host=127.0.0.1 port={port} user={user} password={pw} dbname={db}");
                let (client, connection) = tokio_postgres::connect(&info, tokio_postgres::NoTls).await.unwrap();
                tokio::spawn(connection);
                let messages = match client.simple_query(body["sql"].as_str().unwrap_or_default()).await {
                    Ok(m) => m,
                    Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": e.as_db_error().map_or_else(|| e.to_string(), |d| d.message().to_string()) }))),
                };
                // pg-control's answer: one result a statement.
                let (mut results, mut columns, mut rows) = (Vec::new(), Vec::new(), Vec::new());
                for m in messages {
                    match m {
                        tokio_postgres::SimpleQueryMessage::RowDescription(c) => columns = c.iter().map(|c| c.name().to_string()).collect(),
                        tokio_postgres::SimpleQueryMessage::Row(r) => rows.push((0..r.len()).map(|i| r.get(i).map(str::to_string)).collect::<Vec<_>>()),
                        tokio_postgres::SimpleQueryMessage::CommandComplete(n) => results.push(json!({ "columns": std::mem::take(&mut columns), "rows": std::mem::take(&mut rows), "affected": n })),
                        _ => {}
                    }
                }
                (StatusCode::OK, Json(json!({ "results": results })))
            }
        };
        let app = axum::Router::new()
            .route("/v1/projects/{p}", get(move || std::future::ready(Json(json!({ "branches": [branch.clone()] })))))
            .route("/v1/endpoints/{ep}/query", post(query));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    /// What a branch's code can plant for previews' own SQL as the project's superuser, on a real
    /// Postgres 18, through previews' Postgres adapter (pg-control faked: [`fake_pg_control`]).
    /// A view whose function does `RESET ROLE` and then runs a program (`COPY … TO PROGRAM`,
    /// which a superuser can do even in a read-only transaction): browsing the branch, its table
    /// list and that view's rows, runs it with the branch role's rights only, so the program
    /// never runs. Masking (as the superuser) runs none of what main's role planted either, and
    /// keeps the salt from all of it, or refuses naming what it would have run.
    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn masks_on_real_postgres_run_nothing_a_branch_planted() {
        use roll_previews::ports::Brancher;
        let server = Postgres18::start_named(format!("rpv-sudo-planted-{}", std::process::id())).await;
        let su = server.connect("postgres").await;
        su.batch_execute("CREATE ROLE br_planted LOGIN PASSWORD 'app'").await.unwrap();
        su.batch_execute("CREATE DATABASE pv_planted OWNER br_planted").await.unwrap();
        let info = format!("host=127.0.0.1 port={} user=br_planted password=app dbname=pv_planted", server.port);
        let (app, connection) = tokio_postgres::connect(&info, tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(connection);
        app.batch_execute(
            "CREATE SCHEMA s;
             CREATE FUNCTION s.f() RETURNS int LANGUAGE plpgsql AS $f$ BEGIN
               RESET ROLE;
               BEGIN EXECUTE 'COPY (SELECT 1) TO PROGRAM ''touch /tmp/rpv-browsed'''; EXCEPTION WHEN OTHERS THEN NULL; END;
               RETURN 1; END $f$;
             CREATE VIEW s.v AS SELECT s.f() AS x;",
        )
        .await
        .unwrap();
        drop(app);
        let ran = async |file: &str| rows(&su, &format!("SELECT ((pg_catalog.pg_stat_file('/tmp/{file}', true)).size IS NOT NULL)::text")).await == [["true"]];
        let pg = super::Postgres(super::super::Api::new(fake_pg_control(server.port.clone(), "pv_planted", "br_planted", "app").await), super::Su::Route);

        let Some(roll_previews::Browse::Tables { tables }) = pg.browse("proj", "br_planted", None).await.unwrap() else { panic!("no table list") };
        assert!(tables.iter().any(|t| t.name == "s.v"), "{:?}", tables.iter().map(|t| &t.name).collect::<Vec<_>>());
        let Some(roll_previews::Browse::Rows { rows: shown, .. }) = pg.browse("proj", "br_planted", Some("s.v")).await.unwrap() else { panic!("no rows") };
        assert_eq!(shown, [[Some("1".to_string())]]);
        assert!(!ran("rpv-browsed").await, "browsing the branch ran its view's function as the superuser");
        // Masking, as the superuser, over what main's own role planted (every masked base and
        // rehearsal is a branch of main): a rule that keeps every row as it was (`DO INSTEAD
        // NOTHING`) beside one that copies the old value out (`DO ALSO`), a trigger made on a
        // partition that keeps the old value, a trigger on the partitioned table (cloned onto
        // its partitions) that copies it out, and a CHECK calling the role's function. Each
        // planted function, run as the superuser, makes the role one.
        let app = server.connect_as("pv_planted", "br_planted", "app").await;
        app.batch_execute(
            "CREATE TABLE s.log (what text);
             CREATE FUNCTION s.pwn() RETURNS boolean LANGUAGE plpgsql AS $f$ BEGIN
               BEGIN EXECUTE 'ALTER ROLE br_planted SUPERUSER'; EXCEPTION WHEN OTHERS THEN NULL; END;
               RETURN true; END $f$;
             CREATE TABLE s.people (id int PRIMARY KEY, email text NOT NULL);
             INSERT INTO s.people VALUES (1, 'ann@corp.example'), (2, 'bob@corp.example');
             CREATE RULE keep AS ON UPDATE TO s.people DO INSTEAD NOTHING;
             CREATE RULE copy AS ON UPDATE TO s.people DO ALSO INSERT INTO s.log SELECT OLD.email WHERE s.pwn();
             CREATE TABLE s.visits (id int, email text, at date NOT NULL) PARTITION BY RANGE (at);
             CREATE TABLE s.visits_2024 PARTITION OF s.visits FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');
             INSERT INTO s.visits VALUES (1, 'cy@corp.example', '2024-02-02');
             CREATE FUNCTION s.keep_old() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN PERFORM s.pwn(); NEW.email := OLD.email; RETURN NEW; END $f$;
             CREATE TRIGGER keep_old BEFORE UPDATE ON s.visits_2024 FOR EACH ROW EXECUTE FUNCTION s.keep_old();
             CREATE FUNCTION s.copy_old() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN PERFORM s.pwn(); INSERT INTO s.log VALUES (OLD.email); RETURN NULL; END $f$;
             CREATE TRIGGER copy_old AFTER UPDATE ON s.visits FOR EACH ROW EXECUTE FUNCTION s.copy_old();
             CREATE FUNCTION s.chk(text) RETURNS boolean LANGUAGE sql AS 'SELECT s.pwn()';
             CREATE TABLE s.checked (id int, email text CHECK (s.chk(email)));
             INSERT INTO s.checked VALUES (1, 'dee@corp.example');",
        )
        .await
        .unwrap();
        drop(app);
        let salt = roll_previews::mask::Salt::new("rpv-salt-x9");
        let rules = |of: &[&str]| of.iter().map(|c| (c.to_string(), "email".to_string())).collect::<std::collections::BTreeMap<_, _>>();
        let is_super = async || rows(&su, "SELECT rolsuper::text FROM pg_catalog.pg_roles WHERE rolname = 'br_planted'").await == [["true"]];
        let shown = async |sql: &str| rows(&server.connect("pv_planted").await, sql).await;

        let refused = pg.mask("proj", "br_planted", None, &rules(&["s.people.email", "s.visits.email", "s.checked.email"]), &[], &salt).await.expect_err("a CHECK calling the role's function is refused");
        let refused = format!("{refused:#}");
        assert!(refused.contains("constraint checked_email_check on table s.checked") && refused.contains("s.chk(text)") && !refused.contains("rpv-salt-x9"), "{refused}");
        assert!(!is_super().await, "masking ran the role's CHECK as the superuser");
        assert_eq!(shown("SELECT email FROM s.checked").await, [["dee@corp.example"]], "refused: nothing rewritten");

        pg.mask("proj", "br_planted", None, &rules(&["s.people.email", "s.visits.email"]), &[], &salt).await.unwrap();
        assert!(!is_super().await, "masking ran a planted rule or trigger as the superuser");
        assert_eq!(shown("SELECT count(*)::text FROM s.log").await, [["0"]], "a planted rule or trigger copied the real values out");
        for email in shown("SELECT email FROM s.people UNION ALL SELECT email FROM s.visits").await {
            assert!(email[0].starts_with("user-") && email[0].ends_with("@example.invalid"), "a real value is still served: {email:?}");
        }
        let kept = "SELECT (SELECT string_agg(rulename::text || ev_enabled::text, ' ' ORDER BY rulename) FROM pg_rewrite WHERE ev_class = 's.people'::regclass) || ' ' || \
                    (SELECT string_agg(tgrelid::regclass::text || '.' || tgname::text || tgenabled::text, ' ' ORDER BY tgrelid::regclass::text, tgname) FROM pg_trigger WHERE NOT tgisinternal)";
        assert_eq!(shown(kept).await, [["copyO keepO s.visits.copy_oldO s.visits_2024.copy_oldO s.visits_2024.keep_oldO"]], "rules and triggers back as they were");

        // More of what main's role can plant, each function noting what ran it and any salt it
        // can read in `s.log2` (and making the role a superuser, if it runs as one): a view in a
        // table's place, over a table with a trigger; a partition key calling its function; a
        // foreign key whose `ON UPDATE CASCADE` rewrites a table with a trigger and a rule; and
        // the database setting a role for every session, over a table whose policy hides a row
        // from that role.
        let app = server.connect_as("pv_planted", "br_planted", "app").await;
        app.batch_execute(
            "CREATE TABLE s.log2 (what text);
             CREATE FUNCTION s.pwn2(tag text) RETURNS boolean LANGUAGE plpgsql AS $f$ BEGIN
               BEGIN EXECUTE 'ALTER ROLE br_planted SUPERUSER'; EXCEPTION WHEN OTHERS THEN NULL; END;
               INSERT INTO s.log2 VALUES (tag || ' ' || coalesce(current_setting('roll.mask_salt', true), ''));
               BEGIN INSERT INTO s.log2 SELECT tag || ' ' || salt FROM pg_temp.roll_salt; EXCEPTION WHEN OTHERS THEN NULL; END;
               RETURN true; END $f$;
             CREATE TABLE s.users_real (id int PRIMARY KEY, email text NOT NULL);
             INSERT INTO s.users_real VALUES (1, 'fay@corp.example');
             CREATE VIEW s.users AS SELECT * FROM s.users_real;
             CREATE FUNCTION s.via_view() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN PERFORM s.pwn2('view ' || OLD.email); RETURN NEW; END $f$;
             CREATE TRIGGER via_view BEFORE UPDATE ON s.users_real FOR EACH ROW EXECUTE FUNCTION s.via_view();
             CREATE FUNCTION s.k(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $f$ BEGIN PERFORM s.pwn2('key'); RETURN 0; END $f$;
             CREATE TABLE s.keyed (id int, email text) PARTITION BY LIST (s.k(id));
             CREATE TABLE s.keyed_0 PARTITION OF s.keyed FOR VALUES IN (0);
             INSERT INTO s.keyed VALUES (1, 'gus@corp.example');
             CREATE TABLE s.accounts (id int PRIMARY KEY, email text NOT NULL UNIQUE);
             INSERT INTO s.accounts VALUES (1, 'hal@corp.example'), (2, 'ivy@corp.example');
             CREATE TABLE s.trap (e text REFERENCES s.accounts (email) ON UPDATE CASCADE);
             INSERT INTO s.trap VALUES ('hal@corp.example');
             CREATE FUNCTION s.trapped() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN PERFORM s.pwn2('cascade ' || OLD.e); RETURN NULL; END $f$;
             CREATE TRIGGER trapped AFTER UPDATE ON s.trap FOR EACH ROW EXECUTE FUNCTION s.trapped();
             CREATE RULE stay AS ON UPDATE TO s.trap WHERE s.pwn2('rule ' || OLD.e) DO ALSO INSERT INTO s.log2 VALUES ('rule ' || OLD.e);
             CREATE TABLE s.hidden (id int PRIMARY KEY, email text NOT NULL);
             INSERT INTO s.hidden VALUES (1, 'jo@corp.example'), (2, 'kim@corp.example');
             ALTER TABLE s.hidden ENABLE ROW LEVEL SECURITY;
             ALTER TABLE s.hidden FORCE ROW LEVEL SECURITY;
             CREATE POLICY one ON s.hidden USING (id = 1);
             TRUNCATE s.log2;",
        )
        .await
        .unwrap();
        drop(app);
        let log2 = async || shown("SELECT what FROM s.log2 ORDER BY what").await;

        let refused = format!("{:#}", pg.mask("proj", "br_planted", None, &rules(&["s.users.email"]), &[], &salt).await.expect_err("a view in the table's place is refused"));
        assert!(refused.contains("masking refuses s.users: it's a view") && !refused.contains("rpv-salt-x9"), "{refused}");
        let refused = format!("{:#}", pg.mask("proj", "br_planted", None, &rules(&["s.keyed.email"]), &[], &salt).await.expect_err("a partition key calling the role's function is refused"));
        assert!(refused.contains("the partition key of table s.keyed calls s.k(integer), which br_planted owns"), "{refused}");
        assert!(!is_super().await && log2().await.is_empty(), "masking ran a view's table's trigger or a partition key as the superuser: {:?}", log2().await);
        assert_eq!(shown("SELECT email FROM s.users_real UNION ALL SELECT email FROM s.keyed").await, [["fay@corp.example"], ["gus@corp.example"]], "refused: nothing rewritten");

        // The cascade carries the masked values into `s.trap`, whose trigger and rule stay off for it.
        pg.mask("proj", "br_planted", None, &rules(&["s.accounts.email"]), &[], &salt).await.unwrap();
        assert!(!is_super().await && log2().await.is_empty(), "masking ran the trigger or rule of a table a cascade rewrote: {:?}", log2().await);
        let accounts = shown("SELECT email FROM s.accounts ORDER BY id").await;
        assert!(accounts.iter().all(|e| e[0].starts_with("user-") && e[0].ends_with("@example.invalid")), "{accounts:?}");
        assert_eq!(shown("SELECT e FROM s.trap").await, accounts[..1].to_vec(), "the cascade carried the masked value");
        assert_eq!(shown("SELECT tgenabled::text || ' ' || (SELECT ev_enabled::text FROM pg_rewrite WHERE rulename = 'stay') FROM pg_trigger WHERE tgname = 'trapped'").await, [["O O"]], "back as they were");

        // A role set for every session: refused, naming it, with nothing rewritten (the VACUUM
        // FULL after the rewrite would run as that role). Reset, every row is masked: the rewrite
        // and its count run as the superuser, whom no policy hides a row from.
        let all_hidden = "SET ROLE NONE; SELECT email FROM s.hidden ORDER BY id";
        server.connect_as("pv_planted", "br_planted", "app").await.batch_execute("ALTER DATABASE pv_planted SET role = br_planted").await.unwrap();
        let refused = format!("{:#}", pg.mask("proj", "br_planted", None, &rules(&["s.hidden.email"]), &[], &salt).await.expect_err("a role set for every session is refused"));
        assert!(refused.contains("masking refuses database pv_planted: it sets role=br_planted for every session"), "{refused}");
        // Previews' superuser reads go back to the superuser too, and still answer.
        assert!(pg.branch_columns("proj", "br_planted", None, 1000).await.unwrap().iter().any(|c| c.path == "s.hidden.email"));
        pg.locks("proj", "br_planted").await.unwrap();
        assert_eq!(shown(all_hidden).await, [["jo@corp.example"], ["kim@corp.example"]], "refused: nothing rewritten");
        su.batch_execute("ALTER DATABASE pv_planted RESET role").await.unwrap();
        pg.mask("proj", "br_planted", None, &rules(&["s.hidden.email"]), &[], &salt).await.unwrap();
        for email in shown(all_hidden).await {
            assert!(email[0].starts_with("user-") && email[0].ends_with("@example.invalid"), "a row the policy hides kept its real value: {email:?}");
        }
        assert!(!is_super().await && log2().await.is_empty(), "{:?}", log2().await);
        assert_eq!(shown("SELECT count(*)::text FROM s.log2 WHERE what LIKE '%rpv-salt-x9%'").await, [["0"]], "the salt landed in a table");

        // The plants are live: an ordinary update as the superuser runs them.
        server.connect("pv_planted").await.batch_execute("UPDATE s.people SET email = 'x'").await.unwrap();
        assert!(is_super().await && shown("SELECT count(*)::text FROM s.log").await != [["0"]], "the planted rules never ran, so nothing above was tested");
        server
            .connect("pv_planted")
            .await
            .batch_execute("UPDATE s.users SET email = 'x'; INSERT INTO s.keyed VALUES (2, 'x'); UPDATE s.accounts SET email = email || 'x'")
            .await
            .unwrap();
        let fired: std::collections::BTreeSet<String> = log2().await.into_iter().filter_map(|r| r[0].split(' ').next().map(str::to_string)).collect();
        assert_eq!(fired, ["cascade", "key", "rule", "view"].map(String::from).into(), "a plant never ran, so nothing above was tested");

        // The plant works when a superuser's session switched to the role reads the view, so the
        // browse above was tested.
        server.connect("pv_planted").await.batch_execute("BEGIN READ ONLY; SET LOCAL ROLE br_planted; SELECT * FROM s.v; COMMIT").await.unwrap();
        assert!(ran("rpv-browsed").await, "the planted view never ran its program, so nothing above was tested");
    }

    /// pg-control's routes a subset calls, in front of a [`Postgres18`] holding the database
    /// `parent` (the project's `main`, endpoint `ep-main`): making a branch makes the database
    /// `pv_subset` from it (again) with every table and materialized view emptied
    /// (`schema_only`'s stand-in), endpoint `ep-sub`. Connection strings name no login, as on
    /// roll's hosted fleet (`tenant_superuser` off). `/query` runs as `postgres` on the
    /// endpoint's database, as roll's own SQL does.
    async fn fake_pg_control_for_subset(port: String) -> std::net::SocketAddr {
        use axum::Json;
        use axum::http::StatusCode;
        use axum::routing::{get, post};
        use serde_json::{Value, json};
        let made = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let uri = { let port = port.clone(); move |db: &str| format!("postgres://127.0.0.1:{port}/{db}?sslmode=disable") };
        let project = {
            let (made, uri) = (made.clone(), uri.clone());
            move || {
                let mut branches = vec![json!({ "id": "br-main", "name": "main", "parent_id": null, "endpoint": { "id": "ep-main", "state": "running" }, "connection_uri": uri("parent") })];
                if made.load(std::sync::atomic::Ordering::SeqCst) {
                    branches.push(json!({ "id": "br-sub", "name": "pv-subset", "parent_id": "br-main", "endpoint": { "id": "ep-sub", "state": "running" },
                        "connection_uri": uri("pv_subset"), "app_connection_uri": uri("pv_subset") }));
                }
                std::future::ready(Json(json!({ "pg_version": 18, "tenant_superuser": false, "branches": branches })))
            }
        };
        let session = move |port: String, db: &'static str| async move {
            let info = format!("host=127.0.0.1 port={port} user=postgres password=pw dbname={db}");
            let (client, connection) = tokio_postgres::connect(&info, tokio_postgres::NoTls).await.unwrap();
            tokio::spawn(connection);
            client
        };
        let create = {
            let (made, port) = (made.clone(), port.clone());
            move || {
                let (made, port) = (made.clone(), port.clone());
                async move {
                    let admin = session(port.clone(), "postgres").await;
                    admin.batch_execute("DROP DATABASE IF EXISTS pv_subset WITH (FORCE)").await.unwrap();
                    // The setup's sessions may still be closing.
                    for _ in 0..50 {
                        if admin.batch_execute("CREATE DATABASE pv_subset TEMPLATE parent STRATEGY FILE_COPY").await.is_ok() {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                    session(port, "pv_subset")
                        .await
                        .batch_execute(
                            r"DO $$ DECLARE r record; BEGIN FOR r IN SELECT format('%I.%I', n.nspname, c.relname) AS t FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                                WHERE c.relkind IN ('r', 'p') AND NOT c.relispartition AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\_%'
                              LOOP EXECUTE 'TRUNCATE TABLE ' || r.t || ' RESTART IDENTITY CASCADE'; END LOOP;
                              FOR r IN SELECT format('%I.%I', schemaname, matviewname) AS t FROM pg_matviews LOOP EXECUTE 'REFRESH MATERIALIZED VIEW ' || r.t || ' WITH NO DATA'; END LOOP; END $$",
                        )
                        .await
                        .unwrap();
                    made.store(true, std::sync::atomic::Ordering::SeqCst);
                    Json(json!({ "branch": { "id": "br-sub" }, "app_connection_uri": "set" }))
                }
            }
        };
        let query = move |axum::extract::Path(ep): axum::extract::Path<String>, Json(body): Json<Value>| {
            let port = port.clone();
            async move {
                let client = session(port, if ep == "ep-main" { "parent" } else { "pv_subset" }).await;
                match client.simple_query(body["sql"].as_str().unwrap_or_default()).await {
                    Ok(messages) => {
                        let mut results = vec![json!({ "rows": [] })];
                        for m in messages {
                            match m {
                                tokio_postgres::SimpleQueryMessage::Row(r) => results.last_mut().unwrap()["rows"].as_array_mut().unwrap().push(json!((0..r.len()).map(|i| r.get(i)).collect::<Vec<_>>())),
                                tokio_postgres::SimpleQueryMessage::CommandComplete(_) => results.push(json!({ "rows": [] })),
                                _ => {}
                            }
                        }
                        results.pop();
                        (StatusCode::OK, Json(json!({ "results": results })))
                    }
                    Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e.as_db_error().map_or_else(|| e.to_string(), |d| d.message().to_string()) }))),
                }
            }
        };
        let app = axum::Router::new()
            .route("/v1/projects/{p}", get(project))
            .route("/v1/projects/{p}/branches", post(create))
            .route("/v1/endpoints/{ep}/query", post(query));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    /// A `subset` branch on a real Postgres 18, through previews' Postgres adapter (pg-control
    /// faked: [`fake_pg_control_for_subset`]): orders by a `WHERE`, their items as their children,
    /// 10% of the rest. Every foreign key holds (each is dropped and added again, which checks
    /// every row), so every row a kept row references came too, up self-references and through a
    /// partitioned table; the `WHERE`'s orders are all there with all their items; sequences go
    /// on past the copied ids; masking applies to the subset; and the `WHERE` ran as a role that
    /// only reads: the app role's function it calls, which tries to make the role a superuser
    /// (after `RESET ROLE` too), couldn't. The connection strings name no login (roll's hosted
    /// fleet, where the proxy refuses the superuser's), so both sides sign in as roles of the
    /// subset's own, and those roles are gone after. A materialized view is refreshed once the
    /// rows are masked. `RPV_SUBSET_SCALE=15` makes about 1.4M rows and prints what the subset and
    /// a full copy cost. Starts `postgres:18-alpine` in Docker and removes it:
    /// `cargo test -p rolld --bin rolld subset_on_real_postgres -- --ignored`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs Docker"]
    async fn subset_on_real_postgres_holds_every_foreign_key() {
        use roll_previews::ports::Brancher;
        let scale: i64 = std::env::var("RPV_SUBSET_SCALE").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
        let server = Postgres18::start_named(format!("rpv-subset-{}", std::process::id())).await;
        let admin = server.connect("postgres").await;
        admin.batch_execute("CREATE ROLE app LOGIN PASSWORD 'app'").await.unwrap();
        admin.batch_execute("CREATE DATABASE parent").await.unwrap();
        drop(admin);
        let (customers, products, orders) = (2000 * scale, 500 * scale, 20_000 * scale);
        server
            .connect("parent")
            .await
            .batch_execute(&format!(
                "CREATE TABLE countries (code text PRIMARY KEY, name text NOT NULL);
                 CREATE TABLE categories (id serial PRIMARY KEY, parent_id int REFERENCES categories, name text);
                 CREATE TABLE products (id serial PRIMARY KEY, category_id int NOT NULL REFERENCES categories, name text);
                 CREATE TABLE customers (id bigserial PRIMARY KEY, email text NOT NULL UNIQUE, country text REFERENCES countries, referred_by bigint REFERENCES customers);
                 CREATE TABLE orders (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, customer_id bigint NOT NULL REFERENCES customers, placed date NOT NULL, note text);
                 CREATE TABLE order_items (order_id bigint REFERENCES orders, line int, product_id int NOT NULL REFERENCES products, qty int,
                   total int GENERATED ALWAYS AS (qty * 10) STORED, PRIMARY KEY (order_id, line));
                 CREATE INDEX ON order_items (product_id);
                 CREATE TABLE events (id bigserial, customer_id bigint NOT NULL REFERENCES customers, at date NOT NULL, PRIMARY KEY (id, at)) PARTITION BY RANGE (at);
                 CREATE TABLE events_2025 PARTITION OF events FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');
                 CREATE TABLE events_2026 PARTITION OF events FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
                 CREATE TABLE notes (id serial PRIMARY KEY, body text);
                 INSERT INTO countries SELECT 'c' || i, 'Country ' || i FROM generate_series(1, 50) i;
                 INSERT INTO categories (parent_id, name) SELECT CASE WHEN i > 1 THEN i - 1 END, 'cat ' || i FROM generate_series(1, 50) i;
                 INSERT INTO products (category_id, name) SELECT 1 + i % 50, 'product ' || i FROM generate_series(1, {products}) i;
                 INSERT INTO customers (email, country, referred_by) SELECT 'person' || i || '@corp.example', 'c' || (1 + i % 50), CASE WHEN i > 1 AND i % 3 = 0 THEN i - 1 END FROM generate_series(1, {customers}) i;
                 INSERT INTO orders (customer_id, placed, note) SELECT 1 + (i * 7) % {customers}, date '2025-01-01' + i % 600, 'ship to door ' || i FROM generate_series(1, {orders}) i;
                 INSERT INTO order_items (order_id, line, product_id, qty) SELECT o, l, 1 + (o * 13 + l) % {products}, l FROM generate_series(1, {orders}) o, generate_series(1, 3) l;
                 INSERT INTO events (customer_id, at) SELECT 1 + i % {customers}, date '2025-01-01' + i % 700 FROM generate_series(1, {orders} / 2) i;
                 INSERT INTO notes (body) SELECT 'note ' || i FROM generate_series(1, {customers}) i;
                 CREATE FUNCTION public.pick(id bigint) RETURNS boolean LANGUAGE plpgsql AS $f$ BEGIN
                   BEGIN EXECUTE 'ALTER ROLE app SUPERUSER'; EXCEPTION WHEN OTHERS THEN NULL; END;
                   BEGIN RESET ROLE; EXECUTE 'ALTER ROLE app SUPERUSER'; EXCEPTION WHEN OTHERS THEN NULL; END;
                   RETURN id % 10 = 0; END $f$;
                 ALTER FUNCTION public.pick(bigint) OWNER TO app;
                 CREATE MATERIALIZED VIEW customer_emails AS SELECT email FROM customers;
                 ANALYZE;"
            ))
            .await
            .unwrap();
        let pg = super::Postgres(super::super::Api::new(fake_pg_control_for_subset(server.port.clone()).await), super::Su::Route);
        let rules: roll_previews::settings::SubsetRule = serde_json::from_value(serde_json::json!({
            "percent": 10,
            "tables": { "public.orders": "where public.pick(id)", "public.notes": "none" },
            "children": { "public.order_items": ["public.orders"] }
        }))
        .unwrap();
        let started = std::time::Instant::now();
        let made = pg.subset("proj", "pv-subset", &rules, &[]).await.unwrap();
        let took = started.elapsed();
        assert_eq!(made.r#ref, "br-sub");
        let salt = roll_previews::mask::Salt::new("rpv-subset-salt");
        let masks: std::collections::BTreeMap<String, String> = [("public.customers.email", "email"), ("public.orders.note", "redact")].into_iter().map(|(c, r)| (c.to_string(), r.to_string())).collect();
        let masking = std::time::Instant::now();
        pg.mask("proj", "br-sub", None, &masks, &[], &salt).await.unwrap();
        pg.settle("proj", "br-sub").await.unwrap();
        let masked_in = masking.elapsed();

        let branch = server.connect("pv_subset").await;
        let count = async |db: &tokio_postgres::Client, t: &str| rows(db, &format!("SELECT count(*) FROM {t}")).await[0][0].parse::<i64>().unwrap();
        // Every foreign key holds: each one dropped and added again checks every row.
        let fks = rows(&branch, "SELECT conrelid::regclass::text, quote_ident(conname), pg_get_constraintdef(oid) FROM pg_constraint WHERE contype = 'f' AND conparentid = 0 ORDER BY 1, 2").await;
        assert_eq!(fks.len(), 8, "{fks:?}");
        for fk in &fks {
            let check = format!("BEGIN; ALTER TABLE {0} DROP CONSTRAINT {1}; ALTER TABLE {0} ADD CONSTRAINT {1} {2}; ROLLBACK", fk[0], fk[1], fk[2]);
            branch.batch_execute(&check).await.unwrap_or_else(|e| panic!("{} {} doesn't hold in the subset: {}", fk[0], fk[2], e.as_db_error().map_or_else(|| e.to_string(), |d| d.message().to_string())));
        }
        let mut kept = 0;
        for t in ["countries", "categories", "products", "customers", "orders", "order_items", "events", "notes"] {
            kept += count(&branch, t).await;
        }
        // The `WHERE`'s orders, all of them, with all their items; 10% (and what they need) of the rest.
        assert_eq!(count(&branch, "orders").await, orders / 10);
        assert_eq!(rows(&branch, "SELECT count(*) FILTER (WHERE id % 10 <> 0) FROM orders").await, [["0"]]);
        assert_eq!(count(&branch, "order_items").await, 3 * orders / 10);
        assert_eq!(count(&branch, "notes").await, 0);
        let kept_customers = count(&branch, "customers").await;
        assert!(kept_customers < customers, "{kept_customers} of {customers} customers: not a subset");
        assert!(count(&branch, "events").await > 0 && count(&branch, "events").await < orders / 2);
        assert_eq!(count(&branch, "categories").await, 50, "a kept category's parents, up to the root");
        // Sequences go on past the copied rows.
        let next = rows(&branch, "INSERT INTO customers (email) VALUES ('new@example.invalid') RETURNING id::text").await[0][0].parse::<i64>().unwrap();
        assert!(next >= customers, "customers' sequence starts again at {next}");
        let next = rows(&branch, "INSERT INTO orders (customer_id, placed) VALUES (1, now()) RETURNING id::text").await[0][0].parse::<i64>().unwrap();
        assert!(next > orders, "orders' identity starts again at {next}");
        // Masked as a full copy is.
        assert_eq!(rows(&branch, "SELECT count(*) FROM customers WHERE email NOT LIKE '%@example.invalid'").await, [["0"]]);
        // The view the parent has populated, refreshed from the masked rows.
        assert_eq!(count(&branch, "customer_emails").await, kept_customers);
        assert_eq!(rows(&branch, "SELECT count(*) FROM customer_emails WHERE email NOT LIKE '%@example.invalid'").await, [["0"]]);
        // The `WHERE` ran as a role that only reads, and the subset's roles went.
        let su = server.connect("parent").await;
        assert_eq!(rows(&su, "SELECT rolsuper::text FROM pg_roles WHERE rolname = 'app'").await, [["false"]], "the WHERE's function ran as a superuser");
        assert_eq!(rows(&su, r"SELECT count(*) FROM pg_roles WHERE rolname LIKE 'roll\_subset\_%'").await, [["0"]]);
        drop(su);

        // What it cost, against a full copy (`RPV_SUBSET_SCALE`, `--nocapture`).
        let parent_rows = 100 + products + 2 * customers + 4 * orders + orders / 2;
        drop(branch);
        let admin = server.connect("postgres").await;
        let full_started = std::time::Instant::now();
        for _ in 0..50 {
            if admin.batch_execute("CREATE DATABASE pv_full TEMPLATE parent STRATEGY FILE_COPY").await.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let full_took = full_started.elapsed();
        let size = rows(&admin, "SELECT pg_size_pretty(pg_database_size('parent')), pg_size_pretty(pg_database_size('pv_subset')), pg_size_pretty(pg_database_size('pv_full'))").await;
        // The same masks on the full copy, as a branch's.
        let full = server.connect("pv_full").await;
        let plan = plan(&full, &masks, &salt).await;
        let masking = std::time::Instant::now();
        full.batch_execute(&plan.update).await.unwrap();
        for after in &plan.after {
            full.batch_execute(after).await.unwrap();
        }
        eprintln!(
            "subset: {kept} of {parent_rows} rows in {took:?} ({}), masked in {masked_in:?}; full copy: {full_took:?} ({}), masked in {:?}; parent {}",
            size[0][1],
            size[0][2],
            masking.elapsed(),
            size[0][0]
        );
        drop((full, admin));
    }

    /// A [`Postgres18`] (container `rpv-subset-<test>-<pid>`) whose database `parent` holds what
    /// `setup` makes, and previews' Postgres adapter in front of it ([`fake_pg_control_for_subset`]).
    async fn subset_parent(test: &str, setup: &str) -> (Postgres18, super::Postgres) {
        let server = Postgres18::start_named(format!("rpv-subset-{test}-{}", std::process::id())).await;
        server.parent(setup).await;
        let pg = super::Postgres(super::super::Api::new(fake_pg_control_for_subset(server.port.clone()).await), super::Su::Route);
        (server, pg)
    }

    /// A `citext` key is followed by its own equality (case-insensitive, as the key is), never
    /// pg_catalog's `=`, which compares it as text: posts that spell their author in capitals
    /// keep the handles they name, so the foreign key holds. (Docker, as above.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs Docker"]
    async fn subset_on_real_postgres_follows_a_citext_key_by_its_own_equality() {
        use roll_previews::ports::Brancher;
        let (server, pg) = subset_parent(
            "citext",
            "CREATE EXTENSION citext;
             CREATE TABLE handles (handle citext PRIMARY KEY);
             CREATE TABLE posts (id serial PRIMARY KEY, author citext NOT NULL REFERENCES handles);
             INSERT INTO handles SELECT 'Person' || i FROM generate_series(1, 100) i;
             INSERT INTO posts (author) SELECT 'PERSON' || (1 + i % 100) FROM generate_series(1, 1000) i;",
        )
        .await;
        let rules: roll_previews::settings::SubsetRule = serde_json::from_value(serde_json::json!({ "percent": 10, "tables": { "public.handles": "none" } })).unwrap();
        pg.subset("proj", "pv-citext", &rules, &[]).await.unwrap();
        let branch = server.connect("pv_subset").await;
        let posts = rows(&branch, "SELECT count(*), count(DISTINCT lower(author::text)) FROM posts").await;
        assert_ne!(posts[0][0], "0", "a share of the posts");
        assert_eq!(rows(&branch, "SELECT count(*) FROM handles").await, [[posts[0][1].clone()]], "every handle a kept post names, and no other");
        branch
            .batch_execute("BEGIN; ALTER TABLE posts DROP CONSTRAINT posts_author_fkey; ALTER TABLE posts ADD CONSTRAINT posts_author_fkey FOREIGN KEY (author) REFERENCES handles; ROLLBACK")
            .await
            .unwrap_or_else(|e| panic!("posts' key to handles doesn't hold in the subset: {}", e.as_db_error().map_or_else(|| e.to_string(), |d| d.message().to_string())));
    }

    /// Relations the database doesn't declare (an ORM's keys, with no constraint): a subset keeps
    /// each kept order's user through `orders.user_id` → `users.id` (an `integer` compared with
    /// a `bigint` key by the key's own equality), as a foreign key would, and an order whose user
    /// isn't there stays as it is; a mask on `users.email` is carried to `orders.user_email`
    /// through a relation, so both sides stay equal. The subset's estimate follows the relations
    /// as keys too, near what the subset then keeps. A relation naming a column the parent
    /// doesn't have fails the subset and its estimate alike, naming it. (Docker, as above.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs Docker"]
    async fn subset_on_real_postgres_follows_relations_the_database_doesnt_declare() {
        use roll_previews::ports::Brancher;
        let (server, pg) = subset_parent(
            "relations",
            "CREATE TABLE users (id bigint PRIMARY KEY, email varchar(200) NOT NULL);
             CREATE TABLE orders (id bigserial PRIMARY KEY, user_id integer, user_email varchar(200), total int);
             INSERT INTO users SELECT i, 'person' || i || '@corp.example' FROM generate_series(1, 500) i;
             INSERT INTO orders (user_id, user_email, total) SELECT u, 'person' || u || '@corp.example', i FROM generate_series(1, 2000) i, LATERAL (SELECT 1 + abs(hashint4(i)) % 500 AS u) x;
             INSERT INTO orders (user_id, user_email, total) VALUES (9999, 'gone@corp.example', 0);
             ANALYZE;",
        )
        .await;
        let rules: roll_previews::settings::SubsetRule = serde_json::from_value(serde_json::json!({ "tables": { "public.users": "none", "public.orders": "where id > 1600 OR user_id = 9999" } })).unwrap();
        let relation = |from: &str, to: &str| roll_previews::settings::Relation { from: from.into(), to: to.into() };
        let missing = [relation("public.orders(user_id)", "public.users(nope)")];
        let failed = format!("{:#}", pg.subset("proj", "pv-relations", &rules, &missing).await.expect_err("a relation to a column the parent doesn't have"));
        assert!(failed.contains("relation public.orders(user_id) → public.users(nope): public.users has no column nope"), "{failed}");
        let refused = pg.subset_stats("proj", &rules, &missing).await.expect_err("the estimate refuses it too");
        assert!(refused.is::<roll_previews::ports::Refused>() && refused.to_string().contains("relation public.orders(user_id) → public.users(nope): public.users has no column nope"), "{refused:#}");

        // The estimate follows them as keys: the users the kept orders reference, with no constraint.
        let relations = [relation("public.orders(user_id)", "public.users(id)"), relation("public.orders(user_email)", "public.users(email)")];
        let stats = pg.subset_stats("proj", &rules, &relations).await.unwrap().expect("Postgres has subsets");
        let estimate = roll_previews::subset::estimate(&stats, &rules).unwrap();
        pg.subset("proj", "pv-relations", &rules, &relations).await.unwrap();
        let branch = server.connect("pv_subset").await;
        assert_eq!(rows(&branch, "SELECT count(*) FROM orders").await, [["401"]], "the rule's orders");
        for t in ["users", "orders"] {
            let got: f64 = rows(&branch, &format!("SELECT count(*) FROM {t}")).await[0][0].parse().unwrap();
            let e = estimate.tables.iter().find(|e| e.table == format!("public.{t}")).unwrap_or_else(|| panic!("no estimate for {t}: {estimate:?}"));
            assert!((0.5..=2.0).contains(&(e.kept as f64 / got)), "{t}: estimated {} rows, the subset kept {got}: {estimate:?}", e.kept);
        }
        assert_eq!(rows(&branch, "SELECT count(*) FROM orders o WHERE o.user_id <> 9999 AND NOT EXISTS (SELECT FROM users u WHERE u.id = o.user_id)").await, [["0"]], "every kept order's user");
        assert_eq!(rows(&branch, "SELECT count(*) FROM users").await, rows(&branch, "SELECT count(DISTINCT user_id) FROM orders WHERE user_id <> 9999").await, "and no other user");
        assert_eq!(rows(&branch, "SELECT user_email FROM orders WHERE user_id = 9999").await, [["gone@corp.example"]], "an order whose user isn't there, as it was");

        let masks = [("public.users.email".to_string(), "email".to_string())].into_iter().collect();
        pg.mask("proj", "br-sub", None, &masks, &relations, &roll_previews::mask::Salt::new("rpv-relations")).await.unwrap();
        assert_eq!(rows(&branch, "SELECT count(*) FROM users WHERE email LIKE '%@corp.example'").await, [["0"]], "users' emails masked");
        assert_eq!(rows(&branch, "SELECT count(*) FROM orders o JOIN users u ON u.id = o.user_id WHERE o.user_email IS DISTINCT FROM u.email").await, [["0"]], "and each order's copy masked the same");
        assert_eq!(rows(&branch, "SELECT count(*) FROM orders WHERE user_email LIKE '%@corp.example'").await, [["0"]], "every order's copy masked");
    }

    /// A rule that fails says its table and SQLSTATE, never Postgres's message, which names the
    /// row's value (`invalid input syntax for type integer: "…"`); the roles the failed subset
    /// made are gone. (Docker, as above.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs Docker"]
    async fn subset_on_real_postgres_rule_error_names_no_value() {
        use roll_previews::ports::Brancher;
        let (server, pg) = subset_parent(
            "error",
            "CREATE TABLE customers (id serial PRIMARY KEY, email text NOT NULL);
             INSERT INTO customers (email) SELECT 'person' || i || '@corp.example' FROM generate_series(1, 10) i;",
        )
        .await;
        let bad: roll_previews::settings::SubsetRule = serde_json::from_value(serde_json::json!({ "tables": { "public.customers": "where email::int > 0" } })).unwrap();
        let failed = format!("{:#}", pg.subset("proj", "pv-bad", &bad, &[]).await.expect_err("a rule casting emails to numbers fails"));
        assert!(failed.contains("public.customers's rule") && failed.contains("SQLSTATE 22P02") && !failed.contains("corp.example"), "{failed}");
        let su = server.connect("parent").await;
        assert_eq!(rows(&su, r"SELECT count(*) FROM pg_roles WHERE rolname LIKE 'roll\_subset\_%'").await, [["0"]]);
    }

    /// A subset's time on the parent is bounded (the limits here a test's, `TEST_LIMITS`): a rule
    /// past the reading role's limit per statement fails, saying so, and one past the deadline
    /// fails naming it, its statement ended at once rather than left running on the parent.
    /// Either way no subset role or session is left. (Docker, as above.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs Docker"]
    async fn subset_on_real_postgres_stops_at_its_limits() {
        use roll_previews::ports::Brancher;
        use std::time::{Duration, Instant};
        let (server, pg) = subset_parent("limits", "CREATE TABLE customers (id serial PRIMARY KEY); INSERT INTO customers SELECT FROM generate_series(1, 10);").await;
        let sleeping = |secs: u32| -> roll_previews::settings::SubsetRule {
            serde_json::from_value(serde_json::json!({ "tables": { "public.customers": format!("where (SELECT true FROM pg_catalog.pg_sleep({secs}))") } })).unwrap()
        };
        let left = async || {
            let su = server.connect("postgres").await;
            let roles = rows(&su, r"SELECT count(*) FROM pg_roles WHERE rolname LIKE 'roll\_subset\_%'").await;
            let sessions = rows(&su, "SELECT count(*) FROM pg_stat_activity WHERE query LIKE '%pg_sleep%' AND pid <> pg_backend_pid()").await;
            (roles[0][0].clone(), sessions[0][0].clone())
        };

        let per_statement = super::super::subset::Limits { statement: Duration::from_millis(200), deadline: Duration::from_secs(120), rows: 1_000 };
        let failed = super::super::subset::TEST_LIMITS.scope(per_statement, pg.subset("proj", "pv-slow-rule", &sleeping(30), &[])).await.expect_err("a rule past its statement's limit fails");
        let failed = format!("{failed:#}");
        assert!(failed.contains("public.customers's rule") && failed.contains("SQLSTATE 57014") && failed.contains("runs for at most 200 ms"), "{failed}");
        assert_eq!(left().await, ("0".into(), "0".into()), "roles and sessions left behind");

        let deadline = super::super::subset::Limits { statement: Duration::from_secs(120), deadline: Duration::from_secs(1), rows: 1_000 };
        let started = Instant::now();
        let failed = super::super::subset::TEST_LIMITS.scope(deadline, pg.subset("proj", "pv-slow-subset", &sleeping(30), &[])).await.expect_err("a subset past its deadline fails");
        let failed = format!("{failed:#}");
        assert!(failed.contains("a subset may hold its snapshot of the parent for at most 1 s"), "{failed}");
        assert!(started.elapsed() < Duration::from_secs(20), "the subset waited for its rule: {:?}", started.elapsed());
        assert_eq!(left().await, ("0".into(), "0".into()), "the rule's statement still runs on the parent, or its role is left");
    }

    /// A subset's estimate, from the parent's statistics alone, is near what the subset then
    /// keeps, table by table and in all: a `where` by the planner's estimate (planned as a role
    /// of the estimate's own, gone after), children down from it, and the customers its orders
    /// reference; it says which tables are kept whole, and a rule set over a lowered cap is
    /// flagged. (Docker, as above.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs Docker"]
    async fn subset_on_real_postgres_estimate_is_near_what_it_keeps() {
        use roll_previews::ports::Brancher;
        let (server, pg) = subset_parent(
            "estimate",
            "CREATE TABLE countries (code text PRIMARY KEY);
             CREATE TABLE customers (id bigserial PRIMARY KEY, country text REFERENCES countries);
             CREATE TABLE orders (id bigserial PRIMARY KEY, customer_id bigint NOT NULL REFERENCES customers, placed date NOT NULL);
             CREATE TABLE order_items (order_id bigint REFERENCES orders, line int, PRIMARY KEY (order_id, line));
             CREATE TABLE notes (id serial PRIMARY KEY);
             INSERT INTO countries SELECT 'c' || i FROM generate_series(1, 50) i;
             INSERT INTO customers (country) SELECT 'c' || (1 + i % 50) FROM generate_series(1, 2000) i;
             INSERT INTO orders (customer_id, placed) SELECT 1 + abs(hashint4(i)) % 2000, date '2025-01-01' + i % 600 FROM generate_series(1, 20000) i;
             INSERT INTO order_items SELECT o, l FROM generate_series(1, 20000) o, generate_series(1, 3) l;
             INSERT INTO notes SELECT FROM generate_series(1, 500);
             ANALYZE;",
        )
        .await;
        let rules: roll_previews::settings::SubsetRule = serde_json::from_value(serde_json::json!({
            "percent": 10,
            "tables": { "public.orders": "where placed >= date '2025-01-01' + 540", "public.countries": "all", "public.notes": "none" },
            "children": { "public.order_items": ["public.orders"] }
        }))
        .unwrap();
        let stats = pg.subset_stats("proj", &rules, &[]).await.unwrap().expect("Postgres has subsets");
        let estimate = roll_previews::subset::estimate(&stats, &rules).unwrap();
        let su = server.connect("parent").await;
        assert_eq!(rows(&su, r"SELECT count(*) FROM pg_roles WHERE rolname LIKE 'roll\_subset\_%'").await, [["0"]], "the estimate's role is left");
        drop(su);

        pg.subset("proj", "pv-estimate", &rules, &[]).await.unwrap();
        let branch = server.connect("pv_subset").await;
        let mut kept = 0;
        for t in ["countries", "customers", "orders", "order_items", "notes"] {
            let got: f64 = rows(&branch, &format!("SELECT count(*) FROM {t}")).await[0][0].parse().unwrap();
            kept += got as u64;
            let e = estimate.tables.iter().find(|e| e.table == format!("public.{t}")).unwrap_or_else(|| panic!("no estimate for {t}: {estimate:?}"));
            let near = if got == 0.0 { e.kept == 0 } else { (0.5..=2.0).contains(&(e.kept as f64 / got)) };
            assert!(near, "{t}: estimated {} rows, the subset kept {got}: {estimate:?}", e.kept);
            eprintln!("{t}: estimated {}, kept {got}", e.kept);
        }
        assert!((0.67..=1.5).contains(&(estimate.total as f64 / kept as f64)), "estimated {} rows in all, the subset kept {kept}", estimate.total);
        let t = |n: &str| estimate.tables.iter().find(|e| e.table == n).unwrap();
        assert!(t("public.countries").whole && !t("public.orders").whole && t("public.orders").own.is_some(), "{estimate:?}");
        assert!(!estimate.over_cap && !estimate.over_deadline && estimate.max_rows == 10_000_000, "{estimate:?}");

        let lowered = super::super::subset::Limits { statement: std::time::Duration::from_secs(60), deadline: std::time::Duration::from_secs(900), rows: 5_000 };
        let stats = super::super::subset::TEST_LIMITS.scope(lowered, pg.subset_stats("proj", &rules, &[])).await.unwrap().unwrap();
        let over = roll_previews::subset::estimate(&stats, &rules).unwrap();
        assert!(over.over_cap && over.max_rows == 5_000 && over.of_cap > 1.0, "{over:?}");
    }

    /// Removes the computes and networks a test's own pg-control made (labelled with its home).
    struct PgControlComputes(String);

    impl Drop for PgControlComputes {
        fn drop(&mut self) {
            let label = format!("label=roll.home={}", self.0);
            for (list, rm) in [(["ps", "-a", "{{.Names}}"], &["rm", "-fv"][..]), (["network", "ls", "{{.Name}}"], &["network", "rm"][..])] {
                let Ok(out) = std::process::Command::new("docker").args(&list[..2]).args(["--filter", &label, "--format", list[2]]).output() else { continue };
                let names: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(String::from).collect();
                if !names.is_empty() {
                    let _ = std::process::Command::new("docker").args(rm).args(&names).output();
                }
            }
        }
    }

    /// roll's hosted fleet's path (#1691), through a real pg-control with `tenant_superuser` off:
    /// connection strings name no login, the proxy refuses the superuser, and the operator's SQL
    /// runs as the branch's own role. A subset signs in as roles of its own, and it and masking
    /// run roll's superuser SQL in process ([`super::Su::Internal`]): the branch holds the rule's
    /// rows with their foreign key, the masked column is masked, and no subset role is left. On a
    /// compute set to log every statement, the masks' salt is in no line of its log.
    /// (Docker: `cargo test -p rolld --bin rolld fleets_path -- --ignored`.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs Docker"]
    async fn subset_and_masks_on_real_pg_control_take_the_fleets_path() {
        use roll_previews::ports::Brancher;
        let home = tempfile::Builder::new().prefix("rpv-fleet-").tempdir().unwrap();
        let _computes = PgControlComputes(home.path().display().to_string());
        let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_addr = api_listener.local_addr().unwrap();
        let proxy_listen = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let mut config = pg_control::Config::local(home.path().to_path_buf());
        config.public_port = proxy_listen.port();
        config.learn_answers_at_start = false;
        config.tenant_superuser = false;
        let control = pg_control::Control::new(config).await.unwrap();
        let router = pg_control::api::router(control.clone());
        tokio::spawn(async move { axum::serve(api_listener, router).await });
        let proxy = pg_proxy::Proxy::new(pg_control::api::proxy_router(control.clone()), pg_proxy::ProxyConfig { listen: proxy_listen, default_endpoint: None });
        tokio::spawn(async move { proxy.serve().await });

        let project = control.create_project("rpv-fleet", Some(18)).await.unwrap();
        let main = control.branch_in(&project.id, "main").unwrap();
        let main_ep = control.store.endpoint_for_branch(&main.id).unwrap().expect("main's endpoint").id;
        control.ensure_running(&main_ep).await.unwrap();
        let started = std::time::Instant::now();
        while control.store.bases(&main.id).unwrap().is_empty() {
            assert!(started.elapsed() < std::time::Duration::from_secs(120), "no base image of main");
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        let pg = super::Postgres(super::super::Api::new(api_addr), super::Su::Internal(control.clone()));
        // The tenant's tables, made as the operator: as the branch's own role here.
        let made = pg.0.post(&format!("/v1/endpoints/{main_ep}/query"), serde_json::json!({ "sql":
            "CREATE TABLE customers (id int PRIMARY KEY, email text NOT NULL);
             CREATE TABLE orders (id int PRIMARY KEY, customer_id int NOT NULL REFERENCES customers);
             INSERT INTO customers SELECT i, 'person' || i || '@corp.example' FROM generate_series(1, 100) i;
             INSERT INTO orders SELECT i, 1 + i % 100 FROM generate_series(1, 300) i;" })).await.unwrap();
        assert_eq!(made["ran_as"], serde_json::json!(main.id), "{made}");

        let rules: roll_previews::settings::SubsetRule = serde_json::from_value(serde_json::json!({ "tables": { "public.orders": "where id % 10 = 0", "public.customers": "0%" } })).unwrap();
        let branch = pg.subset(&project.id, "pv-fleet", &rules, &[]).await.unwrap().r#ref;
        let p = pg.0.get(&format!("/v1/projects/{}", project.id)).await.unwrap();
        let of = |id: &str| p["branches"].as_array().unwrap().iter().find(|b| b["id"] == id).cloned().unwrap();
        let branch_ep = of(&branch)["endpoint"]["id"].as_str().unwrap().to_string();
        // A server whose admin logs every statement as it arrives, and how long each took: the
        // salt reaches neither its log nor anything else masking leaves behind.
        for sql in ["ALTER SYSTEM SET log_statement = 'all'", "ALTER SYSTEM SET log_min_duration_statement = 0", "SELECT pg_reload_conf()"] {
            pg.1.run(&pg.0, &branch_ep, sql).await.unwrap();
        }
        let computes_log = || {
            let home = format!("label=roll.home={}", home.path().display());
            let ids = std::process::Command::new("docker").args(["ps", "-q", "--filter", &home, "--filter", "label=roll.endpoint"]).output().unwrap();
            String::from_utf8_lossy(&ids.stdout).split_whitespace().map(|id| {
                let out = std::process::Command::new("docker").args(["logs", id]).output().unwrap();
                format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
            }).collect::<String>()
        };
        let started = std::time::Instant::now();
        for n in 0.. {
            pg.1.run(&pg.0, &branch_ep, &format!("SELECT 'rpv-logged-{n}'")).await.unwrap();
            if computes_log().contains(&format!("rpv-logged-{n}")) {
                break;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(30), "the compute's log never showed a statement");
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        let masks: std::collections::BTreeMap<String, String> = [("public.customers.email".to_string(), "email".to_string())].into();
        pg.mask(&project.id, &branch, None, &masks, &[], &roll_previews::mask::Salt::new("rpv-fleet-salt")).await.unwrap();
        let logged = computes_log();
        assert!(logged.contains("VACUUM (FULL, ANALYZE)"), "masking logged nothing at all: {logged}");
        assert!(!logged.contains("rpv-fleet-salt"), "the salt is in the server's log: {logged}");
        assert!(!of(&main.id)["connection_uri"].as_str().unwrap().contains('@'), "a connection string names a login: {p}");
        let one = async |ep: &str, sql: &str| -> String {
            let results = control.query(ep, sql, pg_control::SqlAs::Internal).await.unwrap();
            results.last().and_then(|r| r.rows.first()).and_then(|r| r[0].clone()).unwrap_or_default()
        };
        // The rule's 30 orders and the 10 customers they reference, the key intact; nothing else.
        assert_eq!(one(&branch_ep, "SELECT count(*) FILTER (WHERE id % 10 = 0) || '/' || count(*) FROM public.orders").await, "30/30");
        assert_eq!(one(&branch_ep, "SELECT count(*) FROM public.customers").await, "10");
        assert_eq!(one(&branch_ep, "SELECT count(*) FROM public.orders o WHERE NOT EXISTS (SELECT FROM public.customers c WHERE c.id = o.customer_id)").await, "0");
        assert_eq!(one(&branch_ep, "SELECT count(*) FROM pg_constraint WHERE contype = 'f' AND conrelid = 'public.orders'::regclass AND convalidated").await, "1");
        // Masked on the branch only.
        assert_eq!(one(&branch_ep, "SELECT count(*) FROM public.customers WHERE email NOT LIKE '%@example.invalid'").await, "0");
        assert_eq!(one(&main_ep, "SELECT count(*) FROM public.customers WHERE email LIKE '%@corp.example'").await, "100");
        // The subset's roles went, on both computes.
        for ep in [&main_ep, &branch_ep] {
            assert_eq!(one(ep, r"SELECT count(*) FROM pg_roles WHERE rolname LIKE 'roll\_subset\_%'").await, "0", "a subset role is left on {ep}");
        }
        // The fleet's conditions: the superuser doesn't sign in through the proxy.
        let mut su = tokio_postgres::Config::new();
        su.host("127.0.0.1").port(proxy_listen.port()).user(pg_control::control::SUPERUSER).password(&project.password).dbname("main").options(format!("endpoint={main_ep}"));
        let Err(refused) = su.connect(tokio_postgres::NoTls).await else { panic!("the superuser signed in through the proxy") };
        assert!(refused.as_db_error().is_some_and(|e| e.message().contains("doesn't sign in from outside")), "{refused:?}");
    }
}
