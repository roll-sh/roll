//! SHOW STATUS and performance_schema's status tables: what is counted here. A name that isn't
//! counted isn't listed; a number that means nothing would mislead whoever watches it.
//!
//! The global numbers begin when the database is loaded, as a server's do when it starts. A session's
//! own go with it through its sleep.

use crate::session::Session;
use mysql_parser::ast::{Show, StatementKind as S};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// `Com_…`, in the order SHOW STATUS lists them. Those of statements that never run stay 0.
const COMMANDS: &str = "admin_commands alter_db alter_event alter_function alter_procedure alter_table alter_user analyze \
    begin call_procedure change_db check checksum commit create_db create_event create_function create_index create_procedure \
    create_role create_table create_trigger create_user create_view dealloc_sql delete delete_multi do drop_db drop_event \
    drop_function drop_index drop_procedure drop_role drop_table drop_trigger drop_user drop_view empty_query execute_sql \
    explain_other flush get_diagnostics grant grant_roles ha_close ha_open ha_read help insert insert_select kill load lock_tables \
    optimize prepare_sql release_savepoint rename_table rename_user repair replace replace_select resignal revoke \
    rollback rollback_to_savepoint savepoint select set_option set_password set_role show_binary_log_status show_binlogs show_charsets \
    show_collations show_create_db show_create_event show_create_func show_create_proc show_create_table show_create_trigger \
    show_create_user show_databases show_engine_status show_errors show_events show_fields show_function_status show_grants show_keys \
    show_open_tables show_plugins show_privileges show_procedure_status show_processlist show_profile show_profiles \
    show_replica_status show_replicas show_status show_storage_engines show_table_status show_tables show_triggers show_variables \
    show_warnings signal stmt_close stmt_execute stmt_prepare truncate unlock_tables update update_multi xa_commit xa_end \
    xa_prepare xa_recover xa_rollback xa_start";

/// Which of [`COMMANDS`] a statement is.
fn command(s: &S) -> Option<&'static str> {
    Some(match s {
        S::Query(_) => "select",
        S::Insert(i) => match (i.replace, matches!(i.source, mysql_parser::ast::InsertSource::Query(_))) {
            (false, false) => "insert",
            (false, true) => "insert_select",
            (true, false) => "replace",
            (true, true) => "replace_select",
        },
        S::Update(u) if u.tables.len() == 1 && matches!(u.tables[0].kind, mysql_parser::ast::TableRefKind::Table(_)) => "update",
        S::Update(_) => "update_multi",
        S::Delete(d) if d.targets.is_empty() => "delete",
        S::Delete(_) => "delete_multi",
        S::Do(l) if l.is_empty() => "empty_query",
        S::Do(_) => "do",
        S::Begin { .. } => "begin",
        S::Commit(_) => "commit",
        S::Rollback(_) => "rollback",
        S::Savepoint(_) => "savepoint",
        S::RollbackTo(_) => "rollback_to_savepoint",
        S::ReleaseSavepoint(_) => "release_savepoint",
        S::SetTransaction { .. } | S::Set(_) => "set_option",
        S::LockTables(_) => "lock_tables",
        S::UnlockTables => "unlock_tables",
        S::LockInstance => "lock_instance",
        S::UnlockInstance => "unlock_instance",
        S::Use(_) => "change_db",
        S::Prepare { .. } => "prepare_sql",
        S::Execute { .. } => "execute_sql",
        S::Deallocate(_) => "dealloc_sql",
        S::Kill { .. } => "kill",
        S::Flush { .. } => "flush",
        S::Explain(_) | S::Describe { .. } => return None,
        S::CreateDatabase { .. } => "create_db",
        S::AlterDatabase { .. } => "alter_db",
        S::DropDatabase { .. } => "drop_db",
        S::CreateTable(_) => "create_table",
        S::AlterTable(_) => "alter_table",
        S::DropTable { .. } => "drop_table",
        S::TruncateTable(_) => "truncate",
        S::RenameTable(_) => "rename_table",
        S::CreateIndex(_) => "create_index",
        S::DropIndex { .. } => "drop_index",
        S::CreateView(_) | S::AlterView(_) => "create_view",
        S::DropView { .. } => "drop_view",
        S::Show(s) => match &**s {
            Show::Databases(_) => "show_databases",
            Show::Tables { .. } => "show_tables",
            Show::Columns { .. } => "show_fields",
            Show::Index { .. } => "show_keys",
            Show::TableStatus { .. } => "show_table_status",
            Show::CreateTable(_) | Show::CreateView(_) => "show_create_table",
            Show::CreateDatabase { .. } => "show_create_db",
            Show::Variables { .. } => "show_variables",
            Show::Status { .. } => "show_status",
            Show::Charsets(_) => "show_charsets",
            Show::Collations(_) => "show_collations",
            Show::Engines => "show_storage_engines",
            Show::Plugins => "show_plugins",
            Show::Privileges => "show_privileges",
            Show::ProcessList { .. } => "show_processlist",
            Show::Grants { .. } => "show_grants",
            Show::Warnings(_) => "show_warnings",
            Show::Errors(_) => "show_errors",
            Show::Triggers { .. } => "show_triggers",
            Show::Events { .. } => "show_events",
            _ => return None,
        },
        _ => return None,
    })
}

