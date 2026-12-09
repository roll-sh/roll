//! The schema (docs/packages/README.md, "Data model"): `packages.db` on a node alone, the system
//! database's `packages` schema in a fleet. SQLite's dialect.

pub const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS packages (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    name TEXT NOT NULL,
    visibility TEXT NOT NULL DEFAULT 'private',
    follows_repo INTEGER NOT NULL DEFAULT 0,
    repo_id TEXT,
    linked_by TEXT,
    linked_at INTEGER,
    description TEXT,
    untagged_days INTEGER,
    kind TEXT NOT NULL DEFAULT 'container',
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    published_at INTEGER,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER,
    deleted_by TEXT,
    UNIQUE (owner_id, name)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS packages_repo ON packages (repo_id);
CREATE INDEX IF NOT EXISTS packages_deleted ON packages (deleted_at);

CREATE TABLE IF NOT EXISTS blobs (
    digest TEXT PRIMARY KEY,
    object_key TEXT NOT NULL UNIQUE,
    size INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    unreferenced_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS blobs_unreferenced ON blobs (unreferenced_at);

CREATE TABLE IF NOT EXISTS package_blobs (
    package_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    linked_at INTEGER NOT NULL,
    PRIMARY KEY (package_id, digest)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS package_blobs_digest ON package_blobs (digest);

CREATE TABLE IF NOT EXISTS manifests (
    package_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    media_type TEXT NOT NULL,
    artifact_type TEXT,
    kind TEXT NOT NULL,
    subject TEXT,
    size INTEGER NOT NULL,
    total_size INTEGER NOT NULL,
    platforms TEXT NOT NULL DEFAULT '[]',
    annotations TEXT NOT NULL DEFAULT '{}',
    pushed_at INTEGER NOT NULL,
    pushed_by TEXT NOT NULL,
    pulls INTEGER NOT NULL DEFAULT 0,
    last_pulled_at INTEGER,
    PRIMARY KEY (package_id, digest)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS manifests_subject ON manifests (package_id, subject);
CREATE INDEX IF NOT EXISTS manifests_pushed ON manifests (package_id, pushed_at);

CREATE TABLE IF NOT EXISTS manifest_refs (
    package_id TEXT NOT NULL,
    manifest TEXT NOT NULL,
    child TEXT NOT NULL,
    role TEXT NOT NULL,
    PRIMARY KEY (package_id, manifest, child)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS manifest_refs_child ON manifest_refs (package_id, child);

CREATE TABLE IF NOT EXISTS tags (
    package_id TEXT NOT NULL,
    tag TEXT NOT NULL,
    digest TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    updated_by TEXT NOT NULL,
    PRIMARY KEY (package_id, tag)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS tags_digest ON tags (package_id, digest);

CREATE TABLE IF NOT EXISTS uploads (
    id TEXT PRIMARY KEY,
    package_id TEXT NOT NULL,
    principal TEXT NOT NULL,
    capability_hash TEXT,
    "offset" INTEGER NOT NULL DEFAULT 0,
    parts INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS uploads_package ON uploads (package_id);
CREATE INDEX IF NOT EXISTS uploads_updated ON uploads (updated_at);

CREATE TABLE IF NOT EXISTS upload_parts (
    upload_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    object_key TEXT NOT NULL UNIQUE,
    start INTEGER NOT NULL,
    size INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    PRIMARY KEY (upload_id, seq)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS tokens (
    hash TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    principal TEXT NOT NULL,
    access TEXT NOT NULL,
    target TEXT,
    internal INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS tokens_expires ON tokens (expires_at);

CREATE TABLE IF NOT EXISTS pulls_daily (
    package_id TEXT NOT NULL,
    day TEXT NOT NULL,
    pulls INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    PRIMARY KEY (package_id, day)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS egress_hourly (
    owner_id TEXT NOT NULL,
    hour INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    internal_bytes INTEGER NOT NULL,
    PRIMARY KEY (owner_id, hour)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS stored_hourly (
    owner_id TEXT NOT NULL,
    hour INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    PRIMARY KEY (owner_id, hour)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS metered_days (
    owner_id TEXT NOT NULL,
    day TEXT NOT NULL,
    PRIMARY KEY (owner_id, day)
) WITHOUT ROWID;
"#;
