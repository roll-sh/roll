//! Client keys: minted here, kept only as their SHA-256, looked up on every request.
//!
//! A key is `rgk_`, 52 random characters of lowercase base32 (260 bits) and 6 of checksum
//! (`roll_auth::credentials::new_secret`), so a scanner tells a real one from look-alike text and a
//! leaked one is revoked (docs/code/gateway.md, "Keys"). Keys made before the checksum (`rgk_` and
//! 43 base64url characters) still work for the machines that hold them.

use super::{Seen, Store, from_sql, sql_int};
use crate::{ClientRef, Secret};
use agent_proto::{GatewayClient, KeyLimits, MachineId, gateway_limits};
use rand::RngCore;
use roll_auth::credentials::{GATEWAY_KEY_PREFIX, checksum_ok, new_secret};
use rusqlite::{OptionalExtension, params};
use roll_crypto::sha2::{Digest, Sha256};

/// A key from before the checksum: `rgk_` + 43 base64url characters (32 bytes).
const LEGACY_LEN: usize = 4 + 43;
/// `last_used_at` is written at most this often per client.
const TOUCH_EVERY: u64 = 60_000;
/// Tools remembered per client.
const TOOLS: usize = 8;

/// A key's SHA-256, hex: what's stored, and what the relay keeps of a public key.
pub fn key_hash(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

/// Whether `key` is shaped like a client key at all (checked before it's hashed).
fn shaped(key: &str) -> bool {
    key.starts_with(GATEWAY_KEY_PREFIX)
        && (checksum_ok(key) || (key.len() == LEGACY_LEN && key[4..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')))
}

/// Equal without an early exit: the time it takes says nothing about where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && std::hint::black_box(a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y))) == 0
}

/// A key to mint.
#[derive(Clone, Debug, Default)]
pub struct NewClient {
    pub name: String,
    pub machine: Option<MachineId>,
    /// For the public address (made on the relay, for a person or a computer).
    pub public: bool,
    pub limits: KeyLimits,
    pub created_by: Option<String>,
}

fn check_name(name: &str) -> anyhow::Result<String> {
    let name = name.trim();
    if name.is_empty() || name.len() > gateway_limits::NAME || name.chars().any(char::is_control) {
        anyhow::bail!("a client's name is one line of 1 to {} bytes", gateway_limits::NAME);
    }
    Ok(name.to_string())
}

pub(super) fn issue(store: &Store, new: &NewClient, now: u64) -> anyhow::Result<(GatewayClient, Secret, String)> {
    let name = check_name(&new.name)?;
    let limits = new.limits.clone().check().map_err(anyhow::Error::msg)?;
    let key = Secret::new(new_secret(GATEWAY_KEY_PREFIX));
    let hash = key_hash(key.expose());
    let mut id = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut id);
    let last4 = key.expose()[key.expose().len() - 4..].to_string();
    let client = GatewayClient {
        id: format!("gwc_{}", hex::encode(id)),
        name,
        machine: new.machine.clone(),
        created_at: now,
        public: new.public,
        limits,
        last4: Some(last4),
        created_by: new.created_by.clone(),
        tools: Vec::new(),
    };

    let mut db = store.db();
    let tx = db.transaction()?;
    let mut replaced = Vec::new();
    if let Some(m) = &client.machine {
        let mut q = tx.prepare("DELETE FROM clients WHERE machine = ?1 RETURNING id")?;
        replaced = q.query_map([m.as_str()], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    }
    let live: i64 = tx.query_row("SELECT count(*) FROM clients", [], |r| r.get(0))?;
    if from_sql(live) >= gateway_limits::CLIENTS as u64 {
        anyhow::bail!("the gateway has {} clients already: revoke one first", gateway_limits::CLIENTS);
    }
    insert(&tx, &client, &hash)?;
    tx.commit()?;
    drop(db);
    let mut seen = store.seen();
    for id in replaced {
        seen.remove(&id);
    }
    Ok((client, key, hash))
}

fn insert(tx: &rusqlite::Transaction<'_>, c: &GatewayClient, hash: &str) -> anyhow::Result<()> {
    let limits = (!c.limits.is_none()).then(|| serde_json::to_string(&c.limits)).transpose()?;
    let tools = (!c.tools.is_empty()).then(|| serde_json::to_string(&c.tools)).transpose()?;
    tx.execute(
        "INSERT INTO clients (id, name, machine, hash, created_at, public, limits, last4, created_by, tools) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![c.id, c.name, c.machine.as_ref().map(MachineId::as_str), hash, sql_int(c.created_at), i64::from(c.public), limits, c.last4, c.created_by, tools],
    )?;
    // Whose day it counts in: the person its limits name (a bot's key for a member's turns), else its maker.
    if let Some(person) = c.limits.person.as_ref().or(c.created_by.as_ref()) {
        tx.execute("INSERT INTO client_people (client, person) VALUES (?1, ?2) ON CONFLICT (client) DO NOTHING", params![c.id, person])?;
    }
    Ok(())
}

pub(super) fn verify(store: &Store, key: &str, now: u64) -> anyhow::Result<Option<ClientRef>> {
    if !shaped(key) {
        return Ok(None);
    }
    let wanted = key_hash(key);
    let db = store.db();
    let found = db
        .query_row("SELECT id, machine, hash, public, limits, created_by FROM clients WHERE hash = ?1", [&wanted], |r| {
            let limits: Option<String> = r.get(4)?;
            Ok((
                ClientRef {
                    id: r.get(0)?,
                    machine: r.get::<_, Option<String>>(1)?.map(MachineId),
                    public: r.get::<_, i64>(3)? != 0,
                    limits: limits.and_then(|l| serde_json::from_str(&l).ok()).unwrap_or_default(),
                    created_by: r.get(5)?,
                },
                r.get::<_, String>(2)?,
            ))
        })
        .optional()?;
    let Some((client, stored)) = found else { return Ok(None) };
    if !same(stored.as_bytes(), wanted.as_bytes()) {
        return Ok(None);
    }
    let mut seen = store.seen();
    // The map holds live clients only (revoke and issue drop entries), so it's bounded by
    // `CLIENTS`; clear it if another process's revocations ever leave it oversized.
    if seen.len() > 4 * gateway_limits::CLIENTS {
        seen.clear();
    }
    let entry = seen.entry(client.id.clone()).or_insert(Seen { at: now, written: None, tools: Vec::new() });
    entry.at = entry.at.max(now);
    if entry.written.is_none_or(|w| now.saturating_sub(w) >= TOUCH_EVERY) {
        entry.written = Some(now);
        db.execute("UPDATE clients SET last_used_at = max(coalesce(last_used_at, 0), ?2) WHERE id = ?1", params![client.id, sql_int(now)])?;
    }
    Ok(Some(client))
}

/// Notes that `client` was used from `tool` (written once per tool, at most [`TOOLS`]).
pub(super) fn saw_tool(store: &Store, client: &str, tool: &str) -> anyhow::Result<()> {
    {
        let mut seen = store.seen();
        let Some(entry) = seen.get_mut(client) else { return Ok(()) };
        if entry.tools.iter().any(|t| t == tool) {
            return Ok(());
        }
        entry.tools.push(tool.to_string());
    }
    let db = store.db();
    let tools: Option<String> = db.query_row("SELECT tools FROM clients WHERE id = ?1", [client], |r| r.get(0)).optional()?.flatten();
    let mut tools: Vec<String> = tools.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    if tools.iter().any(|t| t == tool) || tools.len() >= TOOLS {
        return Ok(());
    }
    tools.push(tool.to_string());
    db.execute("UPDATE clients SET tools = ?2 WHERE id = ?1", params![client, serde_json::to_string(&tools)?])?;
    Ok(())
}

/// Changes a client's name or limits. `false`: no such client.
pub(super) fn set_limits(store: &Store, id: &str, name: Option<&str>, limits: KeyLimits) -> anyhow::Result<bool> {
    let limits = limits.check().map_err(anyhow::Error::msg)?;
    let name = name.map(check_name).transpose()?;
    let json = (!limits.is_none()).then(|| serde_json::to_string(&limits)).transpose()?;
    let mut db = store.db();
    let tx = db.transaction()?;
    let n = tx.execute("UPDATE clients SET limits = ?2, name = coalesce(?3, name) WHERE id = ?1", params![id, json, name])?;
    if n > 0
        && let Some(person) = &limits.person
    {
        tx.execute("INSERT INTO client_people (client, person) VALUES (?1, ?2) ON CONFLICT (client) DO UPDATE SET person = excluded.person", params![id, person])?;
    }
    tx.commit()?;
    Ok(n > 0)
}

pub(super) fn revoke(store: &Store, id: &str) -> anyhow::Result<bool> {
    let gone = store.db().execute("DELETE FROM clients WHERE id = ?1", [id])? > 0;
    store.seen().remove(id);
    Ok(gone)
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<GatewayClient> {
    let limits: Option<String> = r.get(5)?;
    let tools: Option<String> = r.get(8)?;
    Ok(GatewayClient {
        id: r.get(0)?,
        name: r.get(1)?,
        machine: r.get::<_, Option<String>>(2)?.map(MachineId),
        created_at: from_sql(r.get(3)?),
        public: r.get::<_, i64>(4)? != 0,
        limits: limits.and_then(|l| serde_json::from_str(&l).ok()).unwrap_or_default(),
        last4: r.get(6)?,
        created_by: r.get(7)?,
        tools: tools.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default(),
    })
}

const COLUMNS: &str = "id, name, machine, created_at, public, limits, last4, created_by, tools";

pub(super) fn list(store: &Store) -> anyhow::Result<Vec<GatewayClient>> {
    let db = store.db();
    let mut q = db.prepare(&format!("SELECT {COLUMNS} FROM clients ORDER BY created_at, id"))?;
    let rows = q.query_map([], row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A public client as it moves with the gateway (docs/code/gateway.md, "Moving it"): its hash,
/// never a key.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct MovingClient {
    pub client: GatewayClient,
    pub hash: String,
}

impl std::fmt::Debug for MovingClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MovingClient").field("id", &self.client.id).finish_non_exhaustive()
    }
}

/// The public clients, with their hashes: what a move carries (machines' keys are issued again
/// as each joins the gateway where it goes).
pub(super) fn public(store: &Store) -> anyhow::Result<Vec<MovingClient>> {
    let db = store.db();
    let mut q = db.prepare(&format!("SELECT {COLUMNS}, hash FROM clients WHERE public = 1 ORDER BY created_at, id"))?;
    let rows = q.query_map([], |r| Ok(MovingClient { client: row(r)?, hash: r.get(9)? }))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Takes moved public clients in (one already here by id or hash is kept as it is). How many.
pub(super) fn take(store: &Store, moving: &[MovingClient]) -> anyhow::Result<u32> {
    let mut db = store.db();
    let tx = db.transaction()?;
    let mut took = 0;
    for m in moving {
        let ok = m.client.public && m.hash.len() == 64 && m.hash.bytes().all(|b| b.is_ascii_hexdigit());
        let there: i64 = tx.query_row("SELECT count(*) FROM clients WHERE id = ?1 OR hash = ?2", params![m.client.id, m.hash], |r| r.get(0))?;
        let live: i64 = tx.query_row("SELECT count(*) FROM clients", [], |r| r.get(0))?;
        if !ok || there > 0 || from_sql(live) >= gateway_limits::CLIENTS as u64 {
            continue;
        }
        let mut c = m.client.clone();
        c.machine = None;
        c.name = check_name(&c.name)?;
        c.limits = c.limits.check().map_err(anyhow::Error::msg)?;
        insert(&tx, &c, &m.hash)?;
        took += 1;
    }
    tx.commit()?;
    Ok(took)
}

pub(super) fn last_used(store: &Store) -> anyhow::Result<Vec<(String, u64)>> {
    let db = store.db();
    let mut q = db.prepare("SELECT id, last_used_at FROM clients WHERE last_used_at IS NOT NULL ORDER BY id")?;
    let mut out: Vec<(String, u64)> = q.query_map([], |r| Ok((r.get(0)?, from_sql(r.get(1)?))))?.collect::<Result<_, _>>()?;
    // What `verify` saw since it last wrote: newer than the table.
    let seen = store.seen();
    for (id, at) in &mut out {
        if let Some(s) = seen.get(id.as_str()) {
            *at = (*at).max(s.at);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_carry_a_checksum_and_old_ones_still_read() {
        let k = new_secret(GATEWAY_KEY_PREFIX);
        assert_eq!(k.len(), 4 + 52 + 6);
        assert!(shaped(&k));
        let mut off = k.clone().into_bytes();
        off[10] = if off[10] == b'a' { b'b' } else { b'a' };
        assert!(!shaped(std::str::from_utf8(&off).unwrap()), "one character off fails its checksum");
        assert!(shaped(&format!("rgk_{}", "A".repeat(43))), "a key from before the checksum");
        assert!(!shaped("rgk_short"));
        assert!(same(b"abc", b"abc") && !same(b"abc", b"abd") && !same(b"abc", b"ab"));
    }
}