/// What was done, by [`COMMANDS`]' names and `questions`, the commands that came.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts(BTreeMap<String, u64>);

impl Counts {
    fn add(&mut self, name: &str, more: u64) {
        match self.0.get_mut(name) {
            Some(n) => *n += more,
            None => drop(self.0.insert(name.into(), more)),
        }
    }

    fn of(&self, name: &str) -> u64 {
        self.0.get(name).copied().unwrap_or(0)
    }

    /// FLUSH STATUS: the session's own begin again.
    pub fn flush(&mut self) {
        self.0.clear();
    }
}

/// A database's, since it was loaded.
pub struct Status {
    pub loaded: Instant,
    pub counts: Mutex<Counts>,
}

impl Default for Status {
    fn default() -> Self {
        Status { loaded: Instant::now(), counts: Mutex::default() }
    }
}

impl Session {
    /// Count a command or a statement, for the session and for all.
    pub(crate) fn count(&mut self, name: &str) {
        self.counts.add(name, 1);
        self.engine.status.counts.lock().unwrap().add(name, 1);
    }

    /// So many bytes more came from the session's client, and went to it.
    pub fn traffic(&mut self, received: u64, sent: u64) {
        let mut all = self.engine.status.counts.lock().unwrap();
        for (name, n) in [("bytes_received", received), ("bytes_sent", sent)] {
            self.counts.add(name, n);
            all.add(name, n);
        }
    }

    pub(crate) fn count_statement(&mut self, s: &S) {
        if let Some(name) = command(s) {
            self.count(name);
        }
    }

    pub(crate) fn status_values(&self, global: bool) -> Vec<(String, String)> {
        let counts = if global { self.engine.status.counts.lock().unwrap().clone() } else { self.counts.clone() };
        let processes = &self.engine.processes;
        let (connections, running) = (processes.count(), processes.running());
        let started = processes.started.load(Ordering::Relaxed);
        let most = processes.most.fetch_max(connections, Ordering::Relaxed).max(connections);
        let uptime = self.engine.status.loaded.elapsed().as_secs().to_string();
        let (version, cipher) = self.login().tls.clone().unwrap_or_default();
        let all = |name: &str, v: String| (name.to_string(), v);
        let mut out = vec![
            all("Aborted_clients", "0".into()),
            all("Aborted_connects", "0".into()),
            all("Bytes_received", counts.of("bytes_received").to_string()),
            all("Bytes_sent", counts.of("bytes_sent").to_string()),
            all("Connections", started.to_string()),
            all("Max_used_connections", most.to_string()),
            all("Queries", counts.of("questions").to_string()),
            all("Questions", counts.of("questions").to_string()),
            all("Ssl_cipher", cipher),
            all("Ssl_version", version),
            all("Threads_cached", "0".into()),
            all("Threads_connected", connections.to_string()),
            all("Threads_created", started.to_string()),
            all("Threads_running", running.to_string()),
            all("Uptime", uptime.clone()),
            all("Uptime_since_flush_status", uptime),
        ];
        out.extend(COMMANDS.split_whitespace().map(|c| (format!("Com_{c}"), counts.of(c).to_string())));
        out.sort();
        out
    }
}
