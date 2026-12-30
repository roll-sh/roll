//! Tokens of databases: what a client connects with. Only a hash is stored, a token is shown once,
//! and every request looks its token up, so a revoked one is refused from the next request on.

use code_sql::{OptionalExtension, Row, now_ms, params};
use serde::{Deserialize, Serialize};
use tenant_control::{Catalog, Database, Error, Result, random_name};

pub const PREFIX: &str = roll_auth::credentials::SQLITE_TOKEN_PREFIX;
/// Of one database, expired ones too.
pub const MAX_TOKENS: i64 = 200;
const SEEN_EVERY_MS: i64 = 3_600_000;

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
pub struct Token {
    pub id: String,
    pub name: String,
    pub access: Access,
    /// Its last 4 characters.
    pub hint: String,
    pub created_ms: i64,
    pub expires_ms: Option<i64>,
    pub last_used_ms: Option<i64>,
}

/// A token just made: the only time it is shown.
#[derive(Serialize)]
pub struct NewToken {
    #[serde(flatten)]
    pub about: Token,
    pub token: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct NewTokenBody {
    pub name: Option<String>,
    #[serde(default)]
    pub access: Access,
    pub expires_ms: Option<i64>,
}

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tokens (
  id TEXT PRIMARY KEY, db_id TEXT NOT NULL, hash TEXT NOT NULL UNIQUE, name TEXT NOT NULL, access TEXT NOT NULL,
  hint TEXT NOT NULL, created_ms INTEGER NOT NULL, expires_ms INTEGER, last_used_ms INTEGER
);
CREATE INDEX IF NOT EXISTS tokens_db ON tokens (db_id, created_ms);
";
const COLS: &str = "id, name, access, hint, created_ms, expires_ms, last_used_ms";

fn token(r: &Row) -> code_sql::Result<Token> {
    let access: String = r.get(2)?;
    // Anything but `full` may only read.
    let access = if access == Access::Full.as_str() { Access::Full } else { Access::ReadOnly };
    Ok(Token { id: r.get(0)?, name: r.get(1)?, access, hint: r.get(3)?, created_ms: r.get(4)?, expires_ms: r.get(5)?, last_used_ms: r.get(6)? })
}

/// A token is 170 random bits: a plain hash of it can't be guessed back.
pub(crate) fn hash(token: &str) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(token.as_bytes()))
}

#[derive(Clone)]
pub struct Tokens {
    catalog: Catalog,
}

impl Tokens {
    pub fn open(catalog: Catalog) -> Result<Self> {
        catalog.sql().ensure_schema(SCHEMA)?;
        Ok(Self { catalog })
    }

    pub fn create(&self, db: &str, b: NewTokenBody) -> Result<NewToken> {
        self.catalog.live(db)?;
        let name = b.name.unwrap_or_else(|| "token".into());
        if name.is_empty() || name.chars().count() > 63 || name.chars().any(char::is_control) {
            return Err(Error::Invalid("name: 1-63 characters".into()));
        }
        if b.expires_ms.is_some_and(|t| t <= now_ms()) {
            return Err(Error::Invalid("expires_ms: a moment in the future".into()));
        }
        let secret = roll_auth::credentials::new_secret(PREFIX);
        let t = Token {
            id: format!("sqt_{}", random_name(12)),
            name,
            access: b.access,
            hint: secret[secret.len() - 4..].to_string(),
            created_ms: now_ms(),
            expires_ms: b.expires_ms,
            last_used_ms: None,
        };
        let made = self.catalog.sql().write(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM tokens WHERE db_id = ?1", [db], |r| r.get(0))?;
            if n >= MAX_TOKENS {
                return Ok(false);
            }
            c.execute(
                "INSERT INTO tokens (id, db_id, hash, name, access, hint, created_ms, expires_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![t.id, db, hash(&secret), t.name, t.access.as_str(), t.hint, t.created_ms, t.expires_ms],
            )?;
            Ok::<_, code_sql::Error>(true)
        })?;
        if !made {
            return Err(Error::Invalid(format!("a database has at most {MAX_TOKENS} tokens: revoke those nobody uses")));
        }
        Ok(NewToken { about: t, token: secret })
    }

    /// The database a token opens and what it may do there; `None` when it is unknown, revoked or
    /// expired, or its database is deleted. Asked on every request, never remembered.
    pub fn check(&self, secret: &str) -> Result<Option<(Database, Access)>> {
        if !roll_auth::credentials::checksum_ok(secret) {
            return Ok(None);
        }
        let hash = hash(secret);
        let found = self
            .catalog
            .sql()
            .query_row(&format!("SELECT {COLS}, db_id FROM tokens WHERE hash = ?1"), [&hash], |r| Ok((token(r)?, r.get::<_, String>(7)?)))
            .optional()?;
        let now = now_ms();
        let Some((t, db)) = found.filter(|(t, _)| t.expires_ms.is_none_or(|e| e > now)) else { return Ok(None) };
        let Some(d) = self.catalog.find(&db)?.filter(|d| d.deleted_ms.is_none()) else { return Ok(None) };
        if t.last_used_ms.is_none_or(|seen| seen + SEEN_EVERY_MS < now) {
            self.catalog.sql().execute("UPDATE tokens SET last_used_ms = ?2 WHERE id = ?1", params![t.id, now])?;
        }
        Ok(Some((d, t.access)))
    }

    pub(crate) fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// If the token opens database `db` still, as [`Tokens::check`] found: where that one's data is now ([`Database::tenant`]).
    pub fn opens(&self, secret: &str, db: &str) -> Result<Option<String>> {
        let sql = "SELECT d.tenant FROM tokens t JOIN databases d ON d.id = t.db_id WHERE t.hash = ?1 AND t.db_id = ?2 AND (t.expires_ms IS NULL OR t.expires_ms > ?3) AND d.deleted_ms IS NULL";
        Ok(self.catalog.sql().query_row(sql, params![hash(secret), db, now_ms()], |r| r.get(0)).optional()?)
    }

    pub fn list(&self, db: &str) -> Result<Vec<Token>> {
        Ok(self.catalog.sql().query(&format!("SELECT {COLS} FROM tokens WHERE db_id = ?1 ORDER BY created_ms DESC, id"), [db], token)?)
    }

    pub fn count(&self, db: &str) -> Result<i64> {
        Ok(self.catalog.sql().query_row("SELECT COUNT(*) FROM tokens WHERE db_id = ?1", [db], |r| r.get(0))?)
    }

    pub fn revoke(&self, db: &str, id: &str) -> Result<()> {
        match self.catalog.sql().execute("DELETE FROM tokens WHERE db_id = ?1 AND id = ?2", [db, id])? {
            0 => Err(Error::NotFound(format!("no token {id}"))),
            _ => Ok(()),
        }
    }

    /// Revoke a token that was found where anyone reads it, given the token itself. Answers the
    /// database it opened.
    pub fn revoke_leaked(&self, secret: &str) -> Result<Option<String>> {
        let hash = hash(secret);
        Ok(self.catalog.sql().write(|c| {
            let db: Option<String> = c.query_row("SELECT db_id FROM tokens WHERE hash = ?1", [&hash], |r| r.get(0)).optional()?;
            c.execute("DELETE FROM tokens WHERE hash = ?1", [&hash])?;
            Ok::<_, code_sql::Error>(db)
        })?)
    }
}

/// For [`tenant_control::Engine::forget`].
pub fn forget(c: &code_sql::Conn<'_>, db: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM tokens WHERE db_id = ?1", [db]).map(drop)
}
