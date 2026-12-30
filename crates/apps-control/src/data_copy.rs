//! Moving a database's data in (`POST …/environments/{env}/data/copy`, `roll apps data copy`;
//! Heroku's `pg:copy`, Fly's `fly pg import`): a Postgres database somewhere else copied into the
//! one the service is linked to. A `redis://` source is copied into the linked roll Redis
//! instead ([`crate::redis_copy`]): the source's URL decides which.
//!
//! - **Where it runs.** One-off containers of the official `postgres` image (its client tools,
//!   at the linked database's major version, pinned by digest) on the environment's network, as
//!   a job runs: none of the app's variables, metered to the service. The first looks (the
//!   target's tables, the source's extensions); the second pipes `pg_dump --no-owner --no-acl`
//!   into `psql`, so the rows never touch a fleet node's disk. It is a job (`job_…`): its output
//!   is the job's log, it's listed and canceled as one.
//! - **The source's URL** is the service's own variable (`from_var`: the `OLD_DATABASE_URL` set
//!   when moving, sealed in roll already) or a `roll://` reference read once as whoever asks
//!   (`from_secret_ref`). It reaches the container as variables only (`ROLL_COPY_SRC_*`), and the
//!   tools take it from their environment (`PGHOST`, `PGPASSWORD`…): never a command line, the
//!   job's record, the log or an error.
//! - **The target** is the linked database, signed in as a role made for this copy
//!   ([`Resources::copy_login`](crate::integrations::Resources::copy_login)): what ends it is
//!   recorded before it's made (`copy_logins`), it's dropped when the copy ends, and ended by
//!   the service's next owner should this process stop first. What it made is left to a role of the database's that is no
//!   superuser: a dump holds whatever its source's server said (a `SECURITY DEFINER` function).
//!   An environment with data of its own (`data: "branch"`) takes its branch, with the branch's
//!   own role.
//! - **Extensions** aren't restored from the dump (its `CREATE EXTENSION` is the owner's to
//!   run, and fails on one that's there): the source's are read first and made in the target by
//!   who may ([`Resources::copy_extensions`](crate::integrations::Resources::copy_extensions)),
//!   and one that can't be made refuses the copy by its name before anything is copied.
//! - **One transaction.** The restore is `BEGIN` … `COMMIT`, and `COMMIT` is only sent once
//!   `pg_dump` ended well: a copy that fails leaves the target's tables as they were. That
//!   covers failures, not a source server that lies: `pg_dump` writes the definitions the server
//!   gives it, and one that holds a `COMMIT` ends the transaction early. `psql` runs it
//!   restricted (`\restrict`, with a key made in the container), so no line of it is a
//!   meta-command.
//! - **Refused:** a target with tables in it (any schema but Postgres' own, an extension's tables
//!   not counted) unless `into_existing`; a source that is a roll database of another project
//!   the caller may not read; a source at a private address, unless the operator allows them
//!   (`ROLL_APPS_ALLOW_PRIVATE`). A source somewhere else is dialed at the address rolld checked
//!   (`PGHOSTADDR`), so a name can't answer differently inside the network.
//!
//! Volume copies aren't here yet.

use crate::integrations::{Asker, CopyLogin, DATA_COPY_USE};
use crate::logs::Stream;
use crate::model::{Job, LinkKind, RunStatus};
use crate::{Apps, Code, Error, Result};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The tools' image when the product doesn't say which matches its server: the newest, since
/// `pg_dump` reads servers as old as 9.2 but none newer than it. Pinned by digest, as roll
/// Postgres' computes are (`pg_control::config::IMAGES`, the same one; rolld's tests compare
/// them): what the source's dump is run through is never a tag that moved. Its `pg_dump` has
/// `--restrict-key` (16.10, 17.6 and 18 on), which the script needs.
pub const DEFAULT_IMAGE: &str = "postgres:18.7-alpine@sha256:ff64c9e3bdf8e2120107d3559de8db314e8305f7e38c5105903c6295876738ff";
/// How long a copy may run, and its container's size.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(12 * 3600);
pub(crate) const SIZE: (f64, u32) = (1.0, 1024);
/// Copies running at once in an environment (they're jobs, and count among its jobs too).
const MAX_PER_ENV: usize = 1;
/// The exit codes the script ends with, beside the tools' own.
pub(crate) const EXIT_NOT_EMPTY: i32 = 64;
pub(crate) const EXIT_TARGET: i32 = 65;
pub(crate) const EXIT_SOURCE: i32 = 66;
pub(crate) const EXIT_RESTORE: i32 = 67;
pub(crate) const EXIT_DUMP: i32 = 68;
const EXIT_EXTENSION: i32 = 69;
const EXIT_TOOLS: i32 = 70;
/// A source that can't be followed (`follow`): its `wal_level`, its version, a table with no
/// replica identity, a publication it couldn't make or that isn't there, a slot it couldn't make.
pub(crate) const EXIT_FOLLOW: i32 = 71;
/// A cutover's wait for the target to catch up ran out, or the source's slot is gone.
pub(crate) const EXIT_LAG: i32 = 72;
/// The source's slot or publication couldn't be dropped.
pub(crate) const EXIT_DROP: i32 = 73;
/// What starts the script's own result lines.
pub(crate) const MARK: &str = "roll-copy:";
/// The most extensions of a source a copy makes.
const MAX_EXTENSIONS: usize = 64;

/// The source's extensions but `plpgsql`, each with its schema (both as hex: a name is whatever
/// the source's server says) and how many objects that aren't an extension's share that schema
/// (tables, views, sequences, routines, types, operators). No `"`, `$` or backtick: it sits in
/// the script's double quotes.
const EXTENSIONS_SQL: &str = "select encode(convert_to(e.extname, 'UTF8'), 'hex'), encode(convert_to(n.nspname, 'UTF8'), 'hex'), \
(select count(*) from pg_catalog.pg_class c where c.relnamespace = n.oid and c.relkind in ('r', 'p', 'v', 'm', 'f', 'S') and not exists (select 1 from pg_catalog.pg_depend d where d.classid = 'pg_catalog.pg_class'::regclass and d.objid = c.oid and (d.deptype = 'e' or (c.relkind = 'S' and d.deptype in ('a', 'i'))))) \
+ (select count(*) from pg_catalog.pg_proc p where p.pronamespace = n.oid and not exists (select 1 from pg_catalog.pg_depend d where d.classid = 'pg_catalog.pg_proc'::regclass and d.objid = p.oid and d.deptype = 'e')) \
+ (select count(*) from pg_catalog.pg_type t where t.typnamespace = n.oid and t.typtype in ('b', 'd', 'e', 'r') and not exists (select 1 from pg_catalog.pg_type el where el.typarray = t.oid) and not exists (select 1 from pg_catalog.pg_depend d where d.classid = 'pg_catalog.pg_type'::regclass and d.objid = t.oid and d.deptype = 'e')) \
+ (select count(*) from pg_catalog.pg_operator o where o.oprnamespace = n.oid and not exists (select 1 from pg_catalog.pg_depend d where d.classid = 'pg_catalog.pg_operator'::regclass and d.objid = o.oid and d.deptype = 'e')) \
from pg_catalog.pg_extension e join pg_catalog.pg_namespace n on n.oid = e.extnamespace where e.extname <> 'plpgsql' order by 1 limit 65";

/// A followed copy's tables that `UPDATE` and `DELETE` would fail on once a publication for all
/// tables names them: ordinary, logged and not an extension's, with no replica identity (none
/// set, or the default with no primary key).
macro_rules! no_identity {
    () => {
        "c.relkind = 'r' and c.relpersistence = 'p' and n.nspname not in ('pg_catalog', 'information_schema') and n.nspname !~ '^pg_' \
and not exists (select 1 from pg_catalog.pg_depend d where d.classid = 'pg_catalog.pg_class'::regclass and d.objid = c.oid and d.deptype = 'e') \
and (c.relreplident = 'n' or (c.relreplident = 'd' and not exists (select 1 from pg_catalog.pg_index i where i.indrelid = c.oid and i.indisprimary)))"
    };
}

