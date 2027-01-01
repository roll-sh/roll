//! Who may connect to a database (docs/databases/mysql-users.md). One table has every login: the users
//! made through the API, and those made in SQL, which the engine tells of through [`Logins`]. It is in the
//! catalog, not in the database, so that a wrong password is refused without waking it, and no branch or old
//! state of the data has a password in it. What a user made in SQL may do is in the database.
//!
//! Every connection looks its user up. The API's passwords are roll's own random ones, and of any password
//! only what checks one is stored.

use crate::Address;
use code_sql::{Backend, OptionalExtension, Row, now_ms, params};
use mysql_engine::{Before, Directory, LoginRecord, Managed, ROLL, Verifier};
use mysql_types::Error as SqlError;
use serde::{Deserialize, Serialize};
use tenant_control::{Catalog, DAY_MS, Error, Result};

/// No database's or user's name is longer, in bytes.
const LONGEST: usize = 255;

/// So long after somebody tried it last a replaced password is known as such.
const OLD_MS: i64 = 7 * DAY_MS;
/// And its last try is written no more often than this.
const TRIED_MS: i64 = DAY_MS / 4;

/// Of one database, made through the API.
pub const MAX_USERS: i64 = 100;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    #[default]
    Full,
    ReadOnly,
}

impl Access {
    fn as_str(self) -> &'static str {
        match self {
            Access::Full => "full",
            Access::ReadOnly => "read_only",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct User {
    /// What the API's paths call it: its name, or `name@host` for one made in SQL.
    pub name: String,
    /// What a client gives as the user.
    pub login: String,
    /// `None` for one made in SQL: what it may do is what it was granted.
    pub access: Option<Access>,
    /// Where it may connect from; `%` is anywhere.
    pub host: String,
    /// `false` for one made in SQL without a password, or whose account is locked.
    pub can_log_in: bool,
    pub created_ms: i64,
    pub password_ms: i64,
}

/// A user with a password just made: the only time it is shown.
#[derive(Serialize)]
pub struct NewUser {
    #[serde(flatten)]
    pub about: User,
    pub password: String,
    pub url: String,
}

/// `id` of one made through the API is when it was made. An `inherited` one is a branch's parent's: a view it
/// made is still read as that user, and nobody logs in as it.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS logins (
  db_id TEXT NOT NULL, name TEXT NOT NULL, host TEXT NOT NULL, id INTEGER NOT NULL, access TEXT,
  inherited INTEGER NOT NULL, verifier TEXT, locked INTEGER NOT NULL, require_tls INTEGER NOT NULL,
  max_connections INTEGER NOT NULL, created_ms INTEGER NOT NULL, password_ms INTEGER NOT NULL,
  PRIMARY KEY (db_id, name, host)
);
CREATE INDEX IF NOT EXISTS logins_verifier ON logins (verifier);
CREATE INDEX IF NOT EXISTS logins_id ON logins (db_id, id);
";

/// The tables, and what came to them since the first release. `old_verifier` is of the password before this one, and `old_ms` when that was
/// tried last or replaced: [`mysql_engine::Before`].
pub(crate) fn add_to(db: &code_sql::Db) -> code_sql::Result<()> {
    db.ensure_schema(SCHEMA)?;
    db.add_column("logins", "old_verifier", "TEXT")?;
    db.add_column("logins", "old_ms", "BIGINT")?;
    db.ensure_schema("CREATE INDEX IF NOT EXISTS logins_old ON logins (old_verifier) WHERE old_verifier IS NOT NULL;")
}

const COLS: &str = "name, host, access, verifier IS NOT NULL AND locked = 0, created_ms, password_ms";

/// An API's password is 170 random bits: a plain hash of it can't be guessed back. (One given in SQL has to
/// be worth trying: mysql-engine's `access/password.rs`.)
pub(crate) fn verifier(password: &str) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(Sha256::digest(password.as_bytes())))
}

