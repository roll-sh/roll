//! Rows and the statements more than one module needs. Every read-then-write is one `db.write`
//! closure that only touches the database (code-sql may re-run it); objects are deleted after it
//! returns.

use code_sql::{Conn, OptionalExtension, Row, params};

#[derive(Clone, Debug, PartialEq)]
pub struct PackageRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub visibility: String,
    pub follows_repo: bool,
    pub repo_id: Option<String>,
    pub linked_by: Option<String>,
    pub linked_at: Option<i64>,
    pub description: Option<String>,
    pub untagged_days: Option<i64>,
    pub kind: String,
    pub created_at: i64,
    pub created_by: String,
    pub published_at: Option<i64>,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
    pub deleted_by: Option<String>,
}

pub(crate) const PKG_COLS: &str = "id, owner_id, name, visibility, follows_repo, repo_id, linked_by, linked_at, description, untagged_days, kind, created_at, created_by, published_at, updated_at, deleted_at, deleted_by";

pub(crate) fn pkg_row(r: &Row<'_>) -> code_sql::Result<PackageRow> {
    Ok(PackageRow {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        name: r.get(2)?,
        visibility: r.get(3)?,
        follows_repo: r.get::<_, i64>(4)? != 0,
        repo_id: r.get(5)?,
        linked_by: r.get(6)?,
        linked_at: r.get(7)?,
        description: r.get(8)?,
        untagged_days: r.get(9)?,
        kind: r.get(10)?,
        created_at: r.get(11)?,
        created_by: r.get(12)?,
        published_at: r.get(13)?,
        updated_at: r.get(14)?,
        deleted_at: r.get(15)?,
        deleted_by: r.get(16)?,
    })
}

pub(crate) fn package(c: &Conn<'_>, owner_id: &str, name: &str) -> code_sql::Result<Option<PackageRow>> {
    c.query_row(&format!("SELECT {PKG_COLS} FROM packages WHERE owner_id = ? AND name = ?"), [owner_id, name], pkg_row).optional()
}

pub(crate) fn package_by_id(c: &Conn<'_>, id: &str) -> code_sql::Result<Option<PackageRow>> {
    c.query_row(&format!("SELECT {PKG_COLS} FROM packages WHERE id = ?"), [id], pkg_row).optional()
}

/// The package, made (unpublished) when it doesn't exist: a push's first request.
pub(crate) fn ensure_package(c: &Conn<'_>, owner_id: &str, name: &str, by: &str, now: i64) -> code_sql::Result<PackageRow> {
    if let Some(p) = package(c, owner_id, name)? {
        return Ok(p);
    }
    let id = crate::new_id("pkg_", 12);
    c.execute("INSERT INTO packages (id, owner_id, name, created_at, created_by, updated_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (owner_id, name) DO NOTHING", params![id, owner_id, name, now, by, now])?;
    package(c, owner_id, name)?.ok_or(code_sql::Error::NoRows)
}

/// Link a blob to a package and revive it (invariant 3: the insert clears `unreferenced_at` and
/// needs one row changed). `false`: the blob is gone (deleted in between).
pub(crate) fn link(c: &Conn<'_>, package_id: &str, digest: &str, now: i64) -> code_sql::Result<bool> {
    let revived = c.execute("UPDATE blobs SET unreferenced_at = NULL WHERE digest = ?", [digest])?;
    if revived != 1 {
        return Ok(false);
    }
    c.execute("INSERT INTO package_blobs (package_id, digest, linked_at) VALUES (?, ?, ?) ON CONFLICT (package_id, digest) DO UPDATE SET linked_at = excluded.linked_at", params![package_id, digest, now])?;
    Ok(true)
}

