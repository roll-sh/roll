//! System variables: what there is, what a session may set, and what the engine reads of them.
//!
//! Defaults are a real 8.4.13's. A variable that tunes a machinery there isn't here (buffers,
//! caches) may be set and says what was set; one that would change answers in a way we don't do
//! takes nothing but the value it has.

use crate::kept::ENTRY;
use mysql_parser::Mode;
use mysql_parser::ast::Scope;
use mysql_types::{Charset, Collation, Env, Error, Kind, Result, Type, Value, Zone};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// The most a variable of free text holds.
const MAX_TEXT: usize = 64 << 10;

struct Var {
    name: &'static str,
    default: &'static str,
    kind: VarKind,
    scope: VarScope,
}

#[derive(Clone, Copy)]
enum VarKind {
    /// `ON` and `OFF`; `@@x` is 1 and 0.
    Bool,
    /// Clamped into its range with a warning, as the server does.
    Int(u64, u64),
    Text,
    /// One of these, in any case or by its number.
    One(&'static [&'static str]),
    Charset,
    /// A character set, or NULL for no conversion.
    CharsetOrNull,
    Collation,
    SqlMode,
    Zone,
    Clock,
    /// Only the value it has.
    Fixed,
    /// It takes any and keeps its own: what a dump sets of the binary log of a server, and there is none
    /// here. So nobody has to take those lines out of a dump by hand.
    Taken,
}

#[derive(Clone, Copy, PartialEq)]
enum VarScope {
    Both,
    Global,
    Session,
    ReadOnly,
}

use VarKind::*;
use VarScope::*;

const AES: &[&str] = &[
    "aes-128-ecb", "aes-192-ecb", "aes-256-ecb", "aes-128-cbc", "aes-192-cbc", "aes-256-cbc", "aes-128-cfb1", "aes-192-cfb1", "aes-256-cfb1",
    "aes-128-cfb8", "aes-192-cfb8", "aes-256-cfb8", "aes-128-cfb128", "aes-192-cfb128", "aes-256-cfb128", "aes-128-ofb", "aes-192-ofb", "aes-256-ofb",
];

const fn var(name: &'static str, default: &'static str, kind: VarKind, scope: VarScope) -> Var {
    Var { name, default, kind, scope }
}

const BIG: u64 = u64::MAX;
const LEVELS: &[&str] = &["READ-UNCOMMITTED", "READ-COMMITTED", "REPEATABLE-READ", "SERIALIZABLE"];
pub const MODE: &str = "ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION";
const SWITCH: &str = "index_merge=on,index_merge_union=on,index_merge_sort_union=on,index_merge_intersection=on,engine_condition_pushdown=on,index_condition_pushdown=on,mrr=on,mrr_cost_based=on,block_nested_loop=on,batched_key_access=off,materialization=on,semijoin=on,loosescan=on,firstmatch=on,duplicateweedout=on,subquery_materialization_cost_based=on,use_index_extensions=on,condition_fanout_filter=on,derived_merge=on,use_invisible_indexes=off,skip_scan=on,hash_join=on,subquery_to_derived=off,prefer_ordering_index=on,hypergraph_optimizer=off,derived_condition_pushdown=on,hash_set_operations=on";

