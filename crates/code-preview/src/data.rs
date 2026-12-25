//! A preview's data: a branch of the repo's roll Postgres project and of its roll Redis
//! database, so every change runs against a private copy of real data.

use async_trait::async_trait;
use std::sync::Arc;

/// A branch and how the preview's container reaches it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataBranch {
    pub id: String,
    pub url: String,
}

/// A call that copies names the repository it's for (`repo`: its name, then the ones it was renamed
/// away from, [`crate::preview::names_of`]): `roll.toml` can name any database, so each asks first
/// whether the repository may have it. A delete doesn't ask: a preview's own copy is roll's, and it
/// goes wherever the database it was copied from is by then.
#[async_trait]
pub trait DataBranches: Send + Sync {
    /// Branch `project`'s `main` as `name` (or return the branch if it already exists).
    async fn postgres_branch(&self, repo: &[String], project: &str, name: &str) -> anyhow::Result<DataBranch>;
    /// Delete the branch of `project` [`DataBranches::postgres_branch`] made as `name`. Anything
    /// else is left alone.
    async fn delete_postgres(&self, project: &str, branch_id: &str, name: &str) -> anyhow::Result<()>;
    /// Branch Redis database `db` as `name` (or return it if it already exists).
    async fn redis_branch(&self, repo: &[String], db: &str, name: &str) -> anyhow::Result<DataBranch>;
    /// Delete the branch of `db` [`DataBranches::redis_branch`] made as `name` (`None`: recorded
    /// before previews kept what they copied). Anything else is left alone.
    async fn delete_redis(&self, db: Option<&str>, id: &str, name: &str) -> anyhow::Result<()>;
}

/// Why a preview didn't start, in words anybody who has its address may read: written for the page,
/// with nothing in them from the repository, the databases or whatever failed. Any other error is
/// only for who can read the change.
#[derive(Debug)]
pub struct ForThePage(pub String);

impl std::fmt::Display for ForThePage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ForThePage {}