/// What a follow's look reads from the source, one line: its `wal_level`, its version, whether
/// the publication it was given is there (`-` when none was), how many tables have no replica
/// identity, and up to three of their names (hex, `,` between; `-` for none). The publication's
/// name is a plain one rolld checked, in the script's variable.
const FOLLOW_SQL: &str = concat!(
    "select current_setting('wal_level'), current_setting('server_version_num'), \
case when '$ROLL_COPY_PUBLICATION' = '' then '-' when exists (select 1 from pg_catalog.pg_publication where pubname = '$ROLL_COPY_PUBLICATION') then 'yes' else 'no' end, \
(select count(*) from pg_catalog.pg_class c join pg_catalog.pg_namespace n on n.oid = c.relnamespace where ",
    no_identity!(),
    "), coalesce((select string_agg(encode(convert_to(x, 'UTF8'), 'hex'), ',') from (select n.nspname || '.' || c.relname as x from pg_catalog.pg_class c join pg_catalog.pg_namespace n on n.oid = c.relnamespace where ",
    no_identity!(),
    " order by 1 limit 3) s), '-')"
);

/// The source's next transaction id (32 bits, from `age`, which reads it without taking one), or
/// `busy` when a transaction holds one (`txid_current_snapshot`'s in-progress list, or an id
/// past its `xmax`), then its WAL position, read after both. Every write takes a transaction id,
/// and the server's own WAL (a checkpoint, the standby snapshot the background writer logs about
/// 10 s after the last write, hint bits' full pages) doesn't: a cutover's quiet check compares
/// this, and the position only when something was busy. `txid_*` works from 10 on.
const XID_SQL: &str = "select case when (select count(*) from pg_catalog.txid_snapshot_xip(s)) = 0 \
and pg_catalog.txid_snapshot_xmax(s) % 4294967296 = (pg_catalog.age('3'::xid)::bigint + 4294967299) % 4294967296 \
then ((pg_catalog.age('3'::xid)::bigint + 4294967299) % 4294967296)::text else 'busy' end, pg_catalog.pg_current_wal_lsn() \
from (select pg_catalog.txid_current_snapshot() s) x";

/// The source's sequences that were ever used, with their `last_value` (names as hex), for a
/// cutover to set in the target. One the source's role can't read has no `last_value` here.
const SEQUENCES_SQL: &str = "select encode(convert_to(schemaname, 'UTF8'), 'hex'), encode(convert_to(sequencename, 'UTF8'), 'hex'), last_value from pg_catalog.pg_sequences where last_value is not null order by 1, 2 limit 10001";

/// What the containers run (`{extensions}`: [`EXTENSIONS_SQL`]). Each side's connection is in
/// its environment (`src`, `dst`: exported in a subshell, so nothing of it is ever an argument).
///
/// - `ROLL_COPY_STEP=look`: the target is checked, then the source's extensions are said, each
///   line with the run's own word (`ROLL_COPY_NONCE`), which nothing a server prints can know.
/// - Otherwise the copy: the target is checked again, the extensions left to the copy's own
///   login are made (`ROLL_COPY_EXTENSIONS`, lines of `name schema`), then the dump is piped into
///   one transaction. The dump has no extensions (`--exclude-extension`, or before `pg_dump` 17
///   only `plpgsql`, which it never writes) and none of the schemas made with them
///   (`ROLL_COPY_SKIP_SCHEMAS`). `pg_dump` wraps it in `\restrict <key>` … `\unrestrict <key>`
///   with a key made here, so `psql` runs no meta-command the source's server wrote into it.
///
/// `psql -e` echoes each statement and prints its tag; the filter keeps a line a table (`COPY n`
/// after its `COPY … FROM stdin`) and the totals. A restore that failed is said before a dump
/// that did: `pg_dump` dies of the closed pipe then.
///
/// A copy that follows its source (`ROLL_COPY_FOLLOW=1`, `crate::data_follow`):
/// - the look also reads [`FOLLOW_SQL`];
/// - the copy makes the publication (`ROLL_COPY_MAKE_PUBLICATION=1`), then the slot over a
///   replication connection with its snapshot exported, and keeps that connection open and idle
///   while `pg_dump --snapshot` reads at it: the dump has every change before the slot's start,
///   and the slot every one after;
/// - `ROLL_COPY_STEP=drain` (a cutover's; no target) waits until the slot has confirmed the
///   source's position as it was when the step began (`ROLL_COPY_WAIT` seconds at most), then
///   says the source's sequences ([`SEQUENCES_SQL`]), and its next transaction id as it was
///   then ([`XID_SQL`]);
/// - `ROLL_COPY_STEP=lsn` (a cutover's, after the drain; no target) says the source's position
///   and next transaction id now: no transaction may have started since the drain;
/// - `ROLL_COPY_STEP=drop` (no target) drops the slot (ending its sender first) and the
///   publication the copy made.
const SCRIPT: &str = r#"set -u
side() (
  p=$1; shift
  eval "export PGHOST=\"\$ROLL_COPY_${p}_HOST\" PGPORT=\"\$ROLL_COPY_${p}_PORT\" PGUSER=\"\$ROLL_COPY_${p}_USER\" PGPASSWORD=\"\$ROLL_COPY_${p}_PASSWORD\" PGDATABASE=\"\$ROLL_COPY_${p}_DATABASE\" PGSSLMODE=\"\$ROLL_COPY_${p}_SSLMODE\" PGCHANNELBINDING=\"\$ROLL_COPY_${p}_CHANNELBINDING\" PGOPTIONS=\"\$ROLL_COPY_${p}_OPTIONS\""
  eval "a=\"\$ROLL_COPY_${p}_HOSTADDR\""
  if [ -n "$a" ]; then export PGHOSTADDR="$a"; fi
  exec "$@"
)
src() { side SRC "$@"; }
dst() { side DST "$@"; }
export PGCONNECT_TIMEOUT=20 PGAPPNAME=roll-data-copy
if [ "$ROLL_COPY_STEP" = drain ]; then
  r=$(src psql -X -At -F ' ' -v ON_ERROR_STOP=1 -c "{xid}") || { echo "roll-copy: failed at=source"; exit 66; }
  x=${r%% *}; l=${r#* }
  case "$x" in busy) ;; ''|*[!0-9]*) echo "roll-copy: failed at=source"; exit 66 ;; esac
  case "$l" in ''|*[!0-9A-F/]*) echo "roll-copy: failed at=source"; exit 66 ;; esac
  i=0
  while :; do
    c=$(src psql -X -At -v ON_ERROR_STOP=1 -c "select (confirmed_flush_lsn >= '$l')::text from pg_catalog.pg_replication_slots where slot_name = '$ROLL_COPY_SLOT'") || { echo "roll-copy: failed at=source"; exit 66; }
    if [ "$c" = true ]; then break; fi
    if [ -z "$c" ]; then echo "roll-copy: failed at=noslot"; exit 72; fi
    i=$((i + 1))
    if [ "$i" -gt "$ROLL_COPY_WAIT" ]; then echo "roll-copy: failed at=lag"; exit 72; fi
    sleep 1
  done
  echo "roll-copy: caught $ROLL_COPY_NONCE $l $i"
  echo "roll-copy: xid $ROLL_COPY_NONCE $x"
  q=$(mktemp)
  src psql -X -At -F ' ' -v ON_ERROR_STOP=1 -c "{sequences}" > "$q" || { echo "roll-copy: failed at=source"; exit 66; }
  while read -r s n v; do echo "roll-copy: seq $ROLL_COPY_NONCE $s $n $v"; done < "$q"
  echo "roll-copy: drained $ROLL_COPY_NONCE"
  exit 0
fi
if [ "$ROLL_COPY_STEP" = lsn ]; then
  r=$(src psql -X -At -F ' ' -v ON_ERROR_STOP=1 -c "{xid}") || { echo "roll-copy: failed at=source"; exit 66; }
  x=${r%% *}; l=${r#* }
  case "$x" in busy) ;; ''|*[!0-9]*) echo "roll-copy: failed at=source"; exit 66 ;; esac
  case "$l" in ''|*[!0-9A-F/]*) echo "roll-copy: failed at=source"; exit 66 ;; esac
  echo "roll-copy: lsn $ROLL_COPY_NONCE $l $x"
  exit 0
fi
if [ "$ROLL_COPY_STEP" = drop ]; then
  i=0
  while :; do
    a=$(src psql -X -At -v ON_ERROR_STOP=1 -c "select coalesce((select coalesce(active_pid::text, 'idle') from pg_catalog.pg_replication_slots where slot_name = '$ROLL_COPY_SLOT'), 'gone')") || { echo "roll-copy: failed at=source"; exit 66; }
    case "$a" in
      gone) break ;;
      idle) src psql -X -q -c "select pg_catalog.pg_drop_replication_slot('$ROLL_COPY_SLOT')" > /dev/null ;;
      *[!0-9]*) echo "roll-copy: failed at=source"; exit 66 ;;
      *) src psql -X -q -c "select pg_catalog.pg_terminate_backend($a)" > /dev/null ;;
    esac
    i=$((i + 1))
    if [ "$i" -gt 30 ]; then echo "roll-copy: failed at=slot"; exit 73; fi
    sleep 1
  done
  echo "roll-copy: dropped $ROLL_COPY_NONCE slot"
  if [ "$ROLL_COPY_MAKE_PUBLICATION" = 1 ]; then
    src psql -X -q -v ON_ERROR_STOP=1 -c "drop publication if exists $ROLL_COPY_PUBLICATION" || { echo "roll-copy: failed at=publication"; exit 73; }
    echo "roll-copy: dropped $ROLL_COPY_NONCE publication"
  fi
  exit 0
