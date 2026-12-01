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
//!   [`create_sql`] is for 16 on, and the caller refuses an older server.
//! - **What names its password stays out of the server's records**: the session that makes it
//!   logs no statement, an error's included (`log_statement`, `log_min_error_statement`,
//!   `log_min_duration_statement`), and `pg_stat_statements` keeps no utility statement of it.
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
/// to talk to it. Nothing that names a file on the server's disk (`sslrootcert` only as
/// `system`, the server's own roots), nor another server (`service`).
const KEYWORDS: [&str; 11] = ["host", "hostaddr", "port", "user", "password", "dbname", "sslmode", "channel_binding", "options", "sslrootcert", "application_name"];

/// A libpq connection string from `parts` (keyword, value), each value quoted (`'…'`, with `\`
/// and `'` escaped), so none can add a keyword of its own. A keyword outside [`KEYWORDS`], a
/// `sslrootcert` that isn't `system`, or a value holding NUL is refused, naming the keyword only.
pub fn conninfo(parts: &[(&str, &str)]) -> Result<String, String> {
    let mut out = Vec::new();
    for (k, v) in parts {
        if !KEYWORDS.contains(k) {
            return Err(format!("a subscription's connection doesn't take {k}"));
        }
        if *k == "sslrootcert" && *v != "system" {
            return Err("a subscription's sslrootcert is system (the server's own roots)".into());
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

/// What starts each statement that names the source's password: no line of the server's log
/// holds it, an error's neither, and `pg_stat_statements` keeps none of it.
const QUIET: &str = "SET log_statement = 'none'; SET log_min_error_statement = 'panic'; SET log_min_duration_statement = -1; SET pg_stat_statements.track_utility = off;";

/// The subscription `name` to `publication`, connecting with `conninfo` ([`conninfo`]), on the
/// slot of the same name the copy made, from where that slot's snapshot left off. `name` and
/// `publication` are [`plain_name`]s (checked here too). For 16 on (see the module).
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
        "{NO_TRIGGERS} {QUIET} \
         CREATE SUBSCRIPTION {name} CONNECTION E'{connection}' PUBLICATION {publication} \
         WITH (copy_data = false, create_slot = false, slot_name = '{name}', enabled = true, run_as_owner = false)"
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
/// called, where the database has a sequence of that name; one row: how many were set. The names
/// are the source server's words, so they reach the SQL only as [`literal`]s.
pub fn setval_sql(values: &[(String, String, i64)]) -> String {
    if values.is_empty() {
        return format!("{NO_TRIGGERS} SELECT '0'");
    }
    let rows: Vec<String> = values.iter().map(|(s, n, v)| format!("({}, {}, {v}::bigint)", literal(s), literal(n))).collect();
    format!(
        "{NO_TRIGGERS} SELECT count(pg_catalog.setval(c.oid, v.last, true))::text \
         FROM (VALUES {}) AS v(s, n, last) \
         JOIN pg_catalog.pg_namespace ns ON ns.nspname = v.s \
         JOIN pg_catalog.pg_class c ON c.relnamespace = ns.oid AND c.relname = v.n AND c.relkind = 'S'",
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
        assert!(sql.starts_with(NO_TRIGGERS) && sql.contains("log_min_error_statement = 'panic'") && sql.contains("track_utility = off") && sql.contains("run_as_owner = false") && sql.contains("copy_data = false"));
        // A file on the server's disk, another server, a NUL: refused by the keyword's name only.
        for bad in [vec![("sslrootcert", "/etc/passwd")], vec![("service", "x")], vec![("password", "a\0b")]] {
            let e = conninfo(&bad).unwrap_err();
            assert!(!e.contains("passwd") && !e.contains("a\0b"), "{e}");
        }
        for name in ["", "Roll", "pg_x", "1x", "a;drop", &"x".repeat(64)] {
            assert!(!plain_name(name) && create_sql(name, "p", "").is_err() && drop_sql(name).is_err() && state_sql(name).is_err(), "{name:?}");
        }
    }

    /// A sequence's name from the source reaches the SQL as hex only.
    #[test]
    fn sequences_are_named_by_hex_literals() {
        let sql = setval_sql(&[("public".into(), "o'rders_id_seq\"; drop".into(), 42)]);
        assert!(sql.contains(&format!("pg_catalog.decode('{}', 'hex')", hex(b"o'rders_id_seq\"; drop"))) && sql.contains("42::bigint") && !sql.contains("drop'"), "{sql}");
        assert!(setval_sql(&[]).ends_with("SELECT '0'"));
    }
}