/// A blob's object key and size, when `package_id` links it.
pub(crate) fn linked_blob(c: &Conn<'_>, package_id: &str, digest: &str) -> code_sql::Result<Option<(String, i64)>> {
    c.query_row("SELECT b.object_key, b.size FROM package_blobs l JOIN blobs b ON b.digest = l.digest WHERE l.package_id = ? AND l.digest = ?", [package_id, digest], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
}

/// Mark blobs no package links any more as unreferenced now (they wait out the quarantine).
pub(crate) fn mark_unreferenced(c: &Conn<'_>, digests: &[String], now: i64) -> code_sql::Result<()> {
    for d in digests {
        c.execute("UPDATE blobs SET unreferenced_at = ? WHERE digest = ? AND unreferenced_at IS NULL AND NOT EXISTS (SELECT 1 FROM package_blobs WHERE digest = ?)", params![now, d, d])?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct ManifestRow {
    pub digest: String,
    pub media_type: String,
    pub artifact_type: Option<String>,
    pub kind: String,
    pub subject: Option<String>,
    pub size: i64,
    pub total_size: i64,
    pub platforms: String,
    pub annotations: String,
    pub pushed_at: i64,
    pub pushed_by: String,
    pub pulls: i64,
    pub last_pulled_at: Option<i64>,
}

pub(crate) const MAN_COLS: &str = "digest, media_type, artifact_type, kind, subject, size, total_size, platforms, annotations, pushed_at, pushed_by, pulls, last_pulled_at";

pub(crate) fn man_row(r: &Row<'_>) -> code_sql::Result<ManifestRow> {
    Ok(ManifestRow {
        digest: r.get(0)?,
        media_type: r.get(1)?,
        artifact_type: r.get(2)?,
        kind: r.get(3)?,
        subject: r.get(4)?,
        size: r.get(5)?,
        total_size: r.get(6)?,
        platforms: r.get(7)?,
        annotations: r.get(8)?,
        pushed_at: r.get(9)?,
        pushed_by: r.get(10)?,
        pulls: r.get(11)?,
        last_pulled_at: r.get(12)?,
    })
}

pub(crate) fn manifest(c: &Conn<'_>, package_id: &str, digest: &str) -> code_sql::Result<Option<ManifestRow>> {
    c.query_row(&format!("SELECT {MAN_COLS} FROM manifests WHERE package_id = ? AND digest = ?"), [package_id, digest], man_row).optional()
}

pub(crate) fn tag_digest(c: &Conn<'_>, package_id: &str, tag: &str) -> code_sql::Result<Option<String>> {
    c.query_row("SELECT digest FROM tags WHERE package_id = ? AND tag = ?", [package_id, tag], |r| r.get(0)).optional()
}

/// Delete manifests (rows, refs and tags on them) of a package; their own links stay for the
/// link sweep.
pub(crate) fn delete_manifests(c: &Conn<'_>, package_id: &str, digests: &[String]) -> code_sql::Result<usize> {
    let mut n = 0;
    for d in digests {
        n += c.execute("DELETE FROM manifests WHERE package_id = ? AND digest = ?", [package_id, d])?;
        c.execute("DELETE FROM manifest_refs WHERE package_id = ? AND manifest = ?", [package_id, d])?;
        c.execute("DELETE FROM tags WHERE package_id = ? AND digest = ?", [package_id, d])?;
    }
    Ok(n)
}

/// Purge a package: its rows; the blobs it linked are marked unreferenced when nothing else links
/// them. Its uploads' part keys are returned (deleted after the write).
pub(crate) fn purge_package(c: &Conn<'_>, package_id: &str, now: i64) -> code_sql::Result<Vec<String>> {
    let digests: Vec<String> = c.query("SELECT digest FROM package_blobs WHERE package_id = ?", [package_id], |r| r.get(0))?;
    let parts: Vec<String> = c.query("SELECT p.object_key FROM upload_parts p JOIN uploads u ON u.id = p.upload_id WHERE u.package_id = ?", [package_id], |r| r.get(0))?;
    c.execute("DELETE FROM upload_parts WHERE upload_id IN (SELECT id FROM uploads WHERE package_id = ?)", [package_id])?;
    for t in ["uploads", "tags", "manifests", "manifest_refs", "package_blobs", "pulls_daily"] {
        c.execute(&format!("DELETE FROM {t} WHERE package_id = ?"), [package_id])?;
    }
    c.execute("DELETE FROM packages WHERE id = ?", [package_id])?;
    mark_unreferenced(c, &digests, now)?;
    Ok(parts)
}
