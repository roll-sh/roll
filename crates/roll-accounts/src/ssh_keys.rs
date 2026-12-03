//! A person's SSH public keys (docs/accounts.md, "SSH keys"): what they sign in to roll apps' SSH
//! listener with (`ssh`, `scp`, `sftp` and `rsync` to an instance). Only public keys come to roll;
//! each is one person's (a key on two accounts couldn't say who signed in), found by its SHA-256
//! fingerprint as OpenSSH prints it. Adding one needs a fresh session, as a passkey does.
//!
//! The listener asks [`Accounts::ssh_key_person`] on every connection: a person who can't sign in
//! any more (disabled, deleted, outside the allowed domains) has no key. Failed attempts count per
//! address in the durable throttle ([`Accounts::ssh_failed`]), as other sign-ins do.

use crate::{Accounts, Error, Result, new_id};
use base64::Engine as _;
use code_sql::{OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Keys one person keeps.
const PER_PERSON: usize = 20;
/// Failed SSH sign-ins from one address in [`WINDOW_MS`] before every key is refused there.
const FAILS: i64 = 30;
const WINDOW_MS: i64 = 10 * 60_000;
/// How often [`Accounts::ssh_failed`] removes counters past their window, at most.
const PRUNE_EVERY_MS: i64 = 60_000;

/// The key types roll takes: OpenSSH's current ones. Not DSA, not certificates, and not the `sk-`
/// hardware forms yet: their signatures carry whether the key was touched, and neither the key
/// library nor the SSH one checks that, so a key made to require a touch would sign in without
/// one.
const TYPES: [&str; 5] = ["ssh-ed25519", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521", "ssh-rsa"];

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct SshKey {
    pub id: String,
    pub name: String,
    /// `SHA256:…`, as `ssh-keygen -lf` and `ssh -v` print it.
    pub fingerprint: String,
    /// `ssh-ed25519`, `ssh-rsa`, …
    pub kind: String,
    /// The `authorized_keys` line, without its comment.
    pub public_key: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

/// A public key as `id_ed25519.pub` holds it, read: its type, its blob's base64 and the blob's
/// fingerprint. RSA keys need 2048 bits.
pub fn parse(line: &str) -> std::result::Result<(String, String, String), &'static str> {
    const BAD: &str = "a public key is one line as `ssh-keygen` writes it: `ssh-ed25519 AAAA… comment` (an id_….pub file)";
    if line.len() > 16 << 10 {
        return Err(BAD);
    }
    let mut words = line.split_whitespace();
    let (Some(kind), Some(b64)) = (words.next(), words.next()) else { return Err(BAD) };
    if line.trim_start().starts_with("-----") || kind.contains("PRIVATE") {
        return Err("that's a private key: paste the .pub file's line, and keep the private key to yourself");
    }
    if !TYPES.contains(&kind) {
        return Err("roll takes ssh-ed25519, ecdsa-sha2-nistp256/384/521 and ssh-rsa of 2048 bits or more (not sk-… hardware keys yet)");
    }
    let blob = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| BAD)?;
    // The blob names its own type first; an RSA one then has its exponent and modulus.
    let mut r = &blob[..];
    let mut string = || -> Option<&[u8]> {
        let n = u32::from_be_bytes(r.get(..4)?.try_into().ok()?) as usize;
        let s = r.get(4..4 + n)?;
        r = &r[4 + n..];
        Some(s)
    };
    if string() != Some(kind.as_bytes()) {
        return Err(BAD);
    }
    if kind == "ssh-rsa" {
        let (Some(_e), Some(n)) = (string(), string()) else { return Err(BAD) };
        let bits = n.iter().position(|b| *b != 0).map_or(0, |i| (n.len() - i) * 8 - n[i].leading_zeros() as usize);
        if bits < 2048 {
            return Err("an RSA key needs 2048 bits or more: make an Ed25519 one (ssh-keygen -t ed25519)");
        }
    }
    let fingerprint = format!("SHA256:{}", base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(&blob)));
    Ok((kind.to_string(), base64::engine::general_purpose::STANDARD.encode(&blob), fingerprint))
}

/// The throttle's key for an address: an IPv6 one counts as its /64 (one subscriber's), so a
/// client can't get a fresh count per address.
fn throttle_key(ip: std::net::IpAddr) -> String {
    match ip.to_canonical() {
        std::net::IpAddr::V6(v6) => format!("ssh:{}/64", std::net::Ipv6Addr::from(u128::from(v6) & !((1u128 << 64) - 1))),
        v4 => format!("ssh:{v4}"),
    }
}

fn name_ok(name: &str) -> Result<String> {
    let n: String = name.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string();
    if n.chars().count() > 64 {
        return Err(Error::BadRequest("a key's name is at most 64 characters".into(), None));
    }
    Ok(n)
}

impl Accounts {
    pub fn ssh_keys(&self, user: &str) -> Result<Vec<SshKey>> {
        Ok(self.db.read(|c| {
            c.query("SELECT id, name, fingerprint, public_key, created_at, last_used_at FROM ssh_keys WHERE user_id = ? ORDER BY created_at, id", [user], |r| {
                let line: String = r.get(3)?;
                Ok(SshKey { id: r.get(0)?, name: r.get(1)?, fingerprint: r.get(2)?, kind: line.split(' ').next().unwrap_or_default().to_string(), public_key: line, created_at: r.get(4)?, last_used_at: r.get(5)? })
            })
        })?)
    }

