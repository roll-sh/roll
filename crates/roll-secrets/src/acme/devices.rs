//! A CA's device inventory (`…/cas/{id}/acme/devices`): the permanent identifiers (serial numbers,
//! UDIDs, IMEIs) its admins manage. An account made without an External Account Binding (the CA's
//! `device_attest.no_binding`) orders only a device on it, with a hardware attestation: the
//! inventory stands in for the binding a stock Apple device can't send.
//!
//! - An identifier is matched without regard to case (kept upper-case): every kind of permanent
//!   identifier a vendor attests is letters and digits.
//! - A device works while it's on the inventory, before its end, and while whoever added it can
//!   still administer the project, checked once device-attest-01 proved the identifier (never at
//!   new-order, which takes any well-formed one: ordering can't read the inventory), again at
//!   finalize and in the write that issues.
//! - Removing a device stops its orders at once and revokes the certificates it got through the
//!   inventory that haven't expired (`affiliationChanged`).
//! - A device keeps at most [`DEVICE_CERTS_MAX`] unrevoked certificates through it: a new one
//!   revokes the oldest past that (`superseded`), as EST's renewal does. They count against the
//!   inventory, not the CA's cap on certificates from CSRs (pki.rs `CSR_MAX`).
//! - A device renews only once its newest unrevoked certificate has used half its life, and gets
//!   at most [`DEVICE_ISSUES_PER_DAY`] a day, counted in the database (429 after), as EST caps a
//!   binding's renewals: each one revokes another, which stays on the CA's CRL until it expires, so
//!   a loop (ordering and revoking its own) can't grow the CRL without bound.
//! - Re-adding a device with an earlier end revokes its certificates that end after it
//!   (`cessationOfOperation`), and the write that issues one refuses an end that moved before the
//!   certificate's.

use super::attest::IDENTIFIER_MAX;
use crate::access::{Action, Caller, Scope};
use crate::{Error, Result, Secrets, audit, pki};
use code_sql::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Devices added or removed in one call, and kept on one CA.
pub const DEVICES_PER_CALL: usize = 10_000;
pub const DEVICES_MAX: i64 = 100_000;
/// The most unrevoked certificates one device holds through the inventory: the one it renews and
/// its renewal, while the device moves to the new one.
pub const DEVICE_CERTS_MAX: usize = 2;
/// The most certificates one device gets through the inventory in a day.
pub const DEVICE_ISSUES_PER_DAY: i64 = 5;
const DAY_MS: i64 = 24 * 60 * 60_000;
/// The most of a list read at once (100 by default).
const PAGE_MAX: usize = 1_000;
/// Identifiers an audit row names; the rest are counted.
const AUDIT_NAMES: usize = 20;
/// The largest request adding devices (axum's default is 2 MiB; 10,000 devices with labels are
/// under 2 MiB, with room for JSON's spacing).
pub(crate) const BODY_MAX: usize = 4 << 20;

#[derive(Debug, Serialize)]
pub struct Device {
    pub identifier: String,
    pub label: String,
    pub expires_at: Option<i64>,
    pub added_at: i64,
    pub added_by: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewDevice {
    pub identifier: String,
    #[serde(default)]
    pub label: Option<String>,
    /// When it leaves the inventory by itself (ms); none: until it's removed.
    #[serde(default)]
    pub expires_at: Option<i64>,
}

/// `POST …/acme/devices`: added, or their label and end replaced if they're on it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddDevices {
    pub devices: Vec<NewDevice>,
}

#[derive(Debug, Serialize)]
pub struct DevicesAdded {
    pub added: usize,
    pub updated: usize,
    /// Certificates revoked because a device's new end comes before theirs.
    pub revoked: usize,
    /// Devices on the inventory now.
    pub total: i64,
}

/// `POST …/acme/devices/remove`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveDevices {
    pub identifiers: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct DevicesRemoved {
    pub removed: usize,
    /// Their certificates revoked (unexpired, got through the inventory).
    pub revoked: usize,
    pub total: i64,
}