fi
n=$(dst psql -X -At -v ON_ERROR_STOP=1 -c "select count(*) from pg_catalog.pg_class c join pg_catalog.pg_namespace n on n.oid = c.relnamespace where c.relkind in ('r', 'p') and n.nspname not in ('pg_catalog', 'information_schema') and n.nspname !~ '^pg_(toast|temp)' and not exists (select 1 from pg_catalog.pg_depend d where d.classid = 'pg_catalog.pg_class'::regclass and d.objid = c.oid and d.deptype = 'e')") || { echo "roll-copy: failed at=target"; exit 65; }
if [ "$n" != 0 ] && [ "$ROLL_COPY_INTO_EXISTING" != 1 ]; then echo "roll-copy: refused tables=$n"; exit 64; fi
if [ "$ROLL_COPY_STEP" = look ]; then
  x=$(src psql -X -At -F ' ' -v ON_ERROR_STOP=1 -c "{extensions}") || { echo "roll-copy: failed at=source"; exit 66; }
  printf '%s\n' "$x" | while read -r e s o; do
    if [ -n "$e" ]; then echo "roll-copy: extension $ROLL_COPY_NONCE $e $s $o"; fi
  done
  if [ "$ROLL_COPY_FOLLOW" = 1 ]; then
    f=$(src psql -X -At -F ' ' -v ON_ERROR_STOP=1 -c "{follow}") || { echo "roll-copy: failed at=source"; exit 66; }
    echo "roll-copy: follow $ROLL_COPY_NONCE $f"
  fi
  echo "roll-copy: looked $ROLL_COPY_NONCE"
  exit 0
fi
src psql -X -At -c "select 1" > /dev/null || { echo "roll-copy: failed at=source"; exit 66; }
if pg_dump --help | grep -q -- --restrict-key; then :; else echo "roll-copy: failed at=tools"; exit 70; fi
if pg_dump --help | grep -q -- --exclude-extension; then x='--exclude-extension=*'; else x='--extension=plpgsql'; fi
printf '%s\n' "$ROLL_COPY_EXTENSIONS" | while read -r e s; do
  if [ -z "$e" ]; then continue; fi
  case "$s" in
    pg_catalog) q="create extension if not exists \"$e\" cascade" ;;
    public) q="create extension if not exists \"$e\" with schema public cascade" ;;
    *) q="create schema if not exists \"$s\"; create extension if not exists \"$e\" with schema \"$s\" cascade" ;;
  esac
  dst psql -X -q -v ON_ERROR_STOP=1 -c "$q" || { echo "roll-copy: failed at=extension name=$e"; exit 69; }
done || exit 69
k=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')
set --
for s in $ROLL_COPY_SKIP_SCHEMAS; do set -- "$@" "--exclude-schema=\"$s\""; done
t=$(mktemp -d)
if [ "$ROLL_COPY_FOLLOW" = 1 ]; then
  if [ "$ROLL_COPY_MAKE_PUBLICATION" = 1 ]; then
    src psql -X -q -v ON_ERROR_STOP=1 -c "create publication $ROLL_COPY_PUBLICATION for all tables" || { echo "roll-copy: failed at=publication"; exit 71; }
  fi
  mkfifo "$t/repl"
  src psql "replication=database" -X -At -v ON_ERROR_STOP=1 < "$t/repl" > "$t/slot" &
  rp=$!
  exec 3> "$t/repl"
  echo "CREATE_REPLICATION_SLOT $ROLL_COPY_SLOT LOGICAL pgoutput EXPORT_SNAPSHOT;" >&3
  while [ ! -s "$t/slot" ] && kill -0 "$rp" 2> /dev/null; do sleep 0.2; done
  snap=$(cut -d '|' -f 3 "$t/slot")
  case "$snap" in ''|*[!0-9A-F-]*) echo "roll-copy: failed at=slot"; exit 71 ;; esac
  echo "roll-copy: slot $ROLL_COPY_NONCE $(cut -d '|' -f 2 "$t/slot")"
  set -- "$@" "--snapshot=$snap"
fi
{
  echo "BEGIN;"
  src pg_dump --no-owner --no-acl --no-subscriptions --no-publications "$x" --restrict-key="$k" "$@"
  s=$?
  echo "$s" > "$t/dump"
  if [ "$s" = 0 ]; then echo "COMMIT;"; fi
} | {
  dst psql -X -e -v ON_ERROR_STOP=1
  echo "$?" > "$t/restore"
} | awk -v out="$t/total" '
  /^COPY [^ ]+ .*FROM stdin;$/ { table = $2; next }
  /^COPY [0-9]+$/ { if (table != "") { printf "%s: %d rows\n", table, $2; fflush(); tables++; rows += $2; table = "" } next }
  END { printf "tables=%d rows=%d\n", tables, rows > out }
'
if [ "$ROLL_COPY_FOLLOW" = 1 ]; then exec 3>&-; wait "$rp"; fi
d=$(cat "$t/dump" 2> /dev/null || echo 1)
r=$(cat "$t/restore" 2> /dev/null || echo 1)
if [ "$r" != 0 ]; then echo "roll-copy: failed at=restore"; exit 67; fi
if [ "$d" != 0 ]; then echo "roll-copy: failed at=dump"; exit 68; fi
echo "roll-copy: ok $(cat "$t/total")"
"#;

/// How long a followed copy's subscription may take to be made.
const SUBSCRIBE: std::time::Duration = std::time::Duration::from_secs(300);

/// What a copy's task holds in this process (its cancel, its place among the environment's jobs,
/// the environment's one copy), let go when it's dropped: when the task ends, however it ends.
struct Held(Arc<Apps>, String);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.cancels.lock().remove(&self.1);
        self.0.running_jobs.lock().remove(&self.1);
        self.0.copies.lock().remove(&self.1);
    }
}

/// The containers' script, its SQL in place.
pub(crate) fn script() -> String {
    SCRIPT.replace("{extensions}", EXTENSIONS_SQL).replace("{follow}", FOLLOW_SQL).replace("{sequences}", SEQUENCES_SQL).replace("{xid}", XID_SQL)
}

/// One of the source's extensions, as the look said it.
#[derive(Debug, PartialEq)]
struct Extension {
    name: String,
    schema: String,
    /// Objects of the source's own in that schema.
    shared: u64,
}

/// A name written as it is into a statement and a line of the log: letters, digits, `_` (and
/// `-` in an extension's, `uuid-ossp`), nothing to quote or escape.
fn plain(name: &str, dash: bool) -> bool {
    !name.is_empty() && name.len() <= 63 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || (dash && b == b'-'))
}

/// The look's lines, read: the source's extensions, or why the copy stops. Only lines with the
/// run's own word count. A name that isn't [`plain`] is refused, never shown.
fn extensions(lines: &[String], nonce: &str) -> std::result::Result<Vec<Extension>, String> {
    let unhex = |h: &str| -> Option<String> {
        let b = h.as_bytes();
        (b.len().is_multiple_of(2) && b.len() <= 512).then_some(())?;
        String::from_utf8(b.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok()).collect::<Option<Vec<u8>>>()?).ok()
    };
    if !lines.iter().any(|l| l.strip_prefix(MARK).is_some_and(|r| r.trim() == format!("looked {nonce}"))) {
        return Err("the source's extensions couldn't be read".into());
    }
    let mut out = Vec::new();
    for l in lines {
        let Some(rest) = l.strip_prefix(MARK).and_then(|r| r.trim().strip_prefix("extension ")).and_then(|r| r.strip_prefix(nonce)) else { continue };
        let mut w = rest.split_whitespace();
        let read = (|| Some(Extension { name: unhex(w.next()?)?, schema: unhex(w.next()?)?, shared: w.next()?.parse().ok()? }))();
        match read {
            Some(e) if plain(&e.name, true) && plain(&e.schema, false) && (!e.schema.starts_with("pg_") || e.schema == "pg_catalog") => out.push(e),
            _ => return Err("the source has an extension whose name, or whose schema's, a copy doesn't make (other than letters, digits, _ and -)".into()),
        }
    }
    if out.len() > MAX_EXTENSIONS {
        return Err(format!("the source has more than {MAX_EXTENSIONS} extensions"));
    }
    Ok(out)
}