/// By name.
static VARS: &[Var] = &[
    var("activate_all_roles_on_login", "OFF", Bool, Global),
    var("auto_increment_increment", "1", Int(1, 65535), Both),
    var("auto_increment_offset", "1", Int(1, 65535), Both),
    var("autocommit", "ON", Bool, Both),
    var("back_log", "151", Fixed, Global),
    var("basedir", "/", Fixed, ReadOnly),
    var("big_tables", "OFF", Bool, Both),
    var("block_encryption_mode", "aes-128-ecb", One(AES), Both),
    var("bulk_insert_buffer_size", "8388608", Int(0, BIG), Both),
    var("character_set_client", "utf8mb4", Charset, Both),
    var("character_set_connection", "utf8mb4", Charset, Both),
    var("character_set_database", "utf8mb4", Charset, Both),
    var("character_set_filesystem", "binary", Fixed, Both),
    var("character_set_results", "utf8mb4", CharsetOrNull, Both),
    var("character_set_server", "utf8mb4", Charset, Both),
    var("character_set_system", "utf8mb3", Fixed, ReadOnly),
    var("collation_connection", "utf8mb4_0900_ai_ci", Collation, Both),
    var("collation_database", "utf8mb4_0900_ai_ci", Collation, Both),
    var("collation_server", "utf8mb4_0900_ai_ci", Collation, Both),
    var("completion_type", "NO_CHAIN", Fixed, Both),
    var("concurrent_insert", "AUTO", Fixed, Both),
    var("connect_timeout", "10", Fixed, Global),
    var("connection_memory_chunk_size", "8192", Int(0, BIG), Both),
    var("connection_memory_limit", "18446744073709551615", Int(0, BIG), Both),
    var("cte_max_recursion_depth", "1000", Int(0, 4294967295), Both),
    var("datadir", "/", Fixed, ReadOnly),
    var("default_collation_for_utf8mb4", "utf8mb4_0900_ai_ci", Fixed, Both),
    var("default_password_lifetime", "0", Fixed, Global),
    var("default_storage_engine", "InnoDB", One(&["InnoDB"]), Both),
    var("default_table_encryption", "OFF", Fixed, Both),
    var("default_tmp_storage_engine", "InnoDB", One(&["InnoDB"]), Both),
    var("default_week_format", "0", Int(0, 7), Both),
    var("delay_key_write", "ON", Fixed, Global),
    var("disabled_storage_engines", "", Fixed, Global),
    var("disconnect_on_expired_password", "ON", Fixed, Global),
    var("div_precision_increment", "4", Int(0, 30), Both),
    var("end_markers_in_json", "OFF", Bool, Both),
    var("enforce_gtid_consistency", "OFF", Fixed, Global),
    var("eq_range_index_dive_limit", "200", Int(0, BIG), Both),
    var("error_count", "0", Fixed, ReadOnly),
    var("event_scheduler", "ON", Bool, Global),
    var("explain_format", "TRADITIONAL", Fixed, Both),
    var("explain_json_format_version", "1", Fixed, Both),
    var("explicit_defaults_for_timestamp", "ON", Fixed, Both),
    var("flush", "OFF", Fixed, Global),
    var("flush_time", "0", Fixed, Global),
    var("foreign_key_checks", "ON", Bool, Both),
    var("ft_boolean_syntax", "+ -><()~*:\"\"&", Fixed, Global),
    var("ft_max_word_len", "84", Fixed, Global),
    var("ft_min_word_len", "4", Fixed, Global),
    var("ft_query_expansion_limit", "20", Fixed, Global),
    var("general_log", "OFF", Fixed, Global),
    var("generated_random_password_length", "20", Fixed, Both),
    var("group_concat_max_len", "1024", Int(4, BIG), Both),
    var("gtid_mode", "OFF", Fixed, Global),
    var("gtid_next", "AUTOMATIC", Taken, Session),
    var("gtid_purged", "", Taken, Global),
    var("have_compress", "YES", Fixed, ReadOnly),
    var("have_dynamic_loading", "YES", Fixed, Global),
    var("have_geometry", "YES", Fixed, ReadOnly),
    var("have_profiling", "YES", Fixed, ReadOnly),
    var("have_query_cache", "NO", Fixed, ReadOnly),
    var("have_rtree_keys", "YES", Fixed, Global),
    var("have_statement_timeout", "YES", Fixed, ReadOnly),
    var("have_symlink", "DISABLED", Fixed, ReadOnly),
    var("histogram_generation_max_mem_size", "20000000", Int(0, BIG), Both),
    var("host_cache_size", "279", Fixed, Global),
    var("hostname", "roll", Fixed, ReadOnly),
    var("identity", "0", Fixed, ReadOnly),
    var("information_schema_stats_expiry", "86400", Int(0, 31536000), Both),
    var("init_connect", "", Text, Global),
    var("innodb_buffer_pool_size", "134217728", Int(5242880, BIG), Global),
    var("innodb_file_per_table", "ON", Bool, Global),
    var("innodb_lock_wait_timeout", "50", Int(1, 1073741824), Both),
    var("innodb_strict_mode", "ON", Bool, Both),
    var("innodb_version", "8.4.13", Fixed, ReadOnly),
    var("interactive_timeout", "28800", Int(1, 31536000), Both),
    var("internal_tmp_mem_storage_engine", "TempTable", Fixed, Both),
    var("join_buffer_size", "262144", Int(128, BIG), Both),
    var("keep_files_on_create", "OFF", Bool, Both),
    var("key_buffer_size", "8388608", Fixed, Global),
    var("large_files_support", "ON", Fixed, Global),
    var("large_pages", "OFF", Fixed, Global),
    var("last_insert_id", "0", Fixed, ReadOnly),
    var("lc_messages", "en_US", Fixed, Both),
    var("lc_time_names", "en_US", Fixed, Both),
    // roll's own, not MySQL's GPL. Connector/J asks for it before anything else.
    var("license", "Apache-2.0", Fixed, ReadOnly),
    var("local_infile", "ON", Taken, Global),
    var("lock_wait_timeout", "31536000", Int(1, 31536000), Both),
    var("locked_in_memory", "OFF", Fixed, Global),
    var("log_bin", "OFF", Fixed, ReadOnly),
    // Functions are taken without DETERMINISTIC, and a dump may say so with SET GLOBAL.
    var("log_bin_trust_function_creators", "ON", Taken, Global),
    var("long_query_time", "10.000000", Text, Both),
    var("low_priority_updates", "OFF", Bool, Both),
    var("lower_case_file_system", "OFF", Fixed, ReadOnly),
    var("lower_case_table_names", "0", Fixed, ReadOnly),
    var("mandatory_roles", "", Text, Global),
    var("max_allowed_packet", "67108864", Fixed, Both),
    var("max_connect_errors", "100", Fixed, Global),
    var("max_connections", "151", Int(1, 100000), Global),
    var("max_delayed_threads", "20", Int(0, BIG), Both),
    var("max_error_count", "1024", Int(0, 65535), Both),
    var("max_execution_time", "0", Int(0, 4294967295), Both),
    var("max_heap_table_size", "16777216", Int(16384, BIG), Both),
    var("max_insert_delayed_threads", "20", Int(0, BIG), Both),
    var("max_join_size", "18446744073709551615", Int(1, BIG), Both),
    var("max_length_for_sort_data", "4096", Int(4, 8388608), Both),
    var("max_points_in_geometry", "65536", Int(0, BIG), Both),
    var("max_prepared_stmt_count", "16382", Fixed, Global),
    var("max_seeks_for_key", "18446744073709551615", Int(0, BIG), Both),
    var("max_sort_length", "1024", Int(4, 8388608), Both),
    var("max_sp_recursion_depth", "0", Int(0, 255), Both),
    var("max_user_connections", "0", Int(0, 4294967295), Global),
    var("max_write_lock_count", "18446744073709551615", Fixed, Global),
    var("min_examined_row_limit", "0", Int(0, BIG), Both),
    var("net_buffer_length", "16384", Fixed, Both),
    var("net_read_timeout", "30", Int(1, 31536000), Both),
    var("net_retry_count", "10", Int(1, BIG), Both),
    var("net_write_timeout", "60", Int(1, 31536000), Both),
    var("ngram_token_size", "2", Fixed, Global),
    var("offline_mode", "OFF", Fixed, Global),
    var("old_alter_table", "OFF", Bool, Both),
    var("open_files_limit", "65536", Fixed, Global),
    var("optimizer_max_subgraph_pairs", "100000", Int(0, BIG), Both),
    var("optimizer_prune_level", "1", Int(0, BIG), Both),
    var("optimizer_search_depth", "62", Int(0, 62), Both),
    var("optimizer_switch", SWITCH, Text, Both),
    var("optimizer_trace", "enabled=off,one_line=off", Fixed, Both),
    var("optimizer_trace_features", "greedy_search=on,range_optimizer=on,dynamic_range=on,repeated_subselect=on", Fixed, Both),
    var("optimizer_trace_limit", "1", Fixed, Both),
    var("optimizer_trace_max_mem_size", "1048576", Fixed, Both),
    var("optimizer_trace_offset", "-1", Fixed, Both),
    var("parser_max_mem_size", "18446744073709551615", Int(0, BIG), Both),
    var("partial_revokes", "OFF", Bool, Global),
    var("password_history", "0", Fixed, Global),
    var("password_require_current", "OFF", Fixed, Global),
    var("password_reuse_interval", "0", Fixed, Global),
    var("performance_schema", "OFF", Fixed, ReadOnly),
    var("port", "3306", Fixed, ReadOnly),
    var("preload_buffer_size", "32768", Int(0, BIG), Both),
    var("print_identified_with_as_hex", "OFF", Bool, Both),
    var("profiling", "OFF", Bool, Both),
    var("profiling_history_size", "15", Int(0, BIG), Both),
    var("protocol_compression_algorithms", "zlib,zstd,uncompressed", Fixed, Global),
    var("protocol_version", "10", Fixed, ReadOnly),
    var("pseudo_thread_id", "0", Fixed, Session),
    var("query_alloc_block_size", "8192", Int(0, BIG), Both),
    var("query_prealloc_size", "8192", Int(0, BIG), Both),
    var("range_alloc_block_size", "4096", Int(0, BIG), Both),
    var("range_optimizer_max_mem_size", "8388608", Int(0, BIG), Both),
    var("read_buffer_size", "131072", Int(8192, 2147483647), Both),
    var("read_only", "OFF", Fixed, Global),
    var("read_rnd_buffer_size", "262144", Int(1, 2147483647), Both),
    var("regexp_stack_limit", "8000000", Fixed, Global),
    var("regexp_time_limit", "32", Fixed, Global),
    var("require_secure_transport", "OFF", Fixed, Global),
    var("restrict_fk_on_non_standard_key", "ON", Bool, Both),
    var("schema_definition_cache", "256", Fixed, Global),
    var("secure_file_priv", "", Fixed, ReadOnly),
    var("select_into_buffer_size", "131072", Int(0, BIG), Both),
    var("select_into_disk_sync", "OFF", Bool, Both),
    var("select_into_disk_sync_delay", "0", Int(0, BIG), Both),
    var("server_id", "1", Fixed, Global),
    var("server_uuid", "00000000-0000-0000-0000-000000000000", Fixed, ReadOnly),
    var("session_track_gtids", "OFF", Fixed, Both),
    var("session_track_schema", "ON", Bool, Both),
    var("session_track_state_change", "OFF", Bool, Both),
    var("session_track_system_variables", "time_zone,autocommit,character_set_client,character_set_results,character_set_connection", Text, Both),
    var("session_track_transaction_info", "OFF", Fixed, Both),
    var("set_operations_buffer_size", "262144", Int(0, BIG), Both),
    var("show_create_table_verbosity", "OFF", Fixed, Both),
    var("show_gipk_in_create_table_and_information_schema", "ON", Fixed, Both),
    var("skip_external_locking", "ON", Fixed, Global),
    var("skip_name_resolve", "OFF", Fixed, Global),
    var("skip_networking", "OFF", Fixed, ReadOnly),
    var("skip_show_database", "OFF", Fixed, Global),
    var("slow_launch_time", "2", Fixed, Global),
    var("slow_query_log", "OFF", Fixed, Global),
    var("socket", "", Fixed, ReadOnly),
    var("sort_buffer_size", "262144", Int(32768, BIG), Both),
    var("sql_auto_is_null", "OFF", Fixed, Both),
    var("sql_big_selects", "ON", Bool, Both),
    var("sql_buffer_result", "OFF", Bool, Both),
    var("sql_generate_invisible_primary_key", "OFF", Fixed, Both),
    var("sql_log_bin", "ON", Taken, Session),
    var("sql_log_off", "OFF", Bool, Both),
    var("sql_mode", MODE, SqlMode, Both),
    var("sql_notes", "ON", Bool, Both),
    var("sql_quote_show_create", "ON", Fixed, Both),
    var("sql_require_primary_key", "OFF", Bool, Both),
    var("sql_safe_updates", "OFF", Fixed, Both),
    var("sql_select_limit", "18446744073709551615", Int(0, BIG), Both),
    var("sql_warnings", "OFF", Bool, Both),
    var("stored_program_cache", "256", Fixed, Global),
    var("stored_program_definition_cache", "256", Fixed, Global),
    var("super_read_only", "OFF", Fixed, Global),
    var("system_time_zone", "UTC", Fixed, ReadOnly),
    var("table_definition_cache", "2000", Fixed, Global),
    var("table_open_cache", "4000", Int(1, 524288), Global),
    var("table_open_cache_instances", "16", Fixed, Global),
    var("terminology_use_previous", "NONE", Taken, Both),
    var("thread_cache_size", "9", Int(0, 16384), Global),
    var("time_zone", "SYSTEM", Zone, Both),
    // Seconds since 1970 that NOW() stands at; 0 lets it go on.
    var("timestamp", "0", Clock, Session),
    var("tls_version", "TLSv1.2,TLSv1.3", Fixed, ReadOnly),
    var("tmp_table_size", "16777216", Int(1024, BIG), Both),
    var("tmpdir", "/tmp", Fixed, ReadOnly),
    var("transaction_alloc_block_size", "8192", Int(0, BIG), Both),
    var("transaction_isolation", "REPEATABLE-READ", One(LEVELS), Both),
    var("transaction_prealloc_size", "4096", Int(0, BIG), Both),
    var("transaction_read_only", "OFF", Bool, Both),
    var("unique_checks", "ON", Bool, Both),
    var("updatable_views_with_limit", "YES", Fixed, Both),
    var("version", crate::VERSION, Fixed, ReadOnly),
    var("version_comment", "roll mysql", Fixed, ReadOnly),
    var("version_compile_machine", "x86_64", Fixed, ReadOnly),
    var("version_compile_os", "Linux", Fixed, ReadOnly),
    var("version_compile_zlib", "1.3.2", Fixed, Global),
    var("wait_timeout", "28800", Int(1, 31536000), Both),
    var("warning_count", "0", Fixed, ReadOnly),
    var("windowing_use_high_precision", "ON", Bool, Both),
    var("xa_detach_on_prepare", "ON", Bool, Both),
];