/// A database a `roll.toml` names, by its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Database<'a> {
    Postgres(&'a str),
    Redis(&'a str),
}

/// Whose a database is (rolld answers from the workspace's projects).
#[async_trait]
pub trait Homes: Send + Sync {
    /// Whether `db` is at home in a project that counts for the repository known by any of the
    /// names in `repo`.
    async fn at_home(&self, repo: &[String], db: Database<'_>) -> anyhow::Result<bool>;
}

/// The daemon's own Postgres and Redis control planes (`None`: that product is off on this
/// node, and previews that ask for its data fail saying so). A database is copied, or a copy used
/// again, only once [`Homes`] said yes.
pub struct RollData {
    postgres: Option<Arc<pg_control::Control>>,
    redis: Option<Arc<redis_control::Control>>,
    homes: Arc<dyn Homes>,
}

impl RollData {
    pub fn new(postgres: Option<Arc<pg_control::Control>>, redis: Option<Arc<redis_control::Control>>, homes: Arc<dyn Homes>) -> RollData {
        RollData { postgres, redis, homes }
    }

    /// Fails unless `db` is at home in a project of the repository's. Asked before the product is,
    /// and in the same words whether the database is someone else's, doesn't exist or nobody could
    /// tell: a preview's page says nothing of databases that aren't the repository's.
    async fn ask(&self, repo: &[String], db: Database<'_>) -> anyhow::Result<()> {
        match self.homes.at_home(repo, db).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(not_at_home(db)),
            Err(e) => {
                tracing::warn!(error = %e, "asking where a preview's database is at home");
                Err(not_at_home(db))
            }
        }
    }

    fn postgres(&self) -> anyhow::Result<&Arc<pg_control::Control>> {
        self.postgres.as_ref().ok_or_else(|| anyhow::anyhow!("roll postgres is off on this node (ROLL_PRODUCTS)"))
    }

    fn redis(&self) -> anyhow::Result<&Arc<redis_control::Control>> {
        self.redis.as_ref().ok_or_else(|| anyhow::anyhow!("roll redis is off on this node (ROLL_PRODUCTS)"))
    }
}

#[async_trait]
impl DataBranches for RollData {
    async fn postgres_branch(&self, repo: &[String], project_id: &str, name: &str) -> anyhow::Result<DataBranch> {
        self.ask(repo, Database::Postgres(project_id)).await?;
        let pg = self.postgres()?;
        pg.store.project(project_id)?.ok_or_else(|| not_at_home(Database::Postgres(project_id)))?;
        let branch = match pg.store.branch_by_name(project_id, name)? {
            // Found in this project, so a copy of it, unless it's the project's root itself.
            Some(b) if b.parent_id.is_some() => b,
            Some(_) => return Err(ForThePage(TAKEN.into()).into()),
            None => pg.create_branch(project_id, name, None, None).await.map_err(|e| anyhow::anyhow!("branching Postgres: {e}"))?,
        };
        // The branch's own role, never the project's: a preview runs a change's code (a fork's
        // too), and the project's role is the superuser, which can run programs on the compute
        // (`COPY … TO PROGRAM`). The branch's role owns the app's database and its objects, so
        // migrations work, and holds none of the file or program roles (pg-control `roles.rs`).
        let branch = pg.ensure_app_role(project_id, &branch.id).await.map_err(|e| anyhow::anyhow!("giving Postgres branch {} a role of its own: {e}", branch.id))?;
        let ep = pg.store.endpoint_for_branch(&branch.id)?.ok_or_else(|| anyhow::anyhow!("Postgres branch {} has no endpoint", branch.id))?;
        let url = pg.app_connection_uri(&branch, &ep.id).ok_or_else(|| anyhow::anyhow!("Postgres branch {} has no role of its own", branch.id))?;
        Ok(DataBranch { id: branch.id, url })
    }

    async fn delete_postgres(&self, project_id: &str, branch_id: &str, name: &str) -> anyhow::Result<()> {
        let pg = self.postgres()?;
        let Some(b) = pg.store.branch(branch_id)? else { return Ok(()) };
        if b.project_id != project_id || b.name != name || b.parent_id.is_none() {
            tracing::warn!(copy = name, "a preview's record names a Postgres branch that isn't its copy: left alone");
            return Ok(());
        }
        pg.delete_branch(project_id, branch_id).await.map_err(|e| anyhow::anyhow!("deleting Postgres branch: {e}"))
    }

    async fn redis_branch(&self, repo: &[String], db: &str, name: &str) -> anyhow::Result<DataBranch> {
        self.ask(repo, Database::Redis(db)).await?;
        let redis = self.redis()?;
        // By its id: a home outlives its database, and roll Redis takes a name where an id is gone.
        if redis.store.db(db)?.is_none() {
            return Err(not_at_home(Database::Redis(db)));
        }
        let d = match redis.store.db_by_name(name)? {
            // Names are the whole deployment's: one of this name counts only as this database's copy.
            Some(d) if d.parent_id.as_deref() == Some(db) => d,
            Some(_) => return Err(ForThePage(TAKEN.into()).into()),
            None => redis.branch(db, name, None).await.map_err(|e| anyhow::anyhow!("branching Redis: {e}"))?,
        };
        let conn = redis.connection(&d.id, &d.password);
        let url = conn["redis_url"].as_str().unwrap_or_default().to_string();
        Ok(DataBranch { id: d.id, url })
    }

    async fn delete_redis(&self, db: Option<&str>, id: &str, name: &str) -> anyhow::Result<()> {
        let redis = self.redis()?;
        let Some(d) = redis.store.db(id)? else { return Ok(()) };
        if d.name != name || d.parent_id.as_deref().is_none_or(|p| db.is_some_and(|db| db != p)) {
            tracing::warn!(copy = name, "a preview's record names a Redis database that isn't its copy: left alone");
            return Ok(());
        }
        redis.delete(id).await.map_err(|e| anyhow::anyhow!("deleting Redis branch: {e}"))
    }
}

/// A database of the copy's name that isn't a copy of the one asked for.
const TAKEN: &str = "a database with this preview's name isn't a copy of the one roll.toml names, so the preview doesn't use it. \
     If roll.toml named another one before, delete this preview and make it again";

/// What the preview says when a database isn't the repository's to copy.
fn not_at_home(db: Database<'_>) -> anyhow::Error {
    let (key, product, what) = match db {
        Database::Postgres(_) => ("postgres", "Postgres", "project"),
        Database::Redis(_) => ("redis", "Redis", "database"),
    };
    ForThePage(format!(
        "roll.toml names a roll {product} {what} (`{key}`) that this repository's previews can't copy.\n\n\
         It has to be at home in a project that has this repository on its canvas and whose owners own the repository. \
         Put the repository on the canvas of the project it was made in.\n\n\
         One that was made outside any project has no home. An admin of this roll gives it one: PUT /v1/workspace/projects/<project>/homes/{key}/<id>\n\n\
         If it's all in place, open the preview again in a moment."
    ))
    .into()
}

/// Connection URLs are written for clients on the host; a container reaches the host as
/// `host.docker.internal`.
pub fn for_container(url: &str) -> String {
    for local in ["@127.0.0.1:", "@localhost:", "@0.0.0.0:", "@[::1]:"] {
        if let Some(i) = url.find(local) {
            return format!("{}@host.docker.internal:{}", &url[..i], &url[i + local.len()..]);
        }
    }
    url.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_loopback_hosts_only() {
        assert_eq!(
            for_container("postgres://roll:pw@127.0.0.1:55432/main?options=endpoint%3Dep_1"),
            "postgres://roll:pw@host.docker.internal:55432/main?options=endpoint%3Dep_1"
        );
        assert_eq!(for_container("redis://default:t@localhost:56380"), "redis://default:t@host.docker.internal:56380");
        assert_eq!(for_container("redis://default:t@db.roll.sh:6379"), "redis://default:t@db.roll.sh:6379");
    }
}