/// An environment's slot for one copy, held from before anything is made for it until its job
/// has one: gone with this.
pub(crate) struct Slot(Arc<Apps>, String);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.running_jobs.lock().remove(&self.1);
    }
}

/// One side's connection, as libpq's variables take it. Its `Debug` shows no part of it.
#[derive(Clone, PartialEq)]
pub(crate) struct Conn {
    host: String,
    /// The address to dial instead of resolving `host` (which stays the name TLS and the
    /// server see).
    pub(crate) hostaddr: String,
    port: u16,
    user: String,
    pub(crate) password: String,
    database: String,
    sslmode: String,
    channel_binding: String,
    options: String,
}

impl std::fmt::Debug for Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Conn(<redacted>)")
    }
}

impl Conn {
    /// A `postgres://` URL's parts. `what` names the side in an error, which never holds any of
    /// the URL (an unknown parameter's name can be a slice of a password with a `?` in it). A
    /// parameter given twice is refused: what's checked and what connects read the same one.
    pub(crate) fn parse(url: &url::Url, what: &str) -> Result<Conn> {
        let bad = |why: &str| Error::BadRequest(format!("{what} {why}"));
        if !matches!(url.scheme(), "postgres" | "postgresql") {
            return Err(bad("isn't a postgres:// or redis:// URL"));
        }
        let dec = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8().map(|c| c.into_owned()).map_err(|_| bad("has a part that isn't UTF-8"));
        let host = url.host_str().map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string()).filter(|h| !h.is_empty() && !h.contains(',')).ok_or_else(|| bad("names no host"))?;
        let user = dec(url.username())?;
        if user.is_empty() {
            return Err(bad("names no user"));
        }
        let database = match dec(url.path().trim_start_matches('/'))? {
            d if d.is_empty() => user.clone(),
            d => d,
        };
        let mut c = Conn { host, hostaddr: String::new(), port: url.port().unwrap_or(5432), password: url.password().map(dec).transpose()?.unwrap_or_default(), user, database, sslmode: "prefer".into(), channel_binding: "prefer".into(), options: String::new() };
        // What the tools read from their environment. Anything else (a `host` or `hostaddr` that
        // would name another server, a file on the container's disk) is refused by its name.
        let mut seen = std::collections::HashSet::new();
        for (k, v) in url.query_pairs() {
            if !seen.insert(k.clone()) {
                return Err(bad("has a parameter more than once"));
            }
            let one_of = |allowed: &[&str]| allowed.contains(&v.as_ref()).then(|| v.to_string()).ok_or_else(|| bad(&format!("has a {k} that isn't one of {}", allowed.join(", "))));
            match k.as_ref() {
                "sslmode" => c.sslmode = one_of(&["disable", "allow", "prefer", "require", "verify-ca", "verify-full"])?,
                "channel_binding" => c.channel_binding = one_of(&["disable", "prefer", "require"])?,
                "options" => c.options = v.into_owned(),
                _ => return Err(bad("has a parameter a copy doesn't take: sslmode, channel_binding and options are")),
            }
        }
        if [&c.host, &c.user, &c.password, &c.database, &c.options].iter().any(|p| p.contains('\0') || p.contains('\n')) {
            return Err(bad("has a part with a line break in it"));
        }
        Ok(c)
    }

    /// As the container's variables, under `ROLL_COPY_<side>_`. `ADDRESS` is the host and port
    /// in one (nothing reads it in the container): where the runtime sees which of this node's
    /// link relays the container needs on its network (`runtime::links::ports`).
    /// As a followed copy's subscription dials it, from the target's server.
    pub(crate) fn follow_source(&self) -> crate::integrations::FollowSource {
        crate::integrations::FollowSource {
            host: self.host.clone(),
            hostaddr: self.hostaddr.clone(),
            port: self.port,
            user: self.user.clone(),
            password: self.password.clone(),
            database: self.database.clone(),
            sslmode: self.sslmode.clone(),
            channel_binding: self.channel_binding.clone(),
            options: self.options.clone(),
            allow_private: false,
        }
    }

    pub(crate) fn vars(&self, side: &str) -> Vec<(String, String)> {
        [
            ("ADDRESS", format!("{}:{}", self.host, self.port)),
            ("HOST", self.host.clone()),
            ("HOSTADDR", self.hostaddr.clone()),
            ("PORT", self.port.to_string()),
            ("USER", self.user.clone()),
            ("PASSWORD", self.password.clone()),
            ("DATABASE", self.database.clone()),
            ("SSLMODE", self.sslmode.clone()),
            ("CHANNELBINDING", self.channel_binding.clone()),
            ("OPTIONS", self.options.clone()),
        ]
        .into_iter()
        .map(|(k, v)| (format!("ROLL_COPY_{side}_{k}"), v))
        .collect()
    }
}

/// What a copy was asked for: where the source's URL is, never the URL.
pub(crate) enum Source {
    Var(String),
    Ref(String),
}