fn access(stored: &str) -> Access {
    // Anything but `full` may only read.
    if stored == Access::Full.as_str() { Access::Full } else { Access::ReadOnly }
}

/// A user's name and host, from what the API's paths call it. (A host has no `@`; a name in SQL may.)
fn parts(name: &str) -> (&str, &str) {
    name.rsplit_once('@').unwrap_or((name, "%"))
}

/// One of a database's accounts, as its connections are known by.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub db: String,
    pub user: String,
    /// [`LoginRecord::id`].
    pub account: u64,
}

/// One of roll's own.
pub(crate) fn new_password() -> String {
    roll_auth::credentials::new_secret(roll_auth::credentials::MYSQL_PASSWORD_PREFIX)
}

#[derive(Clone)]
pub struct Users {
    catalog: Catalog,
    address: Address,
}

impl Users {
    pub fn open(catalog: Catalog, address: Address) -> Result<Self> {
        add_to(catalog.sql())?;
        Ok(Self { catalog, address })
    }

    fn user(&self, db: &str, r: &Row) -> code_sql::Result<User> {
        let (name, host): (String, String) = (r.get(0)?, r.get(1)?);
        let stored: Option<String> = r.get(2)?;
        Ok(User {
            login: self.address.login(db, &name),
            name: if stored.is_some() { name } else { format!("{name}@{host}") },
            access: stored.as_deref().map(access),
            host,
            can_log_in: r.get(3)?,
            created_ms: r.get(4)?,
            password_ms: r.get(5)?,
        })
    }

    fn shown(&self, db: &str, about: User, password: String) -> NewUser {
        NewUser { url: self.address.url(db, parts(&about.name).0, &password), about, password }
    }

