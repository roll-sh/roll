//! A person's SSH public keys (docs/accounts.md, "SSH keys"): what they sign in to roll apps' SSH
//! listener with (`ssh`, `scp`, `sftp` and `rsync` to an instance). Only public keys come to roll;
//! each is one person's (a key on two accounts couldn't say who signed in), found by its SHA-256
//! fingerprint as OpenSSH prints it. Adding one needs a fresh session, as a passkey does, and a
//! signature by the key's private half over a nonce roll issued for that person and that key
//! ([`Accounts::ssh_key_challenge`], [`crate::sshsig`]), as GitHub's verified keys do: anyone can
//! read someone's public key (GitHub shows them), and without the proof they could add it and
//! have its connections counted as theirs. Keys added before the proof existed stay usable,
//! marked `verified: false`, until [`UNVERIFIED_UNTIL_MS`]; proving one marks it. Proving one
//! another account holds unverified moves it to the prover, and the other account's person is
//! told (their security log and a mail; never the key).
//!
//! The listener asks [`Accounts::ssh_key_person`] on every connection: a person who can't sign in
//! any more (disabled, deleted, outside the allowed domains) has no key. Failed attempts count per
//! address in the durable throttle ([`Accounts::ssh_failed`]), as other sign-ins do.

use crate::sshsig::{self, Digests};
use crate::{Accounts, Error, Result, new_id, random};
use base64::Engine as _;
use code_sql::{OptionalExtension, params};
use serde::Serialize;
use roll_crypto::sha2::{Digest, Sha256};

/// Keys one person keeps.
const PER_PERSON: usize = 20;
/// Failed SSH sign-ins from one address in [`WINDOW_MS`] before every key is refused there.
const FAILS: i64 = 30;
const WINDOW_MS: i64 = 10 * 60_000;
/// How often [`Accounts::ssh_failed`] removes counters past their window, at most.
const PRUNE_EVERY_MS: i64 = 60_000;
/// How long a challenge's nonce may be signed and sent back.
const CHALLENGE_MS: i64 = 10 * 60_000;
/// 2027-03-01T00:00:00Z: from then on, keys from before the proof existed (`verified: false`)
/// sign nobody in (docs/accounts.md, "SSH keys").
pub const UNVERIFIED_UNTIL_MS: i64 = 1_803_859_200_000;

/// The key types roll takes: OpenSSH's current ones, and the hardware (`sk-`) forms GitHub and
/// GitLab take, whose proof must have been made with a touch ([`crate::sshsig`]). Not DSA, and
/// not certificates.
const TYPES: [&str; 7] = ["ssh-ed25519", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521", "ssh-rsa", "sk-ssh-ed25519@openssh.com", "sk-ecdsa-sha2-nistp256@openssh.com"];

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
    /// Added with a signature by its private half; keys from before the proof existed aren't.
    pub verified: bool,
}