impl Apps {
    /// `POST …/environments/{env}/data/copy`: the copy started, as the job it runs as.
    pub async fn start_data_copy(self: &Arc<Self>, service: &str, env: &str, body: Value, who: Asker<'_>, grants: [Option<&roll_auth::Grant>; 2]) -> Result<Job> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["from_var", "from_secret_ref", "into_existing", "link", "follow", "publication"])?;
        let text = |k: &str| match o.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.trim().is_empty() && s.len() <= 512 => Ok(Some(s.trim().to_string())),
            Some(_) => Err(Error::BadRequest(format!("{k} is a name"))),
        };
        let from = match (text("from_var")?, text("from_secret_ref")?) {
            (Some(v), None) => Source::Var(v),
            (None, Some(r)) if matches!(roll_secrets_ref::Reference::parse(&r), Ok(Some(_))) => Source::Ref(r),
            (None, Some(_)) => return Err(Error::BadRequest("from_secret_ref is a roll:// reference (roll://production/OLD_DATABASE_URL)".into())),
            _ => return Err(Error::BadRequest("one of from_var (a variable of this environment that holds the source's URL) and from_secret_ref (a roll:// reference to it)".into())),
        };
        let flag = |k: &str| match o.get(k) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(Error::BadRequest(format!("{k} is a boolean"))),
        };
        let (into_existing, follow) = (flag("into_existing")?, flag("follow")?);
        // A publication of the user's own on the source (one the source's role may not make).
        let publication = text("publication")?;
        match (&publication, follow) {
            (Some(_), false) => return Err(Error::BadRequest("publication is for a copy that follows its source (follow)".into())),
            (Some(p), true) if !crate::data_follow::plain_name(p) => return Err(Error::BadRequest("publication is a publication's name: lowercase letters, digits and _".into())),
            _ => {}
        }
        self.refuse_capped(service)?;
        self.refuse_paused(service, env).await?;
        let (svc, row) = self.service_env(service, env).await?;
        if row.ephemeral {
            return Err(Error::BadRequest(format!("{env} is a preview: its data is a branch roll previews makes, never a copy's target")));
        }
        // A preview's environment a person kept is still the preview's: the restore's rule, by the
        // `pv-` name and the preview's trust, not by `ephemeral` ("Templates in previews").
        if env.starts_with("pv-") && self.preview_untrusted(&svc.project, env).await? {
            return Err(Error::Forbidden(format!("{env} may run code from outside the repo: nothing is copied into it (its code would read the data)")));
        }
        // Its network has no route out, and the tools' image isn't the environment's.
        if row.egress.closed() {
            return Err(Error::BadRequest(format!("{env} is closed (egress roll): nothing in it reaches a database outside roll")));
        }
        let live = self.load_live(service, env).await?;
        let Some(tpl) = live.template() else { return Err(Error::Refused(Code::NotDeployed, format!("nothing is deployed in {env} yet: a copy runs on its network"))) };

        // The target: the service's Postgres or Redis link (the one named, when it has several),
        // as the source's URL says which. One of them first, before the source is read.
        let (sid, e) = (service.to_string(), env.to_string());
        let (links, own_data, branches) = self.db(move |s| Ok((s.links_minted(&sid)?, s.env_data(&sid, &e)?, s.env_branches(&sid, &e)?))).await?;
        let want = text("link")?;
        let of = |kind: LinkKind| links.iter().filter(|l| l.0 == kind && want.as_ref().is_none_or(|w| l.1 == *w)).cloned().collect::<Vec<_>>();
        let not_linked = |kind: &str, how: &str| Error::BadRequest(format!("{} isn't linked to {kind}{}: roll apps link {how} -s {}", svc.name, if want.is_some() { " of that name" } else { "" }, svc.name));
        if of(LinkKind::Postgres).is_empty() && of(LinkKind::Redis).is_empty() {
            return Err(not_linked("a Postgres database or a Redis", "postgres|redis <database>"));
        }

        // The source's URL, read where it's kept; from here on it's only ever a `Conn`.
        let (url, vars) = self.copy_source(&svc, &row, &from, who).await?;
        if matches!(url.scheme(), "redis" | "rediss") {
            if follow {
                return Err(Error::BadRequest("follow is for a Postgres source: a Redis copy copies its keys once".into()));
            }
            let redis = of(LinkKind::Redis);
            return self.start_redis_copy(&svc, &row, &live, &tpl.deployment, &from, &url, redis, own_data, branches, into_existing).await;
        }
        let mut pg = of(LinkKind::Postgres);
        let (target_ref, minted) = match pg.len() {
            0 => return Err(not_linked("a Postgres database", "postgres <database>")),
            1 => pg.pop().map(|l| (l.1, l.3)).expect("one"),
            _ => return Err(Error::BadRequest(format!("{} is linked to {}: say which with link", svc.name, pg.iter().map(|l| l.1.as_str()).collect::<Vec<_>>().join(", ")))),
        };
        let mut source = Conn::parse(&url, "the source")?;
        // How a follow's subscription dials it (the target's server, not a container).
        let mut dial = source.clone();
        let roll_db = self.deps.resources.roll_database(&url).await;
        if let Some(db) = &roll_db {
            if *db == target_ref {
                return Err(Error::BadRequest("the source is the database it would copy into".into()));
            }
            self.may_read_database(&svc.project, db, grants)?;
        }
        let reach = roll_db.is_some() || self.cfg.allow_private;
        if reach {
            // One of roll's own, or the operator allows private addresses (local development):
            // a database on this host's loopback is reached as a link's is.
            let reached = url::Url::parse(&self.deps.runtime.reach(url.as_str())).map_err(|_| Error::Internal("the source's address couldn't be rewritten for the container".into()))?;
            source = Conn::parse(&reached, "the source")?;
        } else {
            source.hostaddr = public_address(&url).await?;
            dial.hostaddr = source.hostaddr.clone();
        }
        let branch = branches.into_iter().find(|(k, r, _)| *k == LinkKind::Postgres && *r == target_ref).map(|(_, _, m)| m);
        if own_data && branch.is_none() {
            return Err(Error::Refused(Code::NotDeployed, format!("{env} has data of its own and no branch of {target_ref} yet: deploy it first")));
        }
        // Its subscription dials the source over TLS, always (pg-control's `subscriptions::sslmode`).
        if follow && dial.sslmode == "disable" {
            return Err(Error::BadRequest("a copy that follows its source never dials it with sslmode=disable: the source's data and password would cross the internet in the clear".into()));
        }
        if follow && own_data {
            return Err(Error::BadRequest(format!("{env} has data of its own: a copy that follows its source copies into the linked database itself, from another environment")));
        }
        // A follow holds the environment's copy until it's cut over or canceled.
        if let Some(id) = self.follows_in(service, env).await? {
            return Err(Error::Refused(Code::LimitReached, format!("copy {id} follows its source in {env}: cut it over or cancel it first (roll apps data copy --cutover {id}, --cancel {id})")));
        }
        let follow = follow.then(|| {
            let name = format!("roll_copy_{}", crate::model::random(12));
            let kept = crate::data_follow::Kept { url: url.to_string(), hostaddr: dial.hostaddr.clone(), reach };
            crate::data_follow::FollowPlan { publication: publication.clone().unwrap_or_else(|| name.clone()), make: publication.is_none(), name, kept: serde_json::to_string(&kept).expect("JSON"), dial: crate::integrations::FollowSource { allow_private: self.cfg.allow_private, ..dial.follow_source() } }
        });

        // One copy at a time, its slot taken before anything is made for it (a second request
        // makes no role to refuse with).
        let slot = self.copy_slot(service, env)?;

        // The target's login: a role of the copy's own, or the branch's.
        let login = match own_data {
            true => None,
            false => {
                // Who the app signs in to this database as (a role roll secrets manages, in a
                // variable of its own): the copy's end lets them change what it made. A variable
                // points at this database when it names the place the link's own URL does, both
                // read as the container reaches them. The variables already are (roll's own were
                // rewritten when they were resolved); only the link's URL is reached here. Never
                // a variable's: reaching serves the loopback port it names.
                let at = |u: &str| url::Url::parse(u.trim()).ok().and_then(|u| Conn::parse(&u, "a variable").ok());
                let link = self.link_values(&svc, LinkKind::Postgres, &target_ref, env, minted.clone()).await.ok().and_then(|v| v.into_iter().find(|(k, _)| k == "DATABASE_URL")).and_then(|(_, u)| at(&self.deps.runtime.reach(&u)));
                let mut app_roles: Vec<String> = Vec::new();
                for c in vars.iter().flatten().filter_map(|(_, v)| at(v)) {
                    if link.as_ref().is_some_and(|l| (&l.host, l.port, &l.database, &l.options) == (&c.host, c.port, &c.database, &c.options)) && !app_roles.contains(&c.user) {
                        app_roles.push(c.user);
                    }
                }
                // What ends its role is recorded before the role exists: from here it's ended
                // by this copy, or by whoever finds the record after this process.
                let reserved = self.deps.resources.copy_login_reserve(LinkKind::Postgres, &target_ref, &app_roles).await.map_err(|e| Error::Conflict(format!("postgres {target_ref}: a login for the copy couldn't be made: {e:#}")))?;
                match reserved {
                    None => None,
                    Some(kept) => {
                        self.copy_logins.lock().insert(kept.clone());
                        let (sid, r, k) = (svc.id.clone(), target_ref.clone(), kept.clone());
                        if let Err(e) = self.db(move |s| s.add_copy_login(&sid, LinkKind::Postgres, &r, &k)).await {
                            self.copy_logins.lock().remove(&kept);
                            return Err(e);
                        }
                        match self.deps.resources.copy_login(LinkKind::Postgres, &target_ref, &kept, TIMEOUT.as_secs() / 60 + 30).await {
                            Ok(l) => Some(CopyLogin { kept, ..l }),
                            Err(e) => {
                                // Made or not: its end takes either.
                                self.end_copy_login(&svc.id, &target_ref, &kept).await;
                                return Err(Error::Conflict(format!("postgres {target_ref}: a login for the copy couldn't be made: {e:#}")));
                            }
                        }
                    }
                }
            }
        };
        let kept = login.as_ref().map(|l| l.kept.clone());
        let started = self.copy_job(&svc, &row, &live, &tpl.deployment, &from, &target_ref, source, login, branch, minted, into_existing, follow, slot).await;
        if started.is_err()
            && let Some(kept) = &kept
        {
            self.end_copy_login(&svc.id, &target_ref, kept).await;
        }
        started
    }

    /// One copy at a time in an environment: its slot, taken under the lock that counts the
    /// environment's jobs.
    pub(crate) fn copy_slot(self: &Arc<Self>, service: &str, env: &str) -> Result<Slot> {
        let key = crate::env_key(service, env);
        let slot = Slot(self.clone(), format!("copy:{}", crate::model::random(12)));
        let mut running = self.running_jobs.lock();
        let copies = self.copies.lock();
        if running.iter().filter(|(id, k)| **k == key && (copies.contains(*id) || id.starts_with("copy:"))).count() >= MAX_PER_ENV {
            // Never this slot's own name: it isn't in yet, so its drop removes nothing.
            return Err(Error::Refused(Code::LimitReached, format!("a copy is already running in {env}: wait for it to end or cancel it (roll apps jobs)")));
        }
        running.insert(slot.1.clone(), key);
        drop((running, copies));
        Ok(slot)
    }

    /// A copy's login ended and forgotten. One that can't be ended now (the product away) stays
    /// recorded, for [`Self::retry_copy_logins`].
    async fn end_copy_login(self: &Arc<Self>, service: &str, target_ref: &str, kept: &str) {
        let ended = self.deps.resources.end_copy_login(LinkKind::Postgres, target_ref, kept).await;
        match ended {
            Ok(()) => {
                let (r, k) = (target_ref.to_string(), kept.to_string());
                let _ = self.db(move |s| s.forget_copy_login(LinkKind::Postgres, &r, &k)).await;
            }
            // Its password stops working at its `VALID UNTIL`; the role itself stays until this works.
            Err(e) => tracing::warn!(service, database = %target_ref, error = %e, "apps: a data copy's role couldn't be ended: tried again each minute"),
        }
        self.copy_logins.lock().remove(kept);
    }

    /// Copies' logins that outlived their copy, ended: one whose end failed, and one a process
    /// that stopped (a restart, a crash, a node gone) left. Only those of a service this node has
    /// (its copies run nowhere else), or of one that's gone; never one a copy here still uses.
    pub(crate) async fn retry_copy_logins(self: &Arc<Self>) {
        let Ok(left) = self.db(|s| s.copy_logins(50)).await else { return };
        for (service, kind, r, kept) in left {
            if self.copy_logins.lock().contains(&kept) {
                continue;
            }
            let sid = service.clone();
            let gone = matches!(self.db(move |s| s.service(&sid)).await, Err(Error::NotFound(_)));
            if !gone && !self.owns(&service) {
                continue;
            }
            match self.deps.resources.end_copy_login(kind, &r, &kept).await {
                Ok(()) => {
                    let _ = self.db(move |s| s.forget_copy_login(kind, &r, &kept)).await;
                }
                Err(e) => tracing::warn!(service = %service, database = %r, error = %e, "apps: a data copy's role couldn't be ended: tried again each minute"),
            }
        }
    }

    /// The job made and its containers started in the background: from here the copy's login is
    /// ended by the job's own end.
    #[allow(clippy::too_many_arguments)]
    async fn copy_job(
        self: &Arc<Self>,
        svc: &crate::store::ServiceRow,
        row: &crate::store::EnvRow,
        live: &Arc<crate::live::EnvLive>,
        deployment: &str,
        from: &Source,
        target_ref: &str,
        source: Conn,
        login: Option<CopyLogin>,
        branch: Option<crate::integrations::Minted>,
        minted: Option<crate::integrations::Minted>,
        into_existing: bool,
        follow: Option<crate::data_follow::FollowPlan>,
        slot: Slot,
    ) -> Result<Job> {
        let (service, env) = (svc.id.as_str(), row.name.as_str());
        let target_url = match (&login, branch) {
            (Some(l), _) => l.url.clone(),
            (None, Some(b)) => b.vars.into_iter().find(|(k, _)| k == "DATABASE_URL").map(|(_, v)| v).ok_or_else(|| Error::Conflict(format!("{env}'s branch of {target_ref} has no DATABASE_URL")))?,
            // A product that issues no role for a copy: as the link itself connects.
            (None, None) => self.link_values(svc, LinkKind::Postgres, target_ref, env, minted).await.ok().and_then(|v| v.into_iter().find(|(k, _)| k == "DATABASE_URL").map(|(_, v)| v)).ok_or_else(|| Error::Conflict(format!("postgres {target_ref}'s URL couldn't be read")))?,
        };
        let target = url::Url::parse(&self.deps.runtime.reach(&target_url)).map_err(|_| Error::Conflict(format!("postgres {target_ref}'s URL doesn't parse"))).and_then(|u| Conn::parse(&u, "the linked database's URL"))?;
        if (target.host.as_str(), target.port, target.database.as_str()) == (source.host.as_str(), source.port, source.database.as_str()) && target.options == source.options {
            return Err(Error::BadRequest("the source is the database it would copy into".into()));
        }
        let nonce = crate::model::random(16);
        let mut vars = source.vars("SRC");
        vars.extend(target.vars("DST"));
        vars.push(("ROLL_COPY_INTO_EXISTING".into(), if into_existing { "1" } else { "0" }.into()));
        vars.push(("ROLL_COPY_NONCE".into(), nonce.clone()));
        vars.extend(crate::data_follow::FollowPlan::vars(follow.as_ref()));

        let what = match from {
            Source::Var(v) => format!("data copy: {v} into postgres {target_ref}"),
            Source::Ref(r) => format!("data copy: {r} into postgres {target_ref}"),
        };
        let what = if follow.is_some() { format!("{what}, following") } else { what };
        let (sid, e, dep) = (service.to_string(), env.to_string(), deployment.to_string());
        let job = self.db(move |s| s.add_job(&sid, &e, &dep, &what, 1, 0, 1)).await?;
        // Running here before a follow's record is: the minute's pass ends a copying follow
        // whose copy runs nowhere.
        {
            let mut running = self.running_jobs.lock();
            running.insert(job.id.clone(), crate::env_key(service, env));
            self.copies.lock().insert(job.id.clone());
        }
        // What a follow makes is recorded before any of it is made.
        if let Some(plan) = &follow
            && let Err(e) = self.follow_record(&job.id, service, env, target_ref, plan).await
        {
            self.running_jobs.lock().remove(&job.id);
            self.copies.lock().remove(&job.id);
            let id = job.id.clone();
            let _ = self.db(move |s| s.finish_job(&id, RunStatus::Failed, None)).await;
            return Err(e);
        }
        // The job holds the environment's one copy now.
        drop(slot);
        // Its log never shows either side's password or URL, whatever a tool prints.
        let log_key = format!("job:{}", job.id);
        let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
        let secrets: Vec<String> = [source.password.clone(), enc(&source.password), target.password.clone(), enc(&target.password), target_url].into_iter().filter(|s| s.len() >= 4).collect();
        self.logs.redact(&log_key, &job.deployment, secrets);
        let log = self.logs.sink(log_key.clone(), Stream::Stdout);
        let (image, kept) = match login {
            Some(l) => (l.image.unwrap_or_else(|| DEFAULT_IMAGE.to_string()), Some(l.kept)),
            None => (DEFAULT_IMAGE.to_string(), None),
        };
        // The tag, not its digest: which tools, for a person.
        log.stream(Stream::System).line(format!("{} ({}; one transaction: a failure leaves postgres {target_ref}'s tables as they were)", job.command, image.split('@').next().unwrap_or(&image)));
        let cancel = CancellationToken::new();
        self.cancels.lock().insert(job.id.clone(), cancel.clone());
        let (this, live, id, sid, target_ref, stay) = (self.clone(), live.clone(), job.id.clone(), service.to_string(), target_ref.to_string(), self.stay(service));
        let host = source.host.clone();
        tokio::spawn(async move {
            // The environment's copy slot and the rest, let go however this ends.
            let held = Held(this.clone(), id.clone());
            // A cancel that comes after the copy's containers are done still wins over a follow.
            let stop = cancel.clone();
            let began = std::time::Instant::now();
            let sys = log.stream(Stream::System);
            // How a container ended, as the job's end.
            let ended = |ran: anyhow::Result<crate::live::Exit>| match ran {
                Ok(e) if e.canceled => (RunStatus::Canceled, None),
                Ok(e) if e.timed_out => (RunStatus::TimedOut, None),
                Ok(e) if e.code == Some(0) => (RunStatus::Succeeded, Some(0)),
                Ok(e) => (RunStatus::Failed, e.code),
                Err(err) => {
                    sys.line(format!("the copy didn't start: {err:#}"));
                    (RunStatus::Failed, None)
                }
            };
            let step = |name: &str, more: Vec<(String, String)>| {
                let mut v = vars.clone();
                v.push(("ROLL_COPY_STEP".into(), name.to_string()));
                v.extend(more);
                v
            };
            let script = script();
            let (mut status, mut code) = match this.job_slots.clone().acquire_owned().await {
                Err(_) => ended(Err(anyhow::anyhow!("this node is shutting down"))),
                Ok(_slot) => 'copy: {
                    // The look: the target's tables, the source's extensions.
                    let looked = ended(live.run_tool(&image, &script, step("look", vec![]), SIZE, TIMEOUT, log.clone(), cancel.clone()).await);
                    if looked.0 != RunStatus::Succeeded {
                        break 'copy looked;
                    }
                    this.logs.flush().await;
                    let lines: Vec<String> = this.logs.tail(&log_key, 4 * MAX_EXTENSIONS, None).await.into_iter().map(|l| l.text).collect();
                    let found = match extensions(&lines, &nonce) {
                        Ok(found) => found,
                        Err(why) => {
                            sys.line(format!("refused: {why}. Nothing was copied"));
                            break 'copy (RunStatus::Failed, Some(EXIT_EXTENSION));
                        }
                    };
                    // One in a schema of its own is made with that schema, which the dump then
                    // leaves out; in a schema the source's own objects share, the dump would
                    // make the schema only after the extension needs it.
                    if let Some(e) = found.iter().find(|e| !matches!(e.schema.as_str(), "public" | "pg_catalog") && e.shared > 0) {
                        sys.line(format!(
                            "refused: the source's extension {} is in schema {} beside {} objects of the source's own, and a copy makes an extension's schema before the dump does. Move it on the source (ALTER EXTENSION {} SET SCHEMA public) and copy again. Nothing was copied",
                            e.name, e.schema, e.shared, e.name
                        ));
                        break 'copy (RunStatus::Failed, Some(EXIT_EXTENSION));
                    }
                    let wanted: Vec<(String, String)> = found.iter().map(|e| (e.name.clone(), e.schema.clone())).collect();
                    // Made by who may, where the product can (the copy's own role makes only
                    // trusted ones); else left to the copy's login, in its container.
                    let unmade = match (&kept, wanted.is_empty()) {
                        (_, true) => Some(Vec::new()),
                        (None, false) => None,
                        (Some(kept), false) => match this.deps.resources.copy_extensions(LinkKind::Postgres, &target_ref, kept, &wanted).await {
                            Ok(unmade) => unmade,
                            Err(e) => {
                                sys.line(format!("failed: the source's extensions couldn't be made in postgres {target_ref}: {e:#}. Nothing was copied"));
                                break 'copy (RunStatus::Failed, Some(EXIT_EXTENSION));
                            }
                        },
                    };
                    if let Some(unmade) = unmade.as_ref().filter(|u| !u.is_empty()) {
                        // Only names that were asked for: what's shown is never the product's own words about another.
                        let said: Vec<String> = unmade.iter().filter(|(n, _)| wanted.iter().any(|(w, _)| w == n)).map(|(n, why)| format!("{n} ({})", why.chars().take(200).collect::<String>())).collect();
                        sys.line(format!("refused: postgres {target_ref} can't have {} the source uses: {}. Drop {} on the source, or copy without {}. Nothing was copied", if said.len() == 1 { "an extension" } else { "extensions" }, said.join("; "), if said.len() == 1 { "it" } else { "them" }, if said.len() == 1 { "it" } else { "them" }));
                        break 'copy (RunStatus::Failed, Some(EXIT_EXTENSION));
                    }
                    if let Some(plan) = &follow {
                        match crate::data_follow::read_look(&lines, &nonce).map(|look| crate::data_follow::refusal(&look, &host, plan)) {
                            Ok(None) => {}
                            Ok(Some(why)) | Err(why) => {
                                sys.line(format!("refused: {why}. Nothing was copied"));
                                break 'copy (RunStatus::Failed, Some(EXIT_FOLLOW));
                            }
                        }
                    }
                    if !wanted.is_empty() {
                        sys.line(format!("the source's extensions, made first: {}", wanted.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")));
                    }
                    let mut skip: Vec<&str> = found.iter().map(|e| e.schema.as_str()).filter(|s| !matches!(*s, "public" | "pg_catalog")).collect();
                    skip.sort_unstable();
                    skip.dedup();
                    let own = match unmade {
                        Some(_) => String::new(),
                        None => wanted.iter().map(|(n, s)| format!("{n} {s}\n")).collect(),
                    };
                    // Recorded before the step makes the slot, or it isn't made: an untracked
                    // slot would hold the source's WAL with nothing to drop it.
                    if follow.is_some()
                        && let Err(e) = this.follow_slot_soon(&id).await
                    {
                        sys.line(format!("failed: the copy's record couldn't be kept ({e}). Nothing was copied"));
                        break 'copy (RunStatus::Failed, None);
                    }
                    ended(live.run_tool(&image, &script, step("copy", vec![("ROLL_COPY_EXTENSIONS".into(), own), ("ROLL_COPY_SKIP_SCHEMAS".into(), skip.join(" "))]), SIZE, TIMEOUT, log.clone(), cancel).await)
                }
            };
            this.logs.flush().await;
            let said = this.logs.tail(&log_key, 50, None).await.into_iter().rev().find_map(|l| l.text.strip_prefix(MARK).map(|r| r.trim().to_string()));
            let field = |name: &str| said.as_deref().and_then(|s| s.split_whitespace().find_map(|w| w.strip_prefix(name)?.strip_prefix('=')?.parse::<u64>().ok()));
            let word = |name: &str| said.as_deref().and_then(|s| s.split_whitespace().find_map(|w| w.strip_prefix(name)?.strip_prefix('=').filter(|v| plain(v, true)).map(str::to_string)));
            match (status, code) {
                (RunStatus::Succeeded, _) => sys.line(format!("copied {} tables, {} rows in {:.1} s", field("tables").unwrap_or(0), field("rows").unwrap_or(0), began.elapsed().as_secs_f64())),
                (RunStatus::Failed, Some(EXIT_NOT_EMPTY)) => sys.line(format!(
                    "refused: postgres {target_ref} isn't empty (it has {} tables; the check counts tables in every schema but Postgres' own, an extension's not counted). Nothing was copied; into_existing (--into-existing) copies into it anyway",
                    field("tables").unwrap_or(0)
                )),
                (RunStatus::Failed, Some(EXIT_TARGET)) => sys.line(format!("failed: postgres {target_ref} couldn't be reached or read. Nothing was copied")),
                (RunStatus::Failed, Some(EXIT_SOURCE)) => sys.line("failed: the source couldn't be reached, signed in to or read (the tool's own line above says which). Nothing was copied"),
                (RunStatus::Failed, Some(EXIT_RESTORE)) => sys.line(format!("failed: postgres {target_ref} refused a statement (psql's own line above says which). The transaction was rolled back: its tables are as they were")),
                (RunStatus::Failed, Some(EXIT_DUMP)) => sys.line(format!("failed: reading the source stopped (pg_dump's own line above says why). The transaction was rolled back: postgres {target_ref}'s tables are as they were")),
                // Said where it was refused, when rolld refused it.
                (RunStatus::Failed, Some(EXIT_EXTENSION)) => {
                    if let Some(name) = word("name") {
                        sys.line(format!("failed: postgres {target_ref} couldn't make the source's extension {name} (psql's own line above says why). Nothing was copied"));
                    }
                }
                (RunStatus::Failed, Some(EXIT_TOOLS)) => sys.line("failed: the tools' image has no pg_dump --restrict-key, which a copy doesn't run without. Nothing was copied"),
                // Said where it was refused, when rolld refused it (the look).
                (RunStatus::Failed, Some(EXIT_FOLLOW)) => {
                    if let (Some(at), Some(plan)) = (word("at"), &follow)
                        && let Some(why) = crate::data_follow::failed_at(&at, plan)
                    {
                        sys.line(format!("failed: {why}"));
                    }
                }
                (RunStatus::Failed, c) => sys.line(format!("failed ({}): the transaction was rolled back, postgres {target_ref}'s tables are as they were", c.map_or("no exit code".into(), |c| format!("exit {c}")))),
                (s, _) => sys.line(format!("{}: the transaction was rolled back, postgres {target_ref}'s tables are as they were", s.as_str())),
            }
            // The copy's own role goes; what it made is the database's owner role's (whose tables
            // a follow's subscription then applies as).
            if let Some(kept) = kept {
                this.end_copy_login(&sid, &target_ref, &kept).await;
            }
            let mut following = false;
            if let Some(plan) = &follow {
                if status == RunStatus::Succeeded {
                    // A source that never answers is bounded where it's dialed (connect_timeout,
                    // statement_timeout); this bounds the rest.
                    let subscribed = tokio::time::timeout(SUBSCRIBE, this.follow_subscribe(&id, &target_ref, plan, &stop)).await.unwrap_or_else(|_| Err(format!("postgres {target_ref} didn't subscribe to the source in {} minutes", SUBSCRIBE.as_secs() / 60)));
                    match subscribed {
                        Ok(said) => {
                            following = true;
                            sys.line(said);
                        }
                        Err(_) if stop.is_cancelled() => {
                            sys.line("canceled before it followed its source: the copied rows stay; the source's slot and publication are dropped, and the subscription if it was made");
                            (status, code) = (RunStatus::Canceled, None);
                        }
                        Err(why) => {
                            sys.line(format!("failed: {why}. The copied rows stay; the source's slot and publication are dropped"));
                            (status, code) = (RunStatus::Failed, Some(EXIT_FOLLOW));
                        }
                    }
                }
                // Moved away: the owner's minute ends what a copy left ([`Apps::follow_pass`]).
                if this.owns(&sid) {
                    this.follow_job_ended(&id, status, following);
                }
            }
            drop(held);
            let id2 = id.clone();
            if let Some(end) = this.end_of(&sid, stay, status) {
                let _ = this.db(move |s| s.finish_job(&id2, end, code)).await;
            }
            this.changed(&sid);
            this.logs.flush().await;
            this.logs.retire(&log_key);
        });
        Ok(job)
    }

    /// The source's URL: the environment's variable as a deploy reads it, or the reference read
    /// once as `who`. An error names where it was looked for, never a value. With it, the
    /// environment's variables as a deploy reads them, when they could be read (a copy from a
    /// variable needs them; one from a reference goes on without).
    async fn copy_source(self: &Arc<Self>, svc: &crate::store::ServiceRow, row: &crate::store::EnvRow, from: &Source, who: Asker<'_>) -> Result<(url::Url, Option<Vec<(String, String)>>)> {
        let resolved = self.checked_vars(svc, row, row.active.as_deref().unwrap_or("")).await;
        let value = match from {
            Source::Var(name) => {
                let r = resolved.as_ref().map_err(|e| Error::Conflict(format!("{}'s variables couldn't be read: {e}", row.name)))?;
                match (r.sources.get(name).copied(), r.vars.iter().find(|(k, _)| k == name)) {
                    (Some("link" | "roll"), _) => return Err(Error::BadRequest(format!("{name} is roll's own (a link's or the platform's): the source is a variable you set"))),
                    (_, Some((_, v))) => v.clone(),
                    (_, None) => return Err(Error::BadRequest(format!("{} has no variable {name}: set it to the source's URL first", row.name))),
                }
            }
            Source::Ref(reference) => self.deps.secrets.use_once(who, &svc.project, &row.name, &svc.id, reference, DATA_COPY_USE, "copying a database's data in", None).await.map_err(|why| crate::integrations::StepUp::or(why, |why| Error::Forbidden(format!("{reference}: {why:#}"))))?,
        };
        let at = match from {
            Source::Var(n) => n.as_str(),
            Source::Ref(r) => r.as_str(),
        };
        let url = url::Url::parse(value.trim()).map_err(|_| Error::BadRequest(format!("{at} doesn't hold a postgres:// or redis:// URL")))?;
        Ok((url, resolved.ok().map(|r| r.vars)))
    }

    /// A roll database as a copy's source: it's this project's, or the caller may read it.
    /// `grants`: the request's own and, for a person's token, the session's it acts within; each
    /// must allow it, as for any second resource inside one request.
    fn may_read_database(&self, project: &str, db: &str, grants: [Option<&roll_auth::Grant>; 2]) -> Result<()> {
        let home = self.deps.workspace.as_ref().and_then(|ws| ws.home_of(roll_workspace::Kind::Postgres, db).ok().flatten());
        if home.as_deref() == Some(project) {
            return Ok(());
        }
        let there = roll_auth::scope::Resource { product: "postgres".into(), id: Some(db.to_string()), project: home, ..Default::default() };
        // A grant decides whenever there is one (the operator's token narrowed, a person's
        // memberships). None: the operator, or a daemon with no sign-in (a person's request
        // always has one).
        match grants.into_iter().flatten().all(|g| g.allows(&there, roll_auth::scope::Action::Read) == roll_auth::scope::Outcome::Allow) {
            true => Ok(()),
            false => Err(Error::Forbidden("the source is a roll database of another project, which you may not read".into())),
        }
    }
}