fn known(name: &str) -> Option<&'static Var> {
    VARS.binary_search_by(|v| v.name.cmp(name)).ok().map(|at| &VARS[at])
}

/// Those of ours that the server warns of, read or set.
const DEPRECATED: [&str; 11] = [
    "have_profiling", "have_query_cache", "log_bin_trust_function_creators", "max_delayed_threads", "max_insert_delayed_threads", "max_length_for_sort_data", "profiling",
    "profiling_history_size", "query_prealloc_size", "terminology_use_previous", "transaction_prealloc_size",
];

/// 1287's text for a variable that is to go.
pub fn deprecated(name: &str) -> Option<String> {
    let old = DEPRECATED.iter().find(|n| n.eq_ignore_ascii_case(name))?;
    Some(format!("'@@{old}' is deprecated and will be removed in a future release."))
}

/// What the server warns of when this one is set.
pub fn set_warns(name: &str) -> Option<(u16, String)> {
    match name {
        "character_set_database" | "collation_database" | "default_collation_for_utf8mb4" => Some((1681, format!("Updating '{name}' is deprecated. It will be made read-only in a future release."))),
        "restrict_fk_on_non_standard_key" => Some((1681, format!("'{name}' is deprecated and will be removed in a future release."))),
        _ => deprecated(name).map(|m| (1287, m)),
    }
}

