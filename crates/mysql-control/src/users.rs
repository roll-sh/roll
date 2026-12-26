//! A database's users: names and passwords clients connect with. They live in the catalog, not in
//! the database, so that a wrong password is refused without waking it. Every connection looks its
//! user up. Passwords are roll's own random ones, and only what checks one is stored.

use crate::Address;
use mysql_proto::auth::Secret;
use code_sql::{OptionalExtension, Row, now_ms, params};
use serde::{Deserialize, Serialize};
use tenant_control::{Catalog, Database, Error, Result};

/// Of one database.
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
    pub name: String,
    /// What a client gives as the user.
    pub login: String,
    pub access: Access,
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

/// What a connection needs to be let in.
#[derive(Clone, Debug)]
pub struct Login {
    pub database: Database,
    pub access: Access,
    /// `SHA256(SHA256(password))`: what caching_sha2_password's fast exchange is checked with.
    pub verifier: [u8; 32],
}

impl Login {
    /// What mysql-server checks a password with. (Clients that only know mysql_native_password, from
    /// before 2018, would need a SHA-1 of it.)
    pub fn secret(&self) -> Secret {
        Secret { sha2: self.verifier, sha1: None }
    }
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS users (
  db_id TEXT NOT NULL, name TEXT NOT NULL, access TEXT NOT NULL, verifier TEXT NOT NULL,
  created_ms INTEGER NOT NULL, password_ms INTEGER NOT NULL, PRIMARY KEY (db_id, name)
);
CREATE INDEX IF NOT EXISTS users_verifier ON users (verifier);
";
const COLS: &str = "name, access, created_ms, password_ms";

/// A password is 170 random bits: a plain hash of it can't be guessed back.
fn verifier(password: &str) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(Sha256::digest(password.as_bytes())))
}

fn access(stored: &str) -> Access {
    // Anything but `full` may only read.
    if stored == Access::Full.as_str() { Access::Full } else { Access::ReadOnly }
}

#[derive(Clone)]
pub struct Users {
    catalog: Catalog,
    address: Address,
}

impl Users {
    pub fn open(catalog: Catalog, address: Address) -> Result<Self> {
        catalog.sql().ensure_schema(SCHEMA)?;
        Ok(Self { catalog, address })
    }

    fn user(&self, db: &str, r: &Row) -> code_sql::Result<User> {
        let name: String = r.get(0)?;
        let stored: String = r.get(1)?;
        Ok(User { login: self.address.login(db, &name), name, access: access(&stored), created_ms: r.get(2)?, password_ms: r.get(3)? })
    }

    fn shown(&self, db: &str, about: User, password: String) -> NewUser {
        NewUser { url: self.address.url(db, &about.name, &password), about, password }
    }

    pub fn create(&self, db: &str, name: &str, access: Access) -> Result<NewUser> {
        self.catalog.live(db)?;
        if name.is_empty() || name.len() > 32 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(Error::Invalid("name: 1-32 letters, digits, '-' or '_'".into()));
        }
        let password = roll_auth::credentials::new_secret(roll_auth::credentials::MYSQL_PASSWORD_PREFIX);
        let now = now_ms();
        let made = self.catalog.sql().write(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM users WHERE db_id = ?1", [db], |r| r.get(0))?;
            if n >= MAX_USERS {
                return Ok(None);
            }
            let sql = "INSERT INTO users (db_id, name, access, verifier, created_ms, password_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?5) ON CONFLICT (db_id, name) DO NOTHING";
            Ok::<_, code_sql::Error>(Some(c.execute(sql, params![db, name, access.as_str(), verifier(&password), now])?))
        })?;
        match made {
            None => Err(Error::Invalid(format!("a database has at most {MAX_USERS} users"))),
            Some(0) => Err(Error::conflict("exists", format!("there is a user {name} already"))),
            Some(_) => {
                let about = User { name: name.to_string(), login: self.address.login(db, name), access, created_ms: now, password_ms: now };
                Ok(self.shown(db, about, password))
            }
        }
    }

    /// A new password for `name`; the old one is refused from the next connection on.
    pub fn rotate(&self, db: &str, name: &str) -> Result<NewUser> {
        self.catalog.live(db)?;
        let password = roll_auth::credentials::new_secret(roll_auth::credentials::MYSQL_PASSWORD_PREFIX);
        let done = self.catalog.sql().execute("UPDATE users SET verifier = ?3, password_ms = ?4 WHERE db_id = ?1 AND name = ?2", params![db, name, verifier(&password), now_ms()])?;
        if done == 0 {
            return Err(no_such(name));
        }
        let about = self.catalog.sql().query_row(&format!("SELECT {COLS} FROM users WHERE db_id = ?1 AND name = ?2"), [db, name], |r| self.user(db, r))?;
        Ok(self.shown(db, about, password))
    }

    pub fn list(&self, db: &str) -> Result<Vec<User>> {
        Ok(self.catalog.sql().query(&format!("SELECT {COLS} FROM users WHERE db_id = ?1 ORDER BY name"), [db], |r| self.user(db, r))?)
    }

    pub fn delete(&self, db: &str, name: &str) -> Result<()> {
        match self.catalog.sql().execute("DELETE FROM users WHERE db_id = ?1 AND name = ?2", [db, name])? {
            0 => Err(no_such(name)),
            _ => Ok(()),
        }
    }

    /// What lets `user` into database `db`. `None`: no such user, or the database is deleted, which a
    /// client isn't told apart from a wrong password. Asked on every connection, never remembered.
    pub fn login(&self, db: &str, user: &str) -> Result<Option<Login>> {
        let found: Option<(String, String)> = self
            .catalog
            .sql()
            .query_row("SELECT access, verifier FROM users WHERE db_id = ?1 AND name = ?2", [db, user], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((stored, verifier)) = found else { return Ok(None) };
        let Some(database) = self.catalog.find(db)?.filter(|d| d.deleted_ms.is_none()) else { return Ok(None) };
        let verifier = hex::decode(verifier).ok().and_then(|v| v.try_into().ok()).ok_or_else(|| Error::Internal(anyhow::anyhow!("the verifier of {user} of {db} can't be read")))?;
        Ok(Some(Login { database, access: access(&stored), verifier }))
    }

    /// Give the user of a password that was found where anyone reads it another one, which nobody
    /// knows. Answers the database it opened.
    pub fn revoke_leaked(&self, password: &str) -> Result<Option<String>> {
        let (old, new) = (verifier(password), verifier(&roll_auth::credentials::new_secret(roll_auth::credentials::MYSQL_PASSWORD_PREFIX)));
        Ok(self.catalog.sql().write(|c| {
            let db: Option<String> = c.query_row("SELECT db_id FROM users WHERE verifier = ?1", [&old], |r| r.get(0)).optional()?;
            c.execute("UPDATE users SET verifier = ?2, password_ms = ?3 WHERE verifier = ?1", params![old, new, now_ms()])?;
            Ok::<_, code_sql::Error>(db)
        })?)
    }
}

fn no_such(name: &str) -> Error {
    Error::NotFound(format!("no user {name}"))
}

/// For [`tenant_control::Engine::forget`].
pub fn forget(c: &code_sql::Conn<'_>, db: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM users WHERE db_id = ?1", [db]).map(drop)
}