/// `GET …/acme/devices?after=&limit=&prefix=`: in identifier order.
#[derive(Debug, Default, Deserialize)]
pub struct DeviceQuery {
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub prefix: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DevicePage {
    pub devices: Vec<Device>,
    /// The `after` for the next page; none on the last.
    pub next: Option<String>,
    pub total: i64,
}

/// A permanent identifier as the inventory keeps it: trimmed, printable, upper-case.
pub(super) fn device_key(raw: &str) -> std::result::Result<String, String> {
    let v = raw.trim();
    if v.is_empty() || v.chars().count() > IDENTIFIER_MAX || v.chars().any(|c| c.is_control() || c.is_whitespace() || c == '/') {
        let shown: String = v.chars().take(IDENTIFIER_MAX).filter(|c| !c.is_control()).collect();
        return Err(format!("{shown:?} isn't a device's identifier: 1–{IDENTIFIER_MAX} printable characters, no spaces or /"));
    }
    Ok(v.to_ascii_uppercase())
}

/// Up to [`AUDIT_NAMES`] identifiers, and how many more.
fn named(list: &[String]) -> String {
    let shown = list.iter().take(AUDIT_NAMES).cloned().collect::<Vec<_>>().join(", ");
    match list.len().saturating_sub(AUDIT_NAMES) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

impl Secrets {
    /// The CA's name, after the admin check.
    fn devices_ca(&self, project: &str, ca: &str, caller: &Caller) -> Result<String> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        Ok(self.ca_of(Some(project), ca)?.1)
    }

    /// Add devices to a CA's inventory, or replace the label and end of those on it (admin,
    /// audited). A device on it gets certificates until its end, so one that's new or gets longer
    /// asks a session for a recent proof; a label and an earlier end don't.
    pub fn add_acme_devices(&self, project: &str, ca: &str, add: AddDevices, caller: &Caller) -> Result<DevicesAdded> {
        let ca_name = self.devices_ca(project, ca, caller)?;
        if add.devices.is_empty() || add.devices.len() > DEVICES_PER_CALL {
            return Err(Error::BadRequest(format!("add 1–{DEVICES_PER_CALL} devices a call")));
        }
        let now = self.db.now_ms()?;
        // One row an identifier: a later line wins.
        let mut rows: std::collections::BTreeMap<String, (String, Option<i64>)> = Default::default();
        for d in add.devices {
            let id = device_key(&d.identifier).map_err(Error::BadRequest)?;
            let label = d.label.unwrap_or_default().trim().to_string();
            if label.chars().count() > 64 || label.chars().any(char::is_control) {
                return Err(Error::BadRequest(format!("{id}'s label is 64 characters at most")));
            }
            if d.expires_at.is_some_and(|t| t <= now) {
                return Err(Error::BadRequest(format!("{id}'s end has passed: leave expires_at out for a device that stays until it's removed")));
            }
            rows.insert(id, (label, d.expires_at));
        }
        let ids: Vec<String> = rows.keys().cloned().collect();
        let by = caller.did().to_string();
        let reason = pki::CaRevokeReason::CessationOfOperation.code();
        let out = self.db.write(|c| {
            let count = |c: &code_sql::Conn<'_>| c.query_row("SELECT COUNT(*) FROM acme_devices WHERE ca_id = ?", [ca], |r| r.get::<_, i64>(0));
            let before = count(c)?;
            if let Err(refused) = caller.need_fresh_at("letting a device get certificates", "in this project") {
                for (id, (_, end)) in &rows {
                    let was: Option<Option<i64>> = c.query_row("SELECT expires_at FROM acme_devices WHERE ca_id = ? AND identifier = ?", params![ca, id], |r| r.get(0)).optional()?;
                    if was.is_none_or(|was| was.is_some_and(|was| end.is_none_or(|end| end > was))) {
                        return Err(refused);
                    }
                }
            }
            let mut serials = vec![];
            for (id, (label, expires_at)) in &rows {
                c.execute(
                    "INSERT INTO acme_devices (ca_id, identifier, label, expires_at, added_at, added_by) VALUES (?, ?, ?, ?, ?, ?)
                     ON CONFLICT (ca_id, identifier) DO UPDATE SET label = excluded.label, expires_at = excluded.expires_at, added_at = excluded.added_at, added_by = excluded.added_by",
                    params![ca, id, label, expires_at, now, by],
                )?;
                // An earlier end ends what it got through the inventory that would outlive it.
                if let Some(end) = expires_at {
                    let outliving = c.query("SELECT serial FROM acme_certs WHERE ca_id = ? AND device = ? AND not_after > ?", params![ca, id, end], |r| r.get::<_, String>(0))?;
                    for serial in outliving {
                        if c.execute("UPDATE ca_certs SET revoked_at = ?, revoked_by = ?, reason = ? WHERE ca_id = ? AND serial = ? AND revoked_at IS NULL", params![now, by, reason, ca, serial])? == 1 {
                            serials.push(serial);
                        }
                    }
                }
            }
            let total = count(c)?;
            if total > DEVICES_MAX {
                return Err(Error::Conflict("limit", format!("{ca_name}'s inventory holds {DEVICES_MAX} devices: this would make it {total}; remove some first")));
            }
            let added = (total - before) as usize;
            let updated = rows.len() - added;
            let revoked = if serials.is_empty() { String::new() } else { format!("; revoked {} ending after their device's new end ({})", plural(serials.len(), "certificate"), named(&serials)) };
            let what = format!("{ca_name}: {} on ACME's device inventory ({} new, {updated} replaced): {}{revoked}", plural(rows.len(), "device"), added, named(&ids));
            audit::record(c, self.keys()?, project, caller, "ca.acme.devices.add", None, None, &[], &what, now)?;
            Ok(DevicesAdded { added, updated, revoked: serials.len(), total })
        })?;
        if out.revoked > 0 {
            self.crls.lock().expect("crls").revoked(ca);
        }
        Ok(out)
    }

    /// A page of a CA's inventory (admin).
    pub fn acme_devices(&self, project: &str, ca: &str, q: DeviceQuery, caller: &Caller) -> Result<DevicePage> {
        self.devices_ca(project, ca, caller)?;
        let limit = q.limit.unwrap_or(100).clamp(1, PAGE_MAX);
        let after = q.after.unwrap_or_default();
        let prefix = q.prefix.map(|p| p.trim().to_ascii_uppercase()).unwrap_or_default();
        if prefix.chars().count() > IDENTIFIER_MAX || after.chars().count() > IDENTIFIER_MAX {
            return Err(Error::BadRequest(format!("a device's identifier is {IDENTIFIER_MAX} characters at most")));
        }
        // LIKE's wildcards in the prefix are only themselves.
        let like = format!("{}%", prefix.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let (mut devices, total) = self.db.read(|c| {
            let page = c.query(
                "SELECT identifier, label, expires_at, added_at, added_by FROM acme_devices
                 WHERE ca_id = ? AND identifier > ? AND identifier LIKE ? ESCAPE '\\' ORDER BY identifier LIMIT ?",
                params![ca, after, like, limit as i64 + 1],
                |r| Ok(Device { identifier: r.get(0)?, label: r.get(1)?, expires_at: r.get(2)?, added_at: r.get(3)?, added_by: r.get(4)? }),
            )?;
            let total: i64 = c.query_row("SELECT COUNT(*) FROM acme_devices WHERE ca_id = ?", [ca], |r| r.get(0))?;
            Ok::<_, Error>((page, total))
        })?;
        let next = (devices.len() > limit).then(|| {
            devices.truncate(limit);
            devices.last().map(|d| d.identifier.clone()).unwrap_or_default()
        });
        Ok(DevicePage { devices, next, total })
    }

    /// Take devices off a CA's inventory (admin, audited): their orders stop at once, and the
    /// certificates they got through it that haven't expired are revoked.
    pub fn remove_acme_devices(&self, project: &str, ca: &str, rm: RemoveDevices, caller: &Caller) -> Result<DevicesRemoved> {
        let ca_name = self.devices_ca(project, ca, caller)?;
        if rm.identifiers.is_empty() || rm.identifiers.len() > DEVICES_PER_CALL {
            return Err(Error::BadRequest(format!("remove 1–{DEVICES_PER_CALL} devices a call")));
        }
        let mut ids = rm.identifiers.iter().map(|i| device_key(i)).collect::<std::result::Result<Vec<_>, _>>().map_err(Error::BadRequest)?;
        ids.sort();
        ids.dedup();
        let now = self.db.now_ms()?;
        let by = caller.did().to_string();
        let reason = pki::CaRevokeReason::AffiliationChanged.code();
        let out = self.db.write(|c| {
            let (mut removed, mut serials) = (vec![], vec![]);
            for id in &ids {
                if c.execute("DELETE FROM acme_devices WHERE ca_id = ? AND identifier = ?", [ca, id.as_str()])? == 0 {
                    continue;
                }
                removed.push(id.clone());
                let live = c.query("SELECT serial FROM acme_certs WHERE ca_id = ? AND device = ? AND not_after >= ?", params![ca, id, now], |r| r.get::<_, String>(0))?;
                for serial in live {
                    if c.execute("UPDATE ca_certs SET revoked_at = ?, revoked_by = ?, reason = ? WHERE ca_id = ? AND serial = ? AND revoked_at IS NULL", params![now, by, reason, ca, serial])? == 1 {
                        serials.push(serial);
                    }
                }
            }
            let total: i64 = c.query_row("SELECT COUNT(*) FROM acme_devices WHERE ca_id = ?", [ca], |r| r.get(0))?;
            if !removed.is_empty() {
                let revoked = if serials.is_empty() { String::new() } else { format!("; revoked {} ({})", plural(serials.len(), "certificate"), named(&serials)) };
                let what = format!("{ca_name}: took {} off ACME's device inventory: {}{revoked}", plural(removed.len(), "device"), named(&removed));
                audit::record(c, self.keys()?, project, caller, "ca.acme.devices.remove", None, None, &[], &what, now)?;
            }
            Ok::<_, Error>(DevicesRemoved { removed: removed.len(), revoked: serials.len(), total })
        })?;
        if out.revoked > 0 {
            self.crls.lock().expect("crls").revoked(ca);
        }
        Ok(out)
    }

    /// Whether `identifier` may be ordered by an account without a binding: on the CA's
    /// inventory, before its end, added by someone who still administers the project. `Ok(Ok(end))`:
    /// it may, until its place on the inventory ends (`None`: until it's removed). `Ok(Err(why))`:
    /// it may not, and why, for the audit log only: the account hears [`NOT_TAKEN`] whatever the
    /// reason, so asking can't tell which devices are on it.
    pub(super) fn inventoried(&self, project: &str, ca: &str, ca_name: &str, identifier: &str) -> Result<std::result::Result<Option<i64>, String>> {
        let Ok(key) = device_key(identifier) else { return Ok(Err(format!("{identifier} isn't a device's identifier"))) };
        let row: Option<(String, Option<i64>)> = self.db.read(|c| c.query_row("SELECT added_by, expires_at FROM acme_devices WHERE ca_id = ? AND identifier = ?", [ca, key.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
        let Some((added_by, expires_at)) = row else {
            return Ok(Err(format!("{key} isn't on {ca_name}'s device inventory")));
        };
        if expires_at.is_some_and(|t| t <= code_sql::now_ms()) {
            return Ok(Err(format!("{key}'s place on {ca_name}'s device inventory has ended")));
        }
        if !self.maker_reaches(&added_by, &[(Action::Admin, Scope::whole(project))])? {
            return Ok(Err(format!("whoever added {key} to {ca_name}'s device inventory ({added_by}) can no longer reach its project")));
        }
        Ok(Ok(expires_at))
    }
}

/// What an account without a binding hears for a device the inventory doesn't take, whatever the
/// reason (not on it, its place ended, whoever added it gone): the same answer for every one.
pub(super) const NOT_TAKEN: &str = "this CA doesn't issue to that device for an account without an external account binding: an admin of its project adds the device to its inventory (roll secrets cas devices add)";

/// In the write that issues `serial` to `device` (its [`device_key`]) through the inventory: revoke
/// the device's other unexpired, unrevoked certificates through it past the newest
/// [`DEVICE_CERTS_MAX`] `- 1`, oldest first, as `superseded`. Answers their serials.
pub(super) fn supersede(c: &code_sql::Conn<'_>, ca: &str, device: &str, serial: &str, now: i64, by: &str) -> Result<Vec<String>> {
    let others: Vec<String> = c.query(
        "SELECT a.serial FROM acme_certs a JOIN ca_certs k ON k.ca_id = a.ca_id AND k.serial = a.serial
         WHERE a.ca_id = ? AND a.device = ? AND a.serial <> ? AND a.not_after >= ? AND k.revoked_at IS NULL ORDER BY k.issued_at DESC, a.serial",
        params![ca, device, serial, now],
        |r| r.get(0),
    )?;
    let mut revoked = vec![];
    for old in others.into_iter().skip(DEVICE_CERTS_MAX - 1) {
        if c.execute("UPDATE ca_certs SET revoked_at = ?, revoked_by = ?, reason = ? WHERE ca_id = ? AND serial = ? AND revoked_at IS NULL", params![now, by, pki::CaRevokeReason::Superseded.code(), ca, old])? == 1 {
            revoked.push(old);
        }
    }
    Ok(revoked)
}

/// Whether `identifier` is on the inventory, inside the write that issues its certificate ending at
/// `not_after`: its place there (read again, an admin may have moved it) lasts as long.
pub(super) fn still_inventoried(c: &code_sql::Conn<'_>, ca: &str, identifier: &str, not_after: i64) -> Result<bool> {
    let key = device_key(identifier).map_err(Error::BadRequest)?;
    Ok(c.query_row("SELECT COUNT(*) FROM acme_devices WHERE ca_id = ? AND identifier = ? AND (expires_at IS NULL OR expires_at >= ?)", params![ca, key, not_after], |r| r.get::<_, i64>(0))? > 0)
}

/// Whether `device` (its [`device_key`]) may get another certificate through the inventory now: no
/// more than [`DEVICE_ISSUES_PER_DAY`] a day, and only once its newest unrevoked one has used half
/// its life. Read before signing and again in the write that issues. When it may not: why, and
/// when it may (milliseconds), for the answer's `Retry-After`.
pub(super) fn due(c: &code_sql::Conn<'_>, ca: &str, device: &str, now: i64) -> Result<Option<(String, i64)>> {
    let (day, oldest): (i64, Option<i64>) = c.query_row(
        "SELECT COUNT(*), MIN(k.issued_at) FROM acme_certs a JOIN ca_certs k ON k.ca_id = a.ca_id AND k.serial = a.serial WHERE a.ca_id = ? AND a.device = ? AND k.issued_at > ?",
        params![ca, device, now - DAY_MS],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if day >= DEVICE_ISSUES_PER_DAY {
        let at = oldest.unwrap_or(now) + DAY_MS;
        return Ok(Some((format!("{device} got {DEVICE_ISSUES_PER_DAY} certificates through the device inventory in the last day: that's the most; try again from {}", super::rfc3339(at)), at)));
    }
    let newest: Option<(String, i64, i64)> = c
        .query_row(
            "SELECT a.serial, k.issued_at, a.not_after FROM acme_certs a JOIN ca_certs k ON k.ca_id = a.ca_id AND k.serial = a.serial
             WHERE a.ca_id = ? AND a.device = ? AND a.not_after > ? AND k.revoked_at IS NULL ORDER BY k.issued_at DESC, a.serial LIMIT 1",
            params![ca, device, now],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((serial, issued_at, not_after)) = newest {
        let half = issued_at + (not_after - issued_at) / 2;
        if now < half {
            return Ok(Some((format!("{device}'s certificate {serial} has more than half its life left: renew it from {}", super::rfc3339(half)), half)));
        }
    }
    Ok(None)
}

