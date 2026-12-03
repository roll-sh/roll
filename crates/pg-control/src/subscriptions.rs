//! A logical-replication subscription on a project's database to a publication somewhere else:
//! roll apps' `data copy --follow` (docs/apps/README.md, "Moving a database's data in"). Only the
//! SQL is here; it runs as the project's superuser through [`crate::Control::query`] with
//! [`crate::SqlAs::Internal`], and each statement starts with [`crate::roles::NO_TRIGGERS`].
//!
//! - **Its owner** is the project's superuser `roll`, never the app's role: a subscription is
//!   altered and dropped by its owner only, and its `CONNECTION` (the source's password) is in
//!   `pg_subscription.subconninfo`, a column no role but a superuser may read (16, 17 and 18
//!   alike). Who changes the database's data (the owner role, a writer) can't read it or point
//!   it somewhere else.
//! - **It applies as each table's owner** (`run_as_owner = false`, which 16 brought): a trigger
//!   the table's owner set `ENABLE ALWAYS` or `ENABLE REPLICA` runs as that owner, never as the
//!   superuser that owns the subscription. Before 16 apply ran as the subscription's owner, so
//!   [`create_sql`] is for 16 on.
//! - **Only into 18 or later, and only the app's own tables.** `CREATE SUBSCRIPTION` registers
//!   whatever the source publishes that the target has a table of that name for
//!   (`pg_subscription_rel`), and applying as the table's owner makes a catalog's owner the
//!   bootstrap superuser: on 16 and 17 a source that publishes a table it calls
//!   `pg_catalog.pg_authid` writes the target's real one (18 refuses a catalog at create time).
//!   So the caller refuses a target before 18, makes the subscription disabled
//!   ([`create_sql`]), refuses and drops it if any table it took is a system one or isn't owned
//!   by a role that owns the app's objects ([`refused_sql`]), and only then enables it
//!   ([`enable_sql`]). roll never runs `ALTER SUBSCRIPTION … REFRESH PUBLICATION`, which would
//!   take tables the check never saw: keep it that way.
//! - **What names its password stays out of the server's records**: the session that makes it
//!   reports no statement in `pg_stat_activity` (`track_activities`, which any read-only grant's
//!   `pg_read_all_stats` reads), logs none, an error's included (`log_statement`,
//!   `log_min_error_statement`, `log_min_duration_statement`), and `pg_stat_statements` keeps no
//!   utility statement of it. Those are [`QUIET`], sent as a batch of its own before
//!   [`create_sql`] on the same session (`Control::query_internal_after`): a simple query is
//!   reported and logged whole before a `SET` in it runs.
//! - **It takes the slot the copy made** (`create_slot = false`) and copies no rows
//!   (`copy_data = false`): the rows are the dump's, taken at the slot's exported snapshot, so
//!   the stream starts where the dump ended.

use crate::roles::NO_TRIGGERS;

/// A name a subscription, a slot and a publication all take unquoted: lowercase letters, digits
/// and `_`, not starting with a digit or `pg_`, at most 63 bytes.
pub fn plain_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty() && b.len() <= 63 && !b[0].is_ascii_digit() && !name.starts_with("pg_") && b.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// libpq's keywords a subscription's connection takes: where the source is, who to be, and how
/// to talk to it, and how long to wait for it to answer (`connect_timeout`). Nothing that names a
/// file on the server's disk (`sslrootcert` only as `system`, the server's own roots), nor
/// another server (`service`).
const KEYWORDS: [&str; 12] = ["host", "hostaddr", "port", "user", "password", "dbname", "sslmode", "channel_binding", "options", "sslrootcert", "application_name", "connect_timeout"];

/// Why a source asking for `sslmode=disable` isn't followed.
pub const IN_THE_CLEAR: &str = "the source's data and password would cross the internet in the clear";