    /// `user` adds the key on `line`, named `name` (default: its comment).
    pub fn ssh_key_add(&self, user: &str, name: Option<&str>, line: &str) -> Result<SshKey> {
        let (kind, b64, fingerprint) = parse(line.trim()).map_err(|e| Error::BadRequest(e.into(), Some("public_key")))?;
        let comment = line.split_whitespace().skip(2).collect::<Vec<_>>().join(" ");
        let name = name_ok(name.unwrap_or(&comment))?;
        let name = if name.is_empty() { kind.clone() } else { name };
        let (id, now, public_key) = (new_id("ssh"), self.db.now_ms()?, format!("{kind} {b64}"));
        enum Out {
            Added,
            Mine,
            Theirs,
            Full,
        }
        let out = self.db.write(|c| {
            match c.query_row("SELECT user_id FROM ssh_keys WHERE fingerprint = ?", [&fingerprint], |r| r.get::<_, String>(0)).optional()? {
                Some(u) if u == user => return Ok(Out::Mine),
                Some(_) => return Ok(Out::Theirs),
                None => {}
            }
            if c.query_row("SELECT COUNT(*) FROM ssh_keys WHERE user_id = ?", [user], |r| r.get::<_, i64>(0))? >= PER_PERSON as i64 {
                return Ok(Out::Full);
            }
            // Another write took the fingerprint since the check: someone's (a write that re-runs
            // finds it above).
            let added = c.execute("INSERT INTO ssh_keys (id, user_id, fingerprint, public_key, name, created_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (fingerprint) DO NOTHING", params![id, user, fingerprint, public_key, name, now])?;
            Ok::<_, code_sql::Error>(if added == 1 { Out::Added } else { Out::Theirs })
        })?;
        match out {
            Out::Added => Ok(SshKey { id, name, fingerprint, kind, public_key, created_at: now, last_used_at: None }),
            Out::Mine => Err(Error::Conflict("this key is already on your account".into())),
            Out::Theirs => Err(Error::Conflict("this key is on another roll account: a key signs in one person, so make another (ssh-keygen -t ed25519)".into())),
            Out::Full => Err(Error::BadRequest(format!("an account keeps at most {PER_PERSON} SSH keys: remove one first"), None)),
        }
    }

    pub fn ssh_key_remove(&self, user: &str, id: &str) -> Result<()> {
        match self.db.write(|c| c.execute("DELETE FROM ssh_keys WHERE id = ? AND user_id = ?", [id, user]))? {
            0 => Err(Error::NotFound(format!("no SSH key {id}"))),
            _ => Ok(()),
        }
    }

    /// The person whose key has `fingerprint`, if they can sign in now; `used`: it's being used
    /// (noted at most every five minutes).
    pub fn ssh_key_person(&self, fingerprint: &str, used: bool) -> Result<Option<String>> {
        let Some((user, last)) = self.db.read(|c| c.query_row("SELECT user_id, last_used_at FROM ssh_keys WHERE fingerprint = ?", [fingerprint], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))).optional())? else {
            return Ok(None);
        };
        if self.person(&user)?.is_none() {
            return Ok(None);
        }
        let now = self.db.now_ms()?;
        if used && last.is_none_or(|t| now - t >= 5 * 60_000) {
            self.db.write(|c| c.execute("UPDATE ssh_keys SET last_used_at = ? WHERE fingerprint = ?", params![now, fingerprint]))?;
        }
        Ok(Some(user))
    }

    /// One failed SSH sign-in from `ip` counted: whether it's still within [`FAILS`] a window.
    /// Counters past their window go too, at most once a minute (a scan of the table), so
    /// addresses that tried once leave nothing behind.
    pub fn ssh_failed(&self, ip: std::net::IpAddr) -> Result<bool> {
        let now = self.db.now_ms()?;
        let last = self.ssh_pruned.load(std::sync::atomic::Ordering::Relaxed);
        if now - last >= PRUNE_EVERY_MS && self.ssh_pruned.compare_exchange(last, now, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed).is_ok() {
            self.db.write(|c| c.execute("DELETE FROM throttle WHERE key LIKE 'ssh:%' AND since <= ?", [now - WINDOW_MS]))?;
        }
        self.attempt(&throttle_key(ip), FAILS, WINDOW_MS)
    }

    /// Whether `ip` may try now (nothing counted).
    pub fn ssh_allowed(&self, ip: std::net::IpAddr) -> Result<bool> {
        let now = self.db.now_ms()?;
        let key = throttle_key(ip);
        let row = self.db.read(|c| c.query_row("SELECT n, since FROM throttle WHERE key = ?", [&key], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).optional())?;
        Ok(row.is_none_or(|(n, since)| now - since >= WINDOW_MS || n < FAILS))
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn public_keys_parse_and_fingerprint_as_openssh_does() {
        let ed = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl ada@laptop";
        let (kind, _, fp) = parse(ed).unwrap();
        // What `ssh-keygen -lf` prints for it (the SSH listener finds keys by this).
        assert_eq!((kind.as_str(), fp.as_str()), ("ssh-ed25519", "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU"));
        assert!(parse("ssh-dss AAAAB3NzaC1kc3MAAACBAP").is_err());
        assert!(parse("sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29t").unwrap_err().contains("not sk-"));
        assert!(parse("-----BEGIN OPENSSH PRIVATE KEY-----").unwrap_err().contains("private key"));
        // The blob names another type than the line does.
        assert!(parse("ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl").is_err());
    }
}