/// What a person signs to add a key: [`sshsig::NAMESPACE`]'s signature over `nonce`, by the key.
#[derive(Clone, Debug, Serialize)]
pub struct SshChallenge {
    pub nonce: String,
    pub namespace: &'static str,
    pub expires_at: i64,
    /// The `ssh-keygen` line that signs it, with the key type's usual file.
    pub command: String,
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
        return Err("roll takes ssh-ed25519, ecdsa-sha2-nistp256/384/521, ssh-rsa of 2048 bits or more, and the security key forms sk-ssh-ed25519@openssh.com and sk-ecdsa-sha2-nistp256@openssh.com");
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
            c.query("SELECT id, name, fingerprint, public_key, created_at, last_used_at, verified FROM ssh_keys WHERE user_id = ? ORDER BY created_at, id", [user], |r| {
                let line: String = r.get(3)?;
                Ok(SshKey { id: r.get(0)?, name: r.get(1)?, fingerprint: r.get(2)?, kind: line.split(' ').next().unwrap_or_default().to_string(), public_key: line, created_at: r.get(4)?, last_used_at: r.get(5)?, verified: r.get::<_, Option<bool>>(6)?.unwrap_or(false) })
            })
        })?)
    }

    /// A nonce for `user` to sign with the key on `line`, good for [`CHALLENGE_MS`] and once. Only
    /// its digests are kept; a newer challenge for the same key replaces it.
    pub fn ssh_key_challenge(&self, user: &str, line: &str) -> Result<SshChallenge> {
        let (kind, _, fingerprint) = parse(line.trim()).map_err(|e| Error::BadRequest(e.into(), Some("public_key")))?;
        let nonce = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random::<32>());
        let d = Digests::of(nonce.as_bytes());
        let (now, sha256, sha512) = (self.db.now_ms()?, hex::encode(d.sha256), hex::encode(d.sha512));
        let open = self.db.write(|c| {
            c.execute("DELETE FROM ssh_key_challenges WHERE expires_at <= ? OR (user_id = ? AND fingerprint = ?)", params![now, user, fingerprint])?;
            if c.query_row("SELECT COUNT(*) FROM ssh_key_challenges WHERE user_id = ?", [user], |r| r.get::<_, i64>(0))? >= PER_PERSON as i64 {
                return Ok(false);
            }
            c.execute("INSERT INTO ssh_key_challenges (nonce_sha256, nonce_sha512, user_id, fingerprint, expires_at) VALUES (?, ?, ?, ?, ?)", params![sha256, sha512, user, fingerprint, now + CHALLENGE_MS])?;
            Ok::<_, code_sql::Error>(true)
        })?;
        if !open {
            return Err(Error::BadRequest("too many keys are waiting for their signatures: finish one, or wait ten minutes".into(), None));
        }
        let file = match kind.as_str() {
            "ssh-ed25519" => "id_ed25519",
            "ssh-rsa" => "id_rsa",
            "sk-ssh-ed25519@openssh.com" => "id_ed25519_sk",
            "sk-ecdsa-sha2-nistp256@openssh.com" => "id_ecdsa_sk",
            _ => "id_ecdsa",
        };
        let command = format!("printf '%s' '{nonce}' | ssh-keygen -Y sign -n {} -f ~/.ssh/{file}", sshsig::NAMESPACE);
        Ok(SshChallenge { nonce, namespace: sshsig::NAMESPACE, expires_at: now + CHALLENGE_MS, command })
    }

    /// `user` adds the key on `line`, named `name` (default: its comment), with `signature`: the
    /// key's SSHSIG over the nonce of `user`'s open challenge for it, which this uses up. Proving
    /// a key `user` already has marks it verified; proving one another account holds unverified
    /// moves it here (they couldn't prove it).
    /// Add (or prove) a key: it, and the mail to send to the person whose unverified key it was,
    /// when proving it moved it from their account.
    pub fn ssh_key_add(&self, user: &str, name: Option<&str>, line: &str, signature: &str) -> Result<(SshKey, Option<crate::Mail>)> {
        let (kind, b64, fingerprint) = parse(line.trim()).map_err(|e| Error::BadRequest(e.into(), Some("public_key")))?;
        let blob = base64::engine::general_purpose::STANDARD.decode(&b64).map_err(|_| Error::Internal("a parsed key's base64".into()))?;
        let comment = line.split_whitespace().skip(2).collect::<Vec<_>>().join(" ");
        let name = name_ok(name.unwrap_or(&comment))?;
        let name = if name.is_empty() { kind.clone() } else { name };
        let (id, now, public_key) = (new_id("ssh"), self.db.now_ms()?, format!("{kind} {b64}"));
        let challenge = self.db.read(|c| {
            c.query_row("SELECT nonce_sha256, nonce_sha512 FROM ssh_key_challenges WHERE user_id = ? AND fingerprint = ? AND expires_at > ?", params![user, fingerprint, now], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()
        })?;
        let Some((sha256, sha512)) = challenge else {
            return Err(Error::BadRequest("this key has no challenge waiting (they last ten minutes, once): ask for one and sign its nonce".into(), Some("no_challenge")));
        };
        let digests = match (hex::decode(&sha256).ok().and_then(|d| d.try_into().ok()), hex::decode(&sha512).ok().and_then(|d| d.try_into().ok())) {
            (Some(sha256), Some(sha512)) => Digests { sha256, sha512 },
            _ => return Err(Error::Internal("a stored SSH key challenge".into())),
        };
        sshsig::verify(signature, &blob, &digests).map_err(|e| Error::BadRequest(e.into(), Some("bad_signature")))?;
        enum Out {
            /// Added; the person it moved from, and the name it had there.
            Added(Option<(String, String)>),
            Proved(String),
            Mine,
            Theirs,
            Full,
            Used,
        }
        let out = self.db.write(|c| {
            let held = c
                .query_row("SELECT id, user_id, verified, name FROM ssh_keys WHERE fingerprint = ?", [&fingerprint], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<bool>>(2)?.unwrap_or(false), r.get::<_, String>(3)?)))
                .optional()?;
            let mine = match &held {
                Some((_, u, true, _)) if u == user => return Ok(Out::Mine),
                Some((_, _, true, _)) => return Ok(Out::Theirs),
                Some((held_id, u, false, _)) => (u == user).then(|| held_id.clone()),
                None => None,
            };
            if mine.is_none() && c.query_row("SELECT COUNT(*) FROM ssh_keys WHERE user_id = ?", [user], |r| r.get::<_, i64>(0))? >= PER_PERSON as i64 {
                return Ok(Out::Full);
            }
            // The nonce is used up here, with the key: a replay finds nothing.
            if c.execute("DELETE FROM ssh_key_challenges WHERE nonce_sha256 = ? AND user_id = ? AND fingerprint = ? AND expires_at > ?", params![sha256, user, fingerprint, now])? == 0 {
                return Ok(Out::Used);
            }
            if let Some(held_id) = mine {
                c.execute("UPDATE ssh_keys SET verified = ? WHERE id = ?", params![true, held_id])?;
                return Ok(Out::Proved(held_id));
            }
            if let Some((theirs, _, _, _)) = &held {
                c.execute("DELETE FROM ssh_keys WHERE id = ?", [theirs])?;
            }
            // Another write took the fingerprint since the check: someone's (a write that re-runs
            // finds it above).
            let added = c.execute("INSERT INTO ssh_keys (id, user_id, fingerprint, public_key, name, created_at, verified) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (fingerprint) DO NOTHING", params![id, user, fingerprint, public_key, name, now, true])?;
            Ok::<_, code_sql::Error>(if added == 1 { Out::Added(held.map(|(_, u, _, n)| (u, n))) } else { Out::Theirs })
        })?;
        match out {
            Out::Added(moved) => {
                let mail = moved.and_then(|(from, was)| self.ssh_key_moved(&from, &was, &fingerprint));
                Ok((SshKey { id, name, fingerprint, kind, public_key, created_at: now, last_used_at: None, verified: true }, mail))
            }
            Out::Proved(id) => Ok((self.ssh_keys(user)?.into_iter().find(|k| k.id == id).ok_or_else(|| Error::NotFound(format!("no SSH key {id}")))?, None)),
            Out::Mine => Err(Error::Conflict("this key is already on your account".into())),
            Out::Theirs => Err(Error::Conflict("this key is on another roll account: a key signs in one person, so make another (ssh-keygen -t ed25519)".into())),
            Out::Full => Err(Error::BadRequest(format!("an account keeps at most {PER_PERSON} SSH keys: remove one first"), None)),
            Out::Used => Err(Error::BadRequest("this key's challenge was already used: ask for another and sign its nonce".into(), Some("no_challenge"))),
        }
    }

    /// `from`'s unverified key (named `name` there) moved to whoever proved it: in their security
    /// log, and the mail that tells them (none when they have no address to send it to). Its
    /// name and fingerprint only, never the key, and never who proved it.
    fn ssh_key_moved(&self, from: &str, name: &str, fingerprint: &str) -> Option<crate::Mail> {
        self.record(crate::audit::AccountEvent {
            actor: "roll".into(),
            action: "ssh_key.removed".into(),
            method: "-".into(),
            target: Some(from.to_string()),
            ok: true,
            status: 200,
            ip: None,
            user_agent: None,
            detail: serde_json::json!({ "name": name, "fingerprint": fingerprint, "why": "another account proved it holds the key's private half" }),
        });
        let u = self.user(from).ok().filter(|u| !u.disabled && !u.email.is_empty())?;
        let text = format!(
            "The SSH key \"{name}\" ({fingerprint}) was on your roll account without proof that you hold its private half (it was added before roll asked for one).\n\nAnother roll account has now signed for it with that private half, so the key is theirs: it no longer signs you in to roll apps' SSH.\n\nIf this key is yours, someone else has its private half: stop using it, make a new one (ssh-keygen -t ed25519) and add it on your account page.\n"
        );
        Some(crate::Mail { to: u.email, subject: "An SSH key left your roll account".into(), text, html: None })
    }

    pub fn ssh_key_remove(&self, user: &str, id: &str) -> Result<()> {
        match self.db.write(|c| c.execute("DELETE FROM ssh_keys WHERE id = ? AND user_id = ?", [id, user]))? {
            0 => Err(Error::NotFound(format!("no SSH key {id}"))),
            _ => Ok(()),
        }
    }

    /// Every SSH key of `user`'s removed, and their keys' open challenges, when an admin cuts
    /// them off (docs/permissions.md, "Cutting a person off"; rolld's `ssh_keys` hook): a stolen
    /// laptop's key signs nobody in any more. `by` and the count go in their security log. How
    /// many; a second call removes none.
    pub fn ssh_keys_cut_off(&self, user: &str, by: &str) -> Result<usize> {
        let n = self.db.write(|c| {
            c.execute("DELETE FROM ssh_key_challenges WHERE user_id = ?", [user])?;
            c.execute("DELETE FROM ssh_keys WHERE user_id = ?", [user])
        })?;
        if n > 0 {
            self.record(crate::audit::AccountEvent {
                actor: by.to_string(),
                action: "ssh_key.removed".into(),
                method: "-".into(),
                target: Some(user.to_string()),
                ok: true,
                status: 200,
                ip: None,
                user_agent: None,
                detail: serde_json::json!({ "count": n, "why": "an admin cut this person off" }),
            });
        }
        Ok(n)
    }

    /// Unverified keys stop signing in at `ms` instead of [`UNVERIFIED_UNTIL_MS`] (tests).
    pub fn set_ssh_unverified_until(&self, ms: i64) {
        self.ssh_unverified_until.store(ms, std::sync::atomic::Ordering::Relaxed);
    }

    /// The person whose key has `fingerprint`, if they can sign in now (and the key is verified,
    /// or it's before [`UNVERIFIED_UNTIL_MS`]); `used`: it's being used (noted at most every five
    /// minutes).
    pub fn ssh_key_person(&self, fingerprint: &str, used: bool) -> Result<Option<String>> {
        let Some((user, last, verified)) = self.db.read(|c| {
            c.query_row("SELECT user_id, last_used_at, verified FROM ssh_keys WHERE fingerprint = ?", [fingerprint], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, Option<bool>>(2)?.unwrap_or(false)))).optional()
        })?
        else {
            return Ok(None);
        };
        let now = self.db.now_ms()?;
        if !verified && now >= self.ssh_unverified_until.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(None);
        }
        if self.person(&user)?.is_none() {
            return Ok(None);
        }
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
        // A security key's, as `ssh-keygen -lf` prints it; a certificate is refused.
        let sk = "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAINSoElFleH+nN83FoLqqepJjN+y7Gs5lrn7qXjBqQZyuAAAABHNzaDo= user@example.com";
        assert_eq!(parse(sk).unwrap().2, "SHA256:6gcI7q24Uf/4jZEyRdzDIZ2x5pW2AxPAQt/lgHoHae0");
        assert!(parse("ssh-ed25519-cert-v01@openssh.com AAAAIHNzaC1lZDI1NTE5LWNlcnQtdjAxQG9wZW5zc2guY29t").is_err());
        assert!(parse("-----BEGIN OPENSSH PRIVATE KEY-----").unwrap_err().contains("private key"));
        // The blob names another type than the line does.
        assert!(parse("ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl").is_err());
    }
}