    /// Whether a new user can be called `name`, by its letters alone.
    pub fn check_name(name: &str) -> Result<()> {
        if name.is_empty() || name.len() > 32 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(Error::Invalid("name: 1-32 letters, digits, '-' or '_'".into()));
        }
        if name == ROLL {
            return Err(Error::Invalid(format!("name: {ROLL} is what requests over the API run as")));
        }
        Ok(())
    }

    /// (Names that only the database's own accounts have aren't seen here: [`crate::api`] asks it.)
    pub fn create(&self, db: &str, name: &str, access: Access) -> Result<NewUser> {
        self.catalog.live(db)?;
        Self::check_name(name)?;
        let password = new_password();
        let now = now_ms();
        let made = self.catalog.sql().write(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM logins WHERE db_id = ?1 AND access IS NOT NULL AND inherited = 0", [db], |r| r.get(0))?;
            if n >= MAX_USERS {
                return Ok(None);
            }
            // One made in SQL at a narrower host would take this one's place there.
            let of_sql: i64 = c.query_row("SELECT COUNT(*) FROM logins WHERE db_id = ?1 AND name = ?2 AND access IS NULL", [db, name], |r| r.get(0))?;
            if of_sql > 0 {
                return Ok(Some(0));
            }
            // (A name the branch only has from its parent is free.)
            c.execute("DELETE FROM logins WHERE db_id = ?1 AND name = ?2 AND inherited = 1", [db, name])?;
            let sql = "INSERT INTO logins (db_id, name, host, id, access, inherited, verifier, locked, require_tls, max_connections, created_ms, password_ms)
                       VALUES (?1, ?2, '%', ?5, ?3, 0, ?4, 0, 0, 0, ?5, ?5) ON CONFLICT (db_id, name, host) DO NOTHING";
            Ok::<_, code_sql::Error>(Some(c.execute(sql, params![db, name, access.as_str(), verifier(&password), now])?))
        })?;
        match made {
            None => Err(Error::Invalid(format!("a database has at most {MAX_USERS} users made here"))),
            Some(0) => Err(Error::conflict("exists", format!("there is a user {name} already"))),
            Some(_) => {
                let about = User { name: name.to_string(), login: self.address.login(db, name), access: Some(access), host: "%".into(), can_log_in: true, created_ms: now, password_ms: now };
                Ok(self.shown(db, about, password))
            }
        }
    }

    /// Whether anybody is or was `name` here: a user, or in a branch one of its parent's.
    pub fn knows(&self, db: &str, name: &str) -> Result<bool> {
        let sql = "SELECT COUNT(*) FROM logins WHERE db_id = ?1 AND name = ?2 AND host = '%'";
        Ok(self.catalog.sql().query_row(sql, [db, name], |r| r.get::<_, i64>(0))? > 0)
    }

    /// A new password for `name`, made through the API; the old one is refused from the next connection on.
    pub fn rotate(&self, db: &str, name: &str) -> Result<NewUser> {
        self.catalog.live(db)?;
        let (user, host) = parts(name);
        let password = new_password();
        let done = self.catalog.sql().execute(
            "UPDATE logins SET old_verifier = verifier, old_ms = ?5, verifier = ?4, password_ms = ?5 WHERE db_id = ?1 AND name = ?2 AND host = ?3 AND access IS NOT NULL AND inherited = 0",
            params![db, user, host, verifier(&password), now_ms()],
        )?;
        if done == 0 {
            return Err(no_such(name));
        }
        self.with(db, name, password)
    }

    /// `name` and the password it has just got.
    pub(crate) fn with(&self, db: &str, name: &str, password: String) -> Result<NewUser> {
        Ok(self.shown(db, self.find(db, name)?, password))
    }

    pub fn login(&self, db: &str, name: &str) -> Result<Login> {
        let (user, host) = parts(name);
        let sql = "SELECT id FROM logins WHERE db_id = ?1 AND name = ?2 AND host = ?3 AND inherited = 0";
        let id: Option<i64> = self.catalog.sql().query_row(sql, [db, user, host], |r| r.get(0)).optional()?;
        Ok(Login { db: db.into(), user: user.into(), account: id.ok_or_else(|| no_such(name))? as u64 })
    }

    fn find(&self, db: &str, name: &str) -> Result<User> {
        let (user, host) = parts(name);
        let sql = format!("SELECT {COLS} FROM logins WHERE db_id = ?1 AND name = ?2 AND host = ?3 AND inherited = 0");
        self.catalog.sql().query_row(&sql, [db, user, host], |r| self.user(db, r)).optional()?.ok_or_else(|| no_such(name))
    }

    /// Those made through the API first, each by name.
    pub fn list(&self, db: &str) -> Result<Vec<User>> {
        let sql = format!("SELECT {COLS} FROM logins WHERE db_id = ?1 AND inherited = 0 ORDER BY access IS NULL, name, host");
        Ok(self.catalog.sql().query(&sql, [db], |r| self.user(db, r))?)
    }

    /// Whether `name` was made in SQL: its account is in the database, and is changed and dropped there, which
    /// changes its login too.
    pub fn is_of_sql(&self, db: &str, name: &str) -> Result<bool> {
        Ok(self.find(db, name)?.access.is_none())
    }

    pub fn delete(&self, db: &str, name: &str) -> Result<()> {
        let sql = "DELETE FROM logins WHERE db_id = ?1 AND name = ?2 AND access IS NOT NULL AND inherited = 0";
        match self.catalog.sql().execute(sql, [db, name])? {
            0 => Err(no_such(name)),
            _ => Ok(()),
        }
    }

    /// The login of one made in SQL whose account the database hasn't (any more): it was dropped just now, or a
    /// restore went back to before it was made. It would stand in the way of a wider one of the same name.
    pub fn forget_login(&self, db: &str, name: &str) -> Result<()> {
        let (user, host) = parts(name);
        self.catalog.sql().execute("DELETE FROM logins WHERE db_id = ?1 AND name = ?2 AND host = ?3 AND access IS NULL AND inherited = 0", [db, user, host])?;
        Ok(())
    }

    /// Everything that may let `user` into database `db`, one for each host; [`LoginRecord::choose`] picks by
    /// where the client is. `None`: the database isn't there or is deleted. Asked on every connection, never
    /// remembered.
    ///
    /// One question, which looks for both and has a row at least, whatever there is: the time of a refusal is to say little of whether there
    /// is such a database. (Some 10 µs less where there is none, of 340: mysql-control's `how_long_a_refusal_takes`.)
    pub fn records(&self, db: &str, user: &str) -> Result<Option<Vec<LoginRecord>>> {
        Ok(self.records_of(&[(db.to_string(), user.to_string())])?.pop().flatten())
    }

    /// [`Users::records`] of several, each a database and a user, in their order: one question for all of them.
    pub fn records_of(&self, of: &[(String, String)]) -> Result<Vec<Option<Vec<LoginRecord>>>> {
        // (These come from clients. One that can't be a name isn't asked for: it would spoil the question for all the others.)
        let can_be = |name: &str| name.len() <= LONGEST && !name.contains('\0');
        let asked: Vec<_> = of.iter().enumerate().filter(|(_, (db, user))| can_be(db) && can_be(user)).map(|(n, (db, user))| (n, db, user)).collect();
        let mut all = vec![None; of.len()];
        if asked.is_empty() {
            return Ok(all);
        }
        let asked = serde_json::to_string(&asked).unwrap_or_else(|e| unreachable!("numbers and text: {e}"));
        // (As one value: the statement's text is the same for however many.) Each is looked up by the index. Postgres can't know how
        // many there are, and joined in one step it reads both tables for a single one, until there are some 10,000.
        let (row, from, database, login) = match self.catalog.sql().backend() {
            Backend::Postgres => (
                "r.v",
                "json_array_elements(CAST(CAST(?1 AS TEXT) AS json)) AS r (v)",
                "LATERAL (SELECT id FROM databases WHERE id = q.db AND deleted_ms IS NULL OFFSET 0) d ON TRUE",
                "LATERAL (SELECT * FROM logins WHERE db_id = q.db AND name = q.name AND inherited = 0 OFFSET 0) l ON TRUE",
            ),
            Backend::Sqlite => ("value", "json_each(?1)", "databases d ON d.id = q.db AND d.deleted_ms IS NULL", "logins l ON l.db_id = q.db AND l.name = q.name AND l.inherited = 0"),
        };
        let sql = format!(
            "SELECT l.id, l.name, l.host, l.verifier, l.locked, l.require_tls, l.max_connections, l.access, d.id, q.n, l.old_verifier, l.old_ms
             FROM (SELECT CAST({row} ->> 0 AS BIGINT) AS n, {row} ->> 1 AS db, {row} ->> 2 AS name FROM {from}) q
             LEFT JOIN {database}
             LEFT JOIN {login}"
        );
        // Each row: whether the database is there, and a login. (One that was deleted still has its logins.)
        let found = self.catalog.sql().query(&sql, [asked], |r| {
            let (there, n) = (r.get::<_, Option<String>>(8)?.is_some(), r.get::<_, i64>(9)? as usize);
            let Some(id) = r.get::<_, Option<i64>>(0)? else { return Ok((n, there, None)) };
            // (One that can't be read lets nobody in.)
            let read = |v: Option<String>| v.and_then(|v| hex::decode(v).ok()?.try_into().ok());
            let verifier = read(r.get(3)?).map_or(Verifier::None, Verifier::Is);
            let before = read(r.get(10)?).zip(r.get::<_, Option<i64>>(11)?).map(|(verifier, tried_ms)| Before { verifier, tried_ms }).filter(|b| now_ms() - b.tried_ms < OLD_MS);
            Ok((n, there, Some(LoginRecord { id: id as u64, user: r.get(1)?, host: r.get(2)?, verifier, locked: r.get(4)?, require_tls: r.get(5)?, max_connections: r.get::<_, i64>(6)?.try_into().unwrap_or(0), owners: r.get::<_, Option<String>>(7)?.is_some(), before })))
        })?;
        for (n, _, login) in found.into_iter().filter(|(_, there, _)| *there) {
            if let Some(of) = all.get_mut(n) {
                of.get_or_insert_with(Vec::new).extend(login);
            }
        }
        Ok(all)
    }

    /// Somebody tried the password before the one that user `id` of database `db` has: it's still in use somewhere.
    pub(crate) fn tried_old(&self, db: &str, id: u64, b: &Before) -> Result<()> {
        let now = now_ms();
        if now - b.tried_ms >= TRIED_MS {
            let sql = "UPDATE logins SET old_ms = ?4 WHERE db_id = ?1 AND id = ?2 AND old_verifier = ?3 AND old_ms < ?5";
            self.catalog.sql().execute(sql, params![db, id as i64, hex::encode(b.verifier), now, now - TRIED_MS / 2])?;
        }
        Ok(())
    }

    /// Forget replaced passwords that nobody has tried for a week.
    pub(crate) fn forget_old(&self) -> Result<()> {
        self.catalog.sql().execute("UPDATE logins SET old_verifier = NULL, old_ms = NULL WHERE old_verifier IS NOT NULL AND old_ms < ?1", [now_ms() - OLD_MS])?;
        Ok(())
    }

    /// What access a user of the API has, by when it was made; `None` for any other.
    pub fn access_of(&self, db: &str, user: &str) -> Result<Option<Access>> {
        let sql = "SELECT access FROM logins WHERE db_id = ?1 AND name = ?2 AND access IS NOT NULL AND inherited = 0";
        Ok(self.catalog.sql().query_row(sql, [db, user], |r| r.get::<_, String>(0)).optional()?.as_deref().map(access))
    }

    /// Branch `to` begins with the names of `from`'s users of the API, and nobody logs in as one.
    pub fn inherit(&self, from: &str, to: &str) -> Result<()> {
        self.catalog.sql().execute(
            "INSERT INTO logins (db_id, name, host, id, access, inherited, verifier, locked, require_tls, max_connections, created_ms, password_ms)
             SELECT ?2, name, host, id, access, 1, NULL, 1, 0, 0, created_ms, password_ms FROM logins WHERE db_id = ?1 AND access IS NOT NULL
             ON CONFLICT (db_id, name, host) DO NOTHING",
            [from, to],
        )?;
        Ok(())
    }

    /// Give whoever has a password that was found where anyone reads it another one, which nobody knows.
    /// Answers whom it let in. Their connections are still open: [`crate::Mysql::revoke_leaked`].
    pub(crate) fn revoke_leaked(&self, password: &str) -> Result<Vec<Login>> {
        let (old, new) = (verifier(password), verifier(&new_password()));
        Ok(self.catalog.sql().write(|c| {
            let of = c.query("SELECT db_id, name, id FROM logins WHERE verifier = ?1 ORDER BY db_id", [&old], |r| Ok(Login { db: r.get(0)?, user: r.get(1)?, account: r.get::<_, i64>(2)? as u64 }))?;
            c.execute("UPDATE logins SET verifier = ?2, password_ms = ?3, old_verifier = NULL, old_ms = NULL WHERE verifier = ?1", params![old, new, now_ms()])?;
            // (Nor is it somebody's old one any more, whose application it may be that goes on with it.)
            c.execute("UPDATE logins SET old_verifier = NULL, old_ms = NULL WHERE old_verifier = ?1", [&old])?;
            Ok::<_, code_sql::Error>(of)
        })?)
    }
}