/// The address a source outside roll is dialed at: its host as written when that's a public
/// address, else the first public address its name resolves to. A private one is refused, as
/// for any URL a tenant chose. The error names no part of the URL.
pub(crate) async fn public_address(url: &url::Url) -> Result<String> {
    let private = || Error::BadRequest("the source is at a private address: a copy reads databases on the internet (the operator's ROLL_APPS_ALLOW_PRIVATE allows others)".into());
    if roll_net::literal_private_host(url) {
        return Err(private());
    }
    match url.host() {
        Some(url::Host::Ipv4(v)) => Ok(v.to_string()),
        Some(url::Host::Ipv6(v)) => Ok(v.to_string()),
        Some(url::Host::Domain(d)) => {
            let addrs: Vec<std::net::IpAddr> = tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((d, 0)))
                .await
                .ok()
                .and_then(|r| r.ok())
                .map(|a| a.map(|a| a.ip()).collect())
                .ok_or_else(|| Error::BadRequest("the source's host doesn't resolve".into()))?;
            addrs.into_iter().find(|ip| !roll_net::private_ip(*ip)).map(|ip| ip.to_string()).ok_or_else(private)
        }
        None => Err(Error::BadRequest("the source names no host".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(u: &str) -> Result<Conn> {
        Conn::parse(&url::Url::parse(u).unwrap(), "the source")
    }

    #[test]
    fn a_url_becomes_libpq_variables_and_nothing_else_of_it_is_taken() {
        let c = conn("postgresql://app%40x:p%2Fw%20d@db.example.com:6543/shop?sslmode=require&options=endpoint%3Dep-1").unwrap();
        assert_eq!((c.host.as_str(), c.port, c.user.as_str(), c.password.as_str(), c.database.as_str()), ("db.example.com", 6543, "app@x", "p/w d", "shop"));
        assert_eq!((c.sslmode.as_str(), c.options.as_str(), c.channel_binding.as_str()), ("require", "endpoint=ep-1", "prefer"));
        assert!(c.vars("SRC").contains(&("ROLL_COPY_SRC_PASSWORD".to_string(), "p/w d".to_string())));
        // No database: the user's, as libpq has it. An IPv6 host without its brackets.
        let c = conn("postgres://app@[2001:db8::1]").unwrap();
        assert_eq!((c.host.as_str(), c.database.as_str(), c.port), ("2001:db8::1", "app", 5432));
        // Another server by a parameter, a file, a scheme that isn't Postgres, no user.
        for bad in ["postgres://u:p@h/d?hostaddr=10.0.0.1", "postgres://u:p@h/d?host=/var/run", "postgres://u:p@h/d?sslrootcert=/etc/passwd", "postgres://u:p@h/d?sslmode=maybe", "mysql://u:p@h/d", "postgres://h/d"] {
            let e = conn(bad).unwrap_err().to_string();
            assert!(!e.contains("u:p") && !e.contains("10.0.0.1"), "{e}");
        }
        // One database checked and another connected to; a name that may be a password's slice.
        assert!(conn("postgres://u:p@h/d?options=endpoint%3Dmine&options=endpoint%3Dtheirs").unwrap_err().to_string().contains("more than once"));
        assert!(!conn("postgres://u@h/d?s3cr3t-tail").unwrap_err().to_string().contains("s3cr3t"));
        assert_eq!(format!("{c:?}"), "Conn(<redacted>)");
    }

    /// The look's lines are the source server's words: only those with the run's own word count,
    /// and a name that would need quoting stops the copy without being shown.
    #[test]
    fn the_sources_extensions_are_read_only_from_the_runs_own_lines() {
        let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
        let line = |nonce: &str, name: &str, schema: &str| format!("roll-copy: extension {nonce} {} {} 3", hex(name), hex(schema));
        let looked = |lines: &[String]| extensions(&[lines, &["roll-copy: looked n0nce".to_string()]].concat(), "n0nce");
        // A line a server printed with another word (a NOTICE echoing the format) names nothing.
        let found = looked(&[line("n0nce", "uuid-ossp", "public"), line("guess", "evil", "public"), "extension n0nce 00 00 0".into()]).unwrap();
        assert_eq!(found, [Extension { name: "uuid-ossp".into(), schema: "public".into(), shared: 3 }]);
        for (name, schema) in [("x\"; drop table users; --", "public"), ("citext", "a b"), ("citext", "pg_toast"), ("", "public")] {
            let e = looked(&[line("n0nce", name, schema)]).unwrap_err();
            assert!(!e.contains("drop table") && e.contains("a copy doesn't make"), "{e}");
        }
        assert!(looked(&["roll-copy: extension n0nce zz 7075626c6963 0".into()]).is_err(), "not hex");
        // A look that never said it was done (its container died) reads as nothing known.
        assert!(extensions(&[line("n0nce", "citext", "public")], "n0nce").is_err());
        assert!(looked(&(0..=MAX_EXTENSIONS).map(|i| line("n0nce", &format!("e{i}"), "public")).collect::<Vec<_>>()).is_err());
    }

    #[tokio::test]
    async fn a_private_source_is_refused_and_a_public_one_is_pinned() {
        for private in ["postgres://u:p@10.0.0.5/d", "postgres://u:p@127.0.0.1:5432/d", "postgres://u:p@localhost/d", "postgres://u:p@[::1]/d", "postgres://u:p@169.254.169.254/d"] {
            let e = public_address(&url::Url::parse(private).unwrap()).await.unwrap_err().to_string();
            assert!(e.contains("private address") && !e.contains("u:p"), "{e}");
        }
        assert_eq!(public_address(&url::Url::parse("postgres://u:p@93.184.216.34/d").unwrap()).await.unwrap(), "93.184.216.34");
    }
}