/// The `sslmode` a subscription dials its source with, from the one the source's URL gave
/// (empty, or `prefer`, libpq's default, when it gave none): always TLS. `allow` and `prefer`
/// would fall back to plain text, so they're `require`; `disable` is refused ([`IN_THE_CLEAR`]);
/// `require`, `verify-ca` and `verify-full` are kept. `require` stops an eavesdropper but not an
/// active man in the middle, unless the source does SCRAM channel binding (`channel_binding`,
/// libpq's default `prefer`, left as the URL gave it) or the URL asks for `verify-full`. That
/// isn't the default because `sslrootcert` can only be `system` here, so a source on a private CA
/// (RDS, Supabase, Heroku) couldn't be followed at all.
pub fn sslmode(given: &str) -> Result<&'static str, String> {
    match given {
        "" | "allow" | "prefer" | "require" => Ok("require"),
        "verify-ca" => Ok("verify-ca"),
        "verify-full" => Ok("verify-full"),
        "disable" => Err(IN_THE_CLEAR.into()),
        _ => Err("the source's sslmode is one of disable, allow, prefer, require, verify-ca and verify-full".into()),
    }
}

/// A libpq connection string from `parts` (keyword, value), each value quoted (`'…'`, with `\`
/// and `'` escaped), so none can add a keyword of its own. A keyword outside [`KEYWORDS`], a
/// `sslrootcert` that isn't `system`, an `sslmode` that isn't TLS ([`sslmode`]'s), or a value
/// holding NUL is refused, naming the keyword only.
pub fn conninfo(parts: &[(&str, &str)]) -> Result<String, String> {
    let mut out = Vec::new();
    for (k, v) in parts {
        if !KEYWORDS.contains(k) {
            return Err(format!("a subscription's connection doesn't take {k}"));
        }
        if *k == "sslrootcert" && *v != "system" {
            return Err("a subscription's sslrootcert is system (the server's own roots)".into());
        }
        if *k == "sslmode" && !matches!(*v, "require" | "verify-ca" | "verify-full") {
            return Err("a subscription's sslmode is require, verify-ca or verify-full".into());
        }
        if v.contains('\0') {
            return Err(format!("the source's {k} holds NUL"));
        }
        out.push(format!("{k}='{}'", v.replace('\\', "\\\\").replace('\'', "\\'")));
    }
    Ok(out.join(" "))
}