fn find(name: &str) -> Result<&'static Var> {
    let found = known(name).or_else(|| known(&name.to_ascii_lowercase()));
    found.ok_or_else(|| Error::new(1193, format!("Unknown system variable '{name}'")))
}

/// Kept among the variables, but none: the collation of `character_set_results`, when SET NAMES or the
/// handshake gave it one.
const RESULTS: &str = "\0results";

/// 1193 for a name that is no variable's.
pub fn exists(name: &str) -> Result<()> {
    find(name).map(|_| ())
}

/// Setting it changes nothing here, whoever does.
pub fn is_taken(name: &str) -> bool {
    find(name).is_ok_and(|v| matches!(v.kind, Taken))
}

/// Variables that a stored program has from when it was made. What it sets of them ends with it; the
/// others stay as it leaves them.
const CONTEXT: [&str; 6] =
    ["sql_mode", "character_set_client", "character_set_connection", "collation_connection", "character_set_database", "collation_database"];

/// Their values, those not changed as `None`.
pub type Context = Vec<(&'static str, Option<Option<String>>)>;

/// A session's variables: those it changed.
#[derive(Clone, Default)]
pub struct Vars {
    changed: BTreeMap<&'static str, Option<String>>,
    /// What they mean to a statement, until one of them changes.
    settled: OnceLock<(Env, Mode)>,
}

/// The names a session may have changed, and the values of those that have a list of them.
#[cfg(test)]
pub fn a_session_may_set() -> Vec<String> {
    let its = |v: &&Var| matches!(v.scope, Both | Session) && !matches!(v.kind, Fixed | Taken);
    VARS.iter().filter(its).map(|v| match v.kind {
        One(values) => format!("{}: {}", v.name, values.join(" ")),
        _ => v.name.into(),
    }).collect()
}

impl Vars {
    /// What went to sleep. 1193 for a name that this release hasn't got: the session would go on without it.
    pub fn from_stored(stored: BTreeMap<String, Option<String>>) -> Result<Vars> {
        let name = |n: &str| if n == RESULTS { Ok(RESULTS) } else { find(n).map(|v| v.name) };
        let changed = stored.into_iter().map(|(n, v)| Ok((name(&n)?, v))).collect::<Result<_>>()?;
        Ok(Vars { settled: OnceLock::new(), changed })
    }

    /// The memory they take, about.
    pub fn size(&self) -> usize {
        self.changed.values().map(|v| v.as_ref().map_or(0, String::len) + ENTRY).sum()
    }

    pub fn to_stored(&self) -> BTreeMap<String, Option<String>> {
        self.changed.iter().map(|(n, v)| (n.to_string(), v.clone())).collect()
    }

    /// As SHOW VARIABLES writes it; `None` is NULL.
    pub fn text(&self, name: &str) -> Result<Option<String>> {
        let v = find(name)?;
        Ok(self.of(v))
    }

    fn of(&self, v: &Var) -> Option<String> {
        self.changed.get(v.name).cloned().unwrap_or_else(|| Some(v.default.into()))
    }

    /// A variable's text, by the name it has here: each statement asks for dozens.
    fn get(&self, name: &str) -> Option<&str> {
        let v = known(name)?;
        self.changed.get(v.name).map_or(Some(v.default), |t| t.as_deref())
    }

    /// Every variable by name: SHOW VARIABLES. `global`: SHOW GLOBAL VARIABLES.
    pub fn all(&self, global: bool) -> Vec<(&'static str, String)> {
        VARS.iter().filter(|v| !(global && v.scope == Session)).map(|v| {
            let text = if global { Some(v.default.to_string()) } else { self.of(v) };
            (v.name, text.unwrap_or_default())
        }).collect()
    }

    /// `@@name`
    pub fn value(&self, scope: Option<Scope>, name: &str) -> Result<(Value, Type)> {
        let v = find(name)?;
        let global = matches!(scope, Some(Scope::Global));
        if global && v.scope == Session {
            return Err(Error::new(1238, format!("Variable '{}' is a SESSION variable", v.name)));
        }
        if scope == Some(Scope::Session) && v.scope == Global {
            return Err(Error::new(1238, format!("Variable '{}' is a GLOBAL variable", v.name)));
        }
        let text = if global { Some(v.default.to_string()) } else { self.of(v) };
        let varchar = |n: usize| Type::varchar(n as u32, Collation::UTF8MB3_GENERAL_CI);
        let Some(text) = text else { return Ok((Value::Null, varchar(0))) };
        let number = matches!(v.kind, Int(..)) || matches!(v.kind, Fixed) && !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        Ok(match text.as_str() {
            "ON" | "OFF" if matches!(v.kind, Bool | Fixed | Taken) => (Value::Int((text == "ON") as i64), Type::int(Kind::BigInt, false)),
            t if number => (Value::UInt(t.parse().unwrap_or(0)), Type::int(Kind::BigInt, true)),
            t => (Value::str(t), varchar(t.chars().count())),
        })
    }

    /// `SET name = value`; `None` is DEFAULT. Says what it is now, for clients that track it.
    pub fn set(&mut self, scope: Option<Scope>, name: &str, value: Option<(&Value, &Type)>, env: &mut Env) -> Result<Option<String>> {
        self.settled = OnceLock::new();
        let v = find(name)?;
        if v.scope == ReadOnly {
            return Err(Error::new(1238, format!("Variable '{}' is a read only variable", v.name)));
        }
        if matches!(v.kind, Taken) {
            return Ok(Some(v.default.into()));
        }
        if matches!(scope, Some(Scope::Global | Scope::Persist | Scope::PersistOnly)) {
            return Err(Error::new(1227, "Access denied; you need (at least one of) the SUPER or SYSTEM_VARIABLES_ADMIN privilege(s) for this operation"));
        }
        if v.scope == Global {
            return Err(Error::new(1229, format!("Variable '{}' is a GLOBAL variable and should be set with SET GLOBAL", v.name)));
        }
        let text = match value {
            None => Some(v.default.to_string()),
            Some((x, ty)) => {
                let given = mysql_types::value::text(x, ty, &env.zone).map(|b| ty.charset().decode_lossy(&b).to_string());
                checked(v, given, ty, env)?
            }
        };
        self.changed.insert(v.name, text.clone());
        if v.name == "character_set_results" {
            self.changed.remove(RESULTS);
        }
        // Each of these pairs says one thing twice.
        let pair = match v.name {
            "character_set_connection" => Some("collation_connection"),
            "character_set_server" => Some("collation_server"),
            "character_set_database" => Some("collation_database"),
            _ => None,
        };
        if let (Some(other), Some(t)) = (pair, &text) {
            let c = Collation::default_of(crate::typing::charset(t)?);
            self.changed.insert(other, Some(c.name().into()));
        }
        let pair = match v.name {
            "collation_connection" => Some("character_set_connection"),
            "collation_server" => Some("character_set_server"),
            "collation_database" => Some("character_set_database"),
            _ => None,
        };
        if let (Some(other), Some(t)) = (pair, &text) {
            self.changed.insert(other, Some(Collation::by_name(t)?.charset().name().into()));
        }
        Ok(text)
    }

    /// `SET NAMES`, and what a handshake asks for.
    pub fn set_names(&mut self, c: Collation) {
        self.settled = OnceLock::new();
        for n in ["character_set_client", "character_set_connection", "character_set_results"] {
            self.changed.insert(n, Some(c.charset().name().into()));
        }
        self.changed.insert(RESULTS, Some(c.name().into()));
        self.changed.insert("collation_connection", Some(c.name().into()));
    }

    /// The current database's collation is the server's to say.
    pub fn set_database(&mut self, c: Collation) {
        self.settled = OnceLock::new();
        self.changed.insert("character_set_database", Some(c.charset().name().into()));
        self.changed.insert("collation_database", Some(c.name().into()));
    }

    /// What a stored program has of its own while it runs ([`CONTEXT`]), to be given back after.
    pub fn context(&self) -> Context {
        CONTEXT.iter().map(|n| (*n, self.changed.get(n).cloned())).collect()
    }

    pub fn set_context(&mut self, before: Context) {
        self.settled = OnceLock::new();
        for (name, v) in before {
            match v {
                Some(v) => drop(self.changed.insert(name, v)),
                None => drop(self.changed.remove(name)),
            }
        }
    }

    /// The settings a definition was made with.
    pub fn set_made(&mut self, m: &crate::catalog::Made) -> Result<()> {
        self.settled = OnceLock::new();
        self.changed.insert("sql_mode", Some(m.sql_mode.clone()));
        self.changed.insert("character_set_client", Some(m.client.clone()));
        let connection = Collation::by_name(&m.connection)?;
        self.changed.insert("collation_connection", Some(connection.name().into()));
        self.changed.insert("character_set_connection", Some(connection.charset().name().into()));
        self.set_database(Collation::by_name(&m.database)?);
        Ok(())
    }

    pub fn on(&self, name: &str) -> bool {
        self.get(name) == Some("ON")
    }

    pub fn number(&self, name: &str) -> u64 {
        self.get(name).and_then(|t| t.parse().ok()).unwrap_or(0)
    }

    pub fn has_mode(&self, flag: &str) -> bool {
        self.get("sql_mode").is_some_and(|m| m.split(',').any(|f| f == flag))
    }

    /// How texts are parsed.
    pub fn parser(&self, ignore_space: bool) -> Mode {
        let mode = self.settled().1;
        Mode { ignore_space: ignore_space || mode.ignore_space, ..mode }
    }

    fn mode(&self) -> Mode {
        Mode {
            ansi_quotes: self.has_mode("ANSI_QUOTES"),
            no_backslash_escapes: self.has_mode("NO_BACKSLASH_ESCAPES"),
            pipes_as_concat: self.has_mode("PIPES_AS_CONCAT"),
            ignore_space: self.has_mode("IGNORE_SPACE"),
            high_not_precedence: self.has_mode("HIGH_NOT_PRECEDENCE"),
            real_as_float: self.has_mode("REAL_AS_FLOAT"),
            ..Mode::default()
        }
    }

    pub fn collation(&self, name: &str) -> Collation {
        self.get(name).and_then(|t| Collation::by_name(t).ok()).unwrap_or(Collation::DEFAULT)
    }

    /// `None`: as it is stored.
    pub fn charset(&self, name: &str) -> Option<Charset> {
        self.get(name).and_then(|t| Charset::by_name(t).ok())
    }

    /// What text is sent in, with the collation clients are told: SET NAMES' and the handshake's own
    /// when it is of `character_set_results`. `None`: as it is stored.
    pub fn results(&self) -> Option<Collation> {
        let cs = self.charset("character_set_results")?;
        let said = self.changed.get(RESULTS).and_then(|c| Collation::by_name(c.as_deref()?).ok());
        Some(said.unwrap_or(Collation::default_of(cs)))
    }

    fn settled(&self) -> &(Env, Mode) {
        self.settled.get_or_init(|| {
            let mut env = Env::default();
            self.apply(&mut env);
            (env, self.mode())
        })
    }

    /// The settings evaluation reads. Its clock is at 0 unless `timestamp` says what time it is.
    pub fn env(&self) -> Env {
        self.settled().0.clone()
    }

    fn apply(&self, env: &mut Env) {
        env.mode = mysql_types::env::SqlMode {
            strict: self.has_mode("STRICT_TRANS_TABLES") || self.has_mode("STRICT_ALL_TABLES"),
            no_zero_date: self.has_mode("NO_ZERO_DATE"),
            no_zero_in_date: self.has_mode("NO_ZERO_IN_DATE"),
            error_for_division_by_zero: self.has_mode("ERROR_FOR_DIVISION_BY_ZERO"),
            allow_invalid_dates: self.has_mode("ALLOW_INVALID_DATES"),
            no_unsigned_subtraction: self.has_mode("NO_UNSIGNED_SUBTRACTION"),
            pad_char_to_full_length: self.has_mode("PAD_CHAR_TO_FULL_LENGTH"),
            time_truncate_fractional: self.has_mode("TIME_TRUNCATE_FRACTIONAL"),
        };
        env.zone = self.get("time_zone").filter(|z| *z != "SYSTEM").and_then(|z| Zone::parse(z).ok()).unwrap_or_else(Zone::utc);
        if let Some(at) = self.get("timestamp").and_then(|t| t.parse::<f64>().ok()).filter(|t| *t > 0.0) {
            env.now_utc = (at * 1e6).round() as i64;
        }
        env.collation = self.collation("collation_connection");
        env.div_precision_increment = self.number("div_precision_increment") as u8;
        env.group_concat_max_len = usize::try_from(self.number("group_concat_max_len")).unwrap_or(usize::MAX);
        env.block_encryption = self.text("block_encryption_mode").ok().flatten().and_then(|m| mysql_types::env::AesMode::parse(&m)).unwrap_or_default();
        env.default_week_format = self.number("default_week_format") as u8;
        env.max_allowed_packet = self.number("max_allowed_packet") as usize;
        env.warnings.max = self.number("max_error_count") as usize;
    }
}

fn wrong_value(v: &Var, given: &str) -> Error {
    Error::new(1231, format!("Variable '{}' can't be set to the value of '{given}'", v.name))
}

/// A value for a variable, as it is kept.
fn checked(v: &Var, given: Option<String>, ty: &Type, env: &mut Env) -> Result<Option<String>> {
    let Some(given) = given else {
        return if matches!(v.kind, CharsetOrNull) { Ok(None) } else { Err(wrong_value(v, "NULL")) };
    };
    let wrong = || wrong_value(v, &given);
    let same = |a: &str| a.eq_ignore_ascii_case(&given);
    let flag = || match given.to_ascii_uppercase().as_str() {
        "ON" | "1" | "TRUE" => Some("ON"),
        "OFF" | "0" | "FALSE" => Some("OFF"),
        _ => None,
    };
    Ok(Some(match v.kind {
        Bool => flag().ok_or_else(wrong)?.to_string(),
        Int(low, high) => {
            if !ty.is_integer() {
                return Err(Error::new(1232, format!("Incorrect argument type to variable '{}'", v.name)));
            }
            let n: i128 = given.parse().map_err(|_| wrong())?;
            let kept = n.clamp(low as i128, high as i128);
            if kept != n {
                env.warn(1292, format!("Truncated incorrect {} value: '{given}'", v.name));
            }
            kept.to_string()
        }
        // None of these is long; what is kept of a client's is.
        Text if given.len() > MAX_TEXT => {
            let near: String = given.chars().take(64).collect();
            return Err(Error::new(1231, format!("Variable '{}' can't be set to the value of '{near}...'", v.name)));
        }
        Text => given,
        One(names) => match given.parse::<usize>() {
            Ok(n) => names.get(n).ok_or_else(wrong)?.to_string(),
            Err(_) => names.iter().find(|n| same(n)).ok_or_else(wrong)?.to_string(),
        },
        Charset | CharsetOrNull => {
            let c = crate::typing::charset(&given)?;
            // Characters of more than a byte in ASCII's place can't be a client's.
            if v.name == "character_set_client" && !c.is_ascii_based() {
                return Err(wrong());
            }
            c.name().to_string()
        }
        Collation => mysql_types::Collation::by_name(&given)?.name().to_string(),
        SqlMode => {
            let mode = sql_mode(&given).ok_or_else(wrong)?;
            let on = |m: &str| mode.split(',').any(|f| f == m);
            let dates = [on("NO_ZERO_DATE"), on("NO_ZERO_IN_DATE"), on("ERROR_FOR_DIVISION_BY_ZERO")];
            let strict = on("STRICT_TRANS_TABLES") || on("STRICT_ALL_TABLES");
            if dates.contains(&!strict) {
                env.warn(3135, "'NO_ZERO_DATE', 'NO_ZERO_IN_DATE' and 'ERROR_FOR_DIVISION_BY_ZERO' sql modes should be used with strict mode. They will be merged with strict mode in a future release.");
            }
            mode
        }
        Zone => {
            if same("SYSTEM") {
                "SYSTEM".to_string()
            } else {
                mysql_types::Zone::parse(&given).map_err(|_| Error::new(1298, format!("Unknown or incorrect time zone: '{given}'")))?.name()
            }
        }
        Clock => {
            let n: f64 = given.parse().map_err(|_| wrong())?;
            // The last second a TIMESTAMP can have.
            if !(0.0..=2_147_483_647.0).contains(&n) {
                return Err(wrong());
            }
            given
        }
        Taken => v.default.to_string(),
        Fixed if same(v.default) || flag() == Some(v.default) => v.default.to_string(),
        Fixed => return Err(Error::unsupported(format!("{} = {given}", v.name))),
    }))
}

/// The modes there are, in the order the server lists them.
const MODES: &[&str] = &[
    "REAL_AS_FLOAT", "PIPES_AS_CONCAT", "ANSI_QUOTES", "IGNORE_SPACE", "ONLY_FULL_GROUP_BY", "NO_UNSIGNED_SUBTRACTION",
    "NO_DIR_IN_CREATE", "ANSI", "NO_AUTO_VALUE_ON_ZERO", "NO_BACKSLASH_ESCAPES", "STRICT_TRANS_TABLES", "STRICT_ALL_TABLES",
    "NO_ZERO_IN_DATE", "NO_ZERO_DATE", "ALLOW_INVALID_DATES", "ERROR_FOR_DIVISION_BY_ZERO", "TRADITIONAL",
    "HIGH_NOT_PRECEDENCE", "NO_ENGINE_SUBSTITUTION", "PAD_CHAR_TO_FULL_LENGTH", "TIME_TRUNCATE_FRACTIONAL",
];

fn sql_mode(given: &str) -> Option<String> {
    let mut on = Vec::new();
    for m in given.split(',').map(|m| m.trim().to_ascii_uppercase()).filter(|m| !m.is_empty()) {
        match m.as_str() {
            "ANSI" => on.extend(["REAL_AS_FLOAT", "PIPES_AS_CONCAT", "ANSI_QUOTES", "IGNORE_SPACE", "ONLY_FULL_GROUP_BY", "ANSI"]),
            "TRADITIONAL" => on.extend(["STRICT_TRANS_TABLES", "STRICT_ALL_TABLES", "NO_ZERO_IN_DATE", "NO_ZERO_DATE", "ERROR_FOR_DIVISION_BY_ZERO", "TRADITIONAL", "NO_ENGINE_SUBSTITUTION"]),
            m => on.push(*MODES.iter().find(|n| **n == m)?),
        }
    }
    Some(MODES.iter().filter(|m| on.contains(m)).copied().collect::<Vec<_>>().join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &mut Vars, name: &str, to: Value) -> Result<Option<String>> {
        let ty = match &to {
            Value::Int(_) => Type::int(Kind::BigInt, false),
            _ => Type::varchar(100, mysql_types::Collation::DEFAULT),
        };
        v.set(None, name, Some((&to, &ty)), &mut Env::default())
    }

    #[test]
    fn a_session_sets_what_it_may() {
        let mut v = Vars::default();
        assert_eq!(set(&mut v, "AUTOCOMMIT", Value::Int(0)).unwrap().as_deref(), Some("OFF"));
        assert!(!v.on("autocommit"));
        assert_eq!(v.value(None, "autocommit").unwrap().0, Value::Int(0));
        assert_eq!(set(&mut v, "sql_mode", Value::str("ansi_quotes, STRICT_ALL_TABLES")).unwrap().as_deref(), Some("ANSI_QUOTES,STRICT_ALL_TABLES"));
        assert!(v.parser(false).ansi_quotes);
        set(&mut v, "character_set_connection", Value::str("latin1")).unwrap();
        assert_eq!(v.text("collation_connection").unwrap().as_deref(), Some("latin1_swedish_ci"));
        let code = |r: Result<Option<String>>| r.unwrap_err().code;
        assert_eq!(code(set(&mut v, "version", Value::Int(1))), 1238);
        assert_eq!(code(set(&mut v, "zzz", Value::Int(1))), 1193);
        assert_eq!(code(set(&mut v, "max_connections", Value::Int(1))), 1229);
        assert_eq!(code(set(&mut v, "sql_mode", Value::str("nope"))), 1231);
        assert_eq!(code(set(&mut v, "sql_auto_is_null", Value::Int(1))), 1235);
        assert_eq!(set(&mut v, "sql_auto_is_null", Value::Int(0)).unwrap().as_deref(), Some("OFF"));
        // What went to sleep comes back.
        assert_eq!(Vars::from_stored(v.to_stored()).unwrap().text("autocommit").unwrap().as_deref(), Some("OFF"));
    }

    #[test]
    fn variables_are_listed_by_name() {
        assert!(VARS.windows(2).all(|w| w[0].name < w[1].name));
    }
}