/// One database's users as its engine asks for them and tells of them.
pub struct Logins {
    pub users: Users,
    pub db: String,
}

/// The catalog's trouble names its hosts: that is for our log.
fn unkept(e: impl std::fmt::Display) -> SqlError {
    tracing::error!(error = %e, "a database's users couldn't be read or kept");
    SqlError::new(1105, "Unknown error: the database's users couldn't be read or stored just now: try again")
}

#[async_trait::async_trait]
impl Directory for Logins {
    async fn managed(&self) -> mysql_types::Result<Vec<Managed>> {
        let sql = "SELECT name, access, created_ms FROM logins WHERE db_id = ?1 AND access IS NOT NULL";
        let read = |r: &Row| Ok(Managed { name: r.get(0)?, read_only: access(&r.get::<_, String>(1)?) != Access::Full, created_ms: r.get(2)? });
        self.users.catalog.sql().query(sql, [&self.db], read).map_err(unkept)
    }

    async fn put(&self, l: LoginRecord) -> mysql_types::Result<()> {
        let (id, now) = (l.id as i64, now_ms());
        let kept = self.users.catalog.sql().write(|c| {
            let of_api: bool = c.query_row("SELECT COUNT(*) FROM logins WHERE db_id = ?1 AND name = ?2 AND access IS NOT NULL", [&self.db, &l.user], |r| Ok(r.get::<_, i64>(0)? > 0))?;
            type Was = (String, Option<String>, i64, i64, (Option<String>, Option<i64>));
            let sql = "SELECT name, verifier, created_ms, password_ms, old_verifier, old_ms FROM logins WHERE db_id = ?1 AND id = ?2 AND access IS NULL";
            let was: Option<Was> = c.query_row(sql, params![self.db, id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, (r.get(4)?, r.get(5)?)))).optional()?;
            // The API made one of that name since the engine last read them. (One that had the name before can be
            // changed still.)
            if of_api && was.as_ref().is_none_or(|w| w.0 != l.user) {
                return Ok(false);
            }
            let (_, before, created, changed, old) = was.unwrap_or((l.user.clone(), None, now, now, (None, None)));
            let (verifier, changed, old) = match l.verifier {
                Verifier::Unchanged => (before, changed, old),
                Verifier::None => (None, now, (None, None)),
                // (The same one again.)
                Verifier::Is(v) if before.as_deref() == Some(hex::encode(v).as_str()) => (before, now, old),
                Verifier::Is(v) => (Some(hex::encode(v)), now, (before.clone(), before.map(|_| now))),
            };
            c.execute("DELETE FROM logins WHERE db_id = ?1 AND access IS NULL AND (id = ?2 OR (name = ?3 AND host = ?4))", params![self.db, id, l.user, l.host])?;
            c.execute(
                "INSERT INTO logins (db_id, name, host, id, access, inherited, verifier, locked, require_tls, max_connections, created_ms, password_ms, old_verifier, old_ms) VALUES (?1, ?2, ?3, ?4, NULL, 0, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![self.db, l.user, l.host, id, verifier, l.locked, l.require_tls, l.max_connections as i64, created, changed, old.0, old.1],
            )?;
            Ok::<_, code_sql::Error>(true)
        });
        match kept.map_err(unkept)? {
            true => Ok(()),
            false => Err(SqlError::new(1396, format!("Operation CREATE USER failed for '{}'@'{}'", l.user, l.host))),
        }
    }

    async fn remove(&self, id: u64) -> mysql_types::Result<()> {
        self.users.catalog.sql().execute("DELETE FROM logins WHERE db_id = ?1 AND id = ?2 AND access IS NULL", params![self.db, id as i64]).map(drop).map_err(unkept)
    }
}

pub(crate) fn no_such(name: &str) -> Error {
    Error::NotFound(format!("no user {name}"))
}

/// For [`tenant_control::Engine::forget`].
pub fn forget(c: &code_sql::Conn<'_>, db: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM logins WHERE db_id = ?1", [db]).map(drop)
}