/// A SQL string literal of `v` that reads the same whatever `standard_conforming_strings` is:
/// its UTF-8 bytes as hex, decoded by the server.
fn literal(v: &str) -> String {
    format!("pg_catalog.convert_from(pg_catalog.decode('{}', 'hex'), 'UTF8')", hex(v.as_bytes()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// What runs on the session before [`create_sql`], as a batch of its own: `pg_stat_activity`
/// doesn't show the statement that names the source's password, no line of the server's log
/// holds it, an error's neither, `pg_stat_statements` keeps none of it, and a source that never
/// answers can't hold the session past a minute.
pub const QUIET: &str = "SET track_activities = off; SET log_statement = 'none'; SET log_min_error_statement = 'panic'; SET log_min_duration_statement = -1; SET pg_stat_statements.track_utility = off; SET statement_timeout = '60s';";

/// The subscription `name` to `publication`, connecting with `conninfo` ([`conninfo`]), on the
/// slot of the same name the copy made, from where that slot's snapshot left off, disabled until
/// [`refused_sql`] finds nothing and [`enable_sql`] runs. `name` and `publication` are
/// [`plain_name`]s (checked here too). For 18 on (see the module).
pub fn create_sql(name: &str, publication: &str, conninfo: &str) -> Result<String, String> {
    if !plain_name(name) || !plain_name(publication) {
        return Err("a subscription's and a publication's names are lowercase letters, digits and _".into());
    }
    // `CONNECTION` takes a string constant only. An escape string (`E'…'`, `\` and `'` escaped)
    // reads the same whatever `standard_conforming_strings` is, which the database's owner may
    // set for the database, and which a `SET` in this string would come too late for (the whole
    // string is parsed before any of it runs).
    let connection = conninfo.replace('\\', "\\\\").replace('\'', "''");
    Ok(format!(
        "{NO_TRIGGERS} \
         CREATE SUBSCRIPTION {name} CONNECTION E'{connection}' PUBLICATION {publication} \
         WITH (copy_data = false, create_slot = false, slot_name = '{name}', enabled = false, run_as_owner = false)"
    ))
}

/// Up to four of the tables the subscription `name` took (`pg_subscription_rel`) that it must
/// never write, none when it may write them all: a system table (a system schema's, or one
/// `initdb` made), or one whose owner is a superuser, or any role but `roll_owner` and those that
/// own the app's objects ([`crate::roles::OWNERS_SQL`], which leaves superusers and roles that
/// may make roles, databases or replication connections out). Applying runs as each table's
/// owner. Each row: the schema, the table, its owner (none when it has no role), and whether
/// that owner is a superuser.
pub fn refused_sql(name: &str) -> Result<String, String> {
    if !plain_name(name) {
        return Err("a subscription's name is lowercase letters, digits and _".into());
    }
    Ok(format!(
        "{NO_TRIGGERS} SELECT n.nspname::text, c.relname::text, o.rolname::text, coalesce(o.rolsuper, false)::text \
         FROM pg_catalog.pg_subscription s \
         JOIN pg_catalog.pg_database d ON d.oid = s.subdbid AND d.datname = pg_catalog.current_database() \
         JOIN pg_catalog.pg_subscription_rel sr ON sr.srsubid = s.oid \
         JOIN pg_catalog.pg_class c ON c.oid = sr.srrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_catalog.pg_roles o ON o.oid = c.relowner \
         WHERE s.subname = '{name}' AND (c.oid < 16384 OR n.nspname IN ('pg_catalog', 'information_schema', 'pg_toast') OR pg_catalog.starts_with(n.nspname, 'pg_') \
           OR o.oid IS NULL OR o.rolsuper OR NOT (o.rolname = 'roll_owner' OR o.rolname IN ({owners}))) \
         ORDER BY 1, 2 LIMIT 4",
        owners = crate::roles::OWNERS_SQL,
    ))
}

/// The subscription `name` enabled, once [`refused_sql`] found nothing in it.
pub fn enable_sql(name: &str) -> Result<String, String> {
    if !plain_name(name) {
        return Err("a subscription's name is lowercase letters, digits and _".into());
    }
    Ok(format!("{NO_TRIGGERS} ALTER SUBSCRIPTION {name} ENABLE"))
}

/// The subscription `name` dialing with `conninfo` ([`conninfo`]) where it dials with anything
/// else (its relay out came back at another address): one row, whether it changed. Runs after
/// [`QUIET`], as [`create_sql`] does (it names the password). Nothing when it isn't there.
pub fn redial_sql(name: &str, conninfo: &str) -> Result<String, String> {
    if !plain_name(name) {
        return Err("a subscription's name is lowercase letters, digits and _".into());
    }
    let (to, ours) = (literal(conninfo), format!("FROM pg_catalog.pg_subscription s JOIN pg_catalog.pg_database d ON d.oid = s.subdbid AND d.datname = pg_catalog.current_database() WHERE s.subname = '{name}'"));
    Ok(format!(
        "{NO_TRIGGERS} SELECT (s.subconninfo IS DISTINCT FROM {to})::text {ours}; \
         DO $roll$ BEGIN \
           IF EXISTS (SELECT 1 {ours} AND s.subconninfo IS DISTINCT FROM {to}) THEN \
             EXECUTE pg_catalog.format('ALTER SUBSCRIPTION {name} CONNECTION %L', {to}); \
           END IF; \
         END $roll$;"
    ))
}

/// The subscription `name` dropped without touching the source (its slot is the source's to
/// drop, which the target may no longer reach): disabled, its slot let go, dropped. Nothing when
/// it isn't there, so it runs any number of times.
pub fn drop_sql(name: &str) -> Result<String, String> {
    if !plain_name(name) {
        return Err("a subscription's name is lowercase letters, digits and _".into());
    }
    Ok(format!(
        "{NO_TRIGGERS} DO $roll$ BEGIN \
           IF EXISTS (SELECT 1 FROM pg_catalog.pg_subscription s JOIN pg_catalog.pg_database d ON d.oid = s.subdbid WHERE s.subname = '{name}' AND d.datname = pg_catalog.current_database()) THEN \
             EXECUTE 'ALTER SUBSCRIPTION {name} DISABLE'; \
             EXECUTE 'ALTER SUBSCRIPTION {name} SET (slot_name = NONE)'; \
             EXECUTE 'DROP SUBSCRIPTION {name}'; \
           END IF; \
         END $roll$;"
    ))
}

/// One row about the subscription `name`, none when it isn't there: enabled; its apply worker
/// running; the last position it received and the last it applied and told the source about
/// (`pg_lsn` as text); the bytes between them; when it last heard from the source (Unix
/// seconds); and the apply errors it has counted.
pub fn state_sql(name: &str) -> Result<String, String> {
    if !plain_name(name) {
        return Err("a subscription's name is lowercase letters, digits and _".into());
    }
    Ok(format!(
        "{NO_TRIGGERS} SELECT s.subenabled::text, (w.pid IS NOT NULL)::text, w.received_lsn::text, w.latest_end_lsn::text, \
           pg_catalog.pg_wal_lsn_diff(w.received_lsn, w.latest_end_lsn)::bigint::text, \
           pg_catalog.date_part('epoch', w.last_msg_receipt_time)::bigint::text, coalesce(st.apply_error_count, 0)::text \
         FROM pg_catalog.pg_subscription s \
         JOIN pg_catalog.pg_database d ON d.oid = s.subdbid AND d.datname = pg_catalog.current_database() \
         LEFT JOIN pg_catalog.pg_stat_subscription w ON w.subid = s.oid AND w.relid IS NULL AND w.leader_pid IS NULL \
         LEFT JOIN pg_catalog.pg_stat_subscription_stats st ON st.subid = s.oid \
         WHERE s.subname = '{name}'"
    ))
}

/// Each sequence in `values` (schema, name, the source's `last_value`) set to that value, as
/// called, where the database has a sequence of that name that no superuser owns (one that a
/// superuser owns, or no role, is left as it is). One row: how many were set, how many were left,
/// and up to three of those left (`schema.name`, `, ` between). The names are the source
/// server's words, so they reach the SQL only as [`literal`]s.
pub fn setval_sql(values: &[(String, String, i64)]) -> String {
    if values.is_empty() {
        return format!("{NO_TRIGGERS} SELECT '0', '0', ''");
    }
    let rows: Vec<String> = values.iter().map(|(s, n, v)| format!("({}, {}, {v}::bigint)", literal(s), literal(n))).collect();
    format!(
        "{NO_TRIGGERS} WITH s AS ( \
           SELECT c.oid, v.last, ns.nspname, c.relname, coalesce(o.rolsuper, true) AS su \
           FROM (VALUES {}) AS v(s, n, last) \
           JOIN pg_catalog.pg_namespace ns ON ns.nspname = v.s \
           JOIN pg_catalog.pg_class c ON c.relnamespace = ns.oid AND c.relname = v.n AND c.relkind = 'S' \
           LEFT JOIN pg_catalog.pg_roles o ON o.oid = c.relowner) \
         SELECT (SELECT count(pg_catalog.setval(oid, last, true)) FROM s WHERE NOT su)::text, \
           (SELECT count(*) FROM s WHERE su)::text, \
           coalesce((SELECT pg_catalog.string_agg(x, ', ') FROM (SELECT nspname || '.' || relname AS x FROM s WHERE su ORDER BY 1 LIMIT 3) l), '')",
        rows.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The source's password and every other value stay inside their quotes, whatever they hold,
    /// and the statement can't be ended or extended by one of them.
    #[test]
    fn a_connection_strings_values_stay_quoted_and_the_statement_stays_one() {
        let c = conninfo(&[("host", "db.example.com"), ("hostaddr", "93.184.216.34"), ("password", r"p'w\ x' host=evil"), ("sslrootcert", "system")]).unwrap();
        assert_eq!(c, r"host='db.example.com' hostaddr='93.184.216.34' password='p\'w\\ x\' host=evil' sslrootcert='system'");
        let sql = create_sql("roll_copy_abc", "roll_copy_abc", &c).unwrap();
        // An escape string of the connection string (`\` and `'` escaped): the statement's quotes
        // balance and nothing after the password is SQL, whatever standard_conforming_strings is.
        assert!(sql.contains(r"CONNECTION E'host=''db.example.com'' hostaddr=''93.184.216.34'' password=''p\\''w\\\\ x\\'' host=evil'' sslrootcert=''system''' PUBLICATION roll_copy_abc"), "{sql}");
        assert!(sql.starts_with(NO_TRIGGERS) && sql.contains("run_as_owner = false") && sql.contains("copy_data = false"));
        // Made disabled: it applies nothing until the check of its tables found none it mustn't write.
        assert!(sql.contains("enabled = false") && !sql.contains("enabled = true"), "{sql}");
        // A source that never answers is given up on (the server's default waits forever).
        assert_eq!(conninfo(&[("connect_timeout", "10")]).unwrap(), "connect_timeout='10'");
        // A file on the server's disk, another server, a NUL: refused by the keyword's name only.
        for bad in [vec![("sslrootcert", "/etc/passwd")], vec![("service", "x")], vec![("password", "a\0b")]] {
            let e = conninfo(&bad).unwrap_err();
            assert!(!e.contains("passwd") && !e.contains("a\0b"), "{e}");
        }
        for name in ["", "Roll", "pg_x", "1x", "a;drop", &"x".repeat(64)] {
            assert!(!plain_name(name) && create_sql(name, "p", "").is_err() && drop_sql(name).is_err() && state_sql(name).is_err() && refused_sql(name).is_err() && enable_sql(name).is_err() && redial_sql(name, "").is_err(), "{name:?}");
        }
    }

    /// A subscription always dials its source over TLS: what would fall back to plain text is
    /// `require`, `disable` is refused, and a mode that checks the certificate is kept.
    #[test]
    fn a_subscriptions_sslmode_is_always_tls() {
        for (given, dialed) in [("", "require"), ("allow", "require"), ("prefer", "require"), ("require", "require"), ("verify-ca", "verify-ca"), ("verify-full", "verify-full")] {
            assert_eq!(sslmode(given), Ok(dialed), "{given:?}");
            assert!(conninfo(&[("sslmode", dialed)]).is_ok(), "{dialed}");
        }
        assert_eq!(sslmode("disable"), Err(IN_THE_CLEAR.to_string()));
        assert!(sslmode("bogus").is_err());
        for plain in ["disable", "allow", "prefer", ""] {
            assert!(conninfo(&[("sslmode", plain)]).is_err(), "{plain:?}");
        }
    }

    /// The settings that keep the password out of `pg_stat_activity` and the logs are a batch of
    /// their own, sent first: in the statement's own batch they'd come too late (it's reported
    /// and logged whole as it starts). That batch holds nothing of the source.
    #[test]
    fn the_quiet_settings_are_a_batch_before_the_one_with_the_password() {
        for set in ["track_activities = off", "log_statement = 'none'", "log_min_error_statement = 'panic'", "log_min_duration_statement = -1", "track_utility = off", "statement_timeout = '60s'"] {
            assert!(QUIET.contains(&format!("SET {set}")) || QUIET.contains(&format!("SET pg_stat_statements.{set}")), "{set}");
        }
        let c = conninfo(&[("host", "db.example.com"), ("password", "s3cr3t-pw")]).unwrap();
        let sql = create_sql("roll_copy_abc", "roll_copy_abc", &c).unwrap();
        assert!(sql.contains("s3cr3t-pw") && !QUIET.contains("s3cr3t") && !QUIET.contains("CONNECTION"));
        assert!(!sql.contains("track_activities") && !sql.contains("log_statement"), "{sql}");
    }

    /// A sequence's name from the source reaches the SQL as hex only.
    #[test]
    fn sequences_are_named_by_hex_literals() {
        let sql = setval_sql(&[("public".into(), "o'rders_id_seq\"; drop".into(), 42)]);
        assert!(sql.contains(&format!("pg_catalog.decode('{}', 'hex')", hex(b"o'rders_id_seq\"; drop"))) && sql.contains("42::bigint") && !sql.contains("drop'"), "{sql}");
        // Only sequences no superuser owns are set.
        assert!(sql.contains("FROM s WHERE NOT su") && sql.contains("coalesce(o.rolsuper, true)"), "{sql}");
        assert!(setval_sql(&[]).ends_with("SELECT '0', '0', ''"));
    }
}
