//! A branch's own role (`app_role`): the role code is handed instead of the project's superuser.
//! It owns the app's database, schemas and objects (migrations work) but isn't a superuser and
//! holds none of the roles that read files or other sessions' statistics, so it can't read the
//! branch's WAL (pages from before a mask, say), run a program on the compute (`COPY … PROGRAM`)
//! or reach another database. It's made on the branch, after the branch point, so the parent's
//! endpoint doesn't know it.
//!
//! The root branch has one too (roll apps' link hands it out as `DATABASE_URL`). A branch made
//! after that carries the root's role in its copy, owning the tables, so a branch's role takes
//! what its ancestors' roles own as it takes what the superuser owns.

/// The loops that hand the objects `me` owns in the app's schemas to `role`: shared by a
/// branch's app role and the database's owner role. A routine that a superuser's code runs stays
/// where it is: an event trigger's (every one is a superuser's, and runs as whoever's DDL fires
/// it), or one a trigger or a rule calls (a view's too) on a relation that stays a superuser's
/// (an extension's, another superuser's). Its owner could rewrite its body, and the next
/// statement roll or the operator runs as the superuser would run it ([`take_back!`]).
macro_rules! move_owned {
    () => {
        r#"  FOR r IN SELECT n.nspname FROM pg_namespace n WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname NOT IN ('information_schema', 'roll_guard') AND n.nspowner = me
           AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_namespace'::regclass AND d.objid = n.oid AND d.deptype = 'e') LOOP
    EXECUTE format('ALTER SCHEMA %I OWNER TO %I', r.nspname, role);
  END LOOP;
  FOR r IN SELECT c.oid::regclass AS name, c.relkind FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
           WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema' AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f') AND c.relowner = me
             AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND (d.deptype = 'e' OR (c.relkind = 'S' AND d.deptype IN ('a', 'i')))) LOOP
    EXECUTE format('ALTER %s %s OWNER TO %I', CASE r.relkind WHEN 'v' THEN 'VIEW' WHEN 'm' THEN 'MATERIALIZED VIEW' WHEN 'S' THEN 'SEQUENCE' WHEN 'f' THEN 'FOREIGN TABLE' ELSE 'TABLE' END, r.name, role);
  END LOOP;
  FOR r IN SELECT p.oid::regprocedure AS name FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
           WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname NOT IN ('information_schema', 'roll_guard') AND p.proowner = me
             AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e')
             AND NOT EXISTS (SELECT 1 FROM pg_event_trigger e WHERE e.evtfoid = p.oid)
             AND NOT EXISTS (SELECT 1 FROM (SELECT g.tgrelid AS rel FROM pg_depend d JOIN pg_trigger g ON g.oid = d.objid
                                             WHERE d.classid = 'pg_trigger'::regclass AND d.refclassid = 'pg_proc'::regclass AND d.refobjid = p.oid
                                           UNION ALL SELECT w.ev_class FROM pg_depend d JOIN pg_rewrite w ON w.oid = d.objid
                                             WHERE d.classid = 'pg_rewrite'::regclass AND d.refclassid = 'pg_proc'::regclass AND d.refobjid = p.oid) x
                               JOIN pg_class c ON c.oid = x.rel JOIN pg_roles o ON o.oid = c.relowner
                             WHERE o.rolsuper AND (c.relowner <> me
                               OR EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'e'))) LOOP
    EXECUTE format('ALTER ROUTINE %s OWNER TO %I', r.name, role);
  END LOOP;
  FOR r IN SELECT t.oid::regtype AS name FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
           WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema' AND t.typowner = me
             AND (t.typtype IN ('e', 'd', 'r') OR (t.typtype = 'c' AND (SELECT relkind FROM pg_class WHERE oid = t.typrelid) = 'c'))
             AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_type'::regclass AND d.objid = t.oid AND d.deptype = 'e') LOOP
    EXECUTE format('ALTER TYPE %s OWNER TO %I', r.name, role);
  END LOOP;
"#
    };
}

/// The start of every session of roll's own SQL as the project's superuser: it runs as the
/// superuser, checked, only the catalog's names resolve, and no trigger fires.
///
/// The database's owner (a role handed to code) can `ALTER DATABASE … SET role = <itself>`:
/// every new session of the superuser's then starts as that role, and `RESET ROLE` goes back to
/// it. `SET ROLE NONE` goes back to the session's own user, the superuser (a database's
/// `session_authorization` never applies: the login's outranks it). Then the session refuses to
/// go on unless it is a superuser. `row_security = off` makes a table's row-level security an
/// error for a session that isn't one, never a silent filter (a superuser bypasses it).
///
/// `session_replication_role = replica` stops ordinary triggers, and event triggers not set
/// `ENABLE ALWAYS` or `ENABLE REPLICA` (which only a superuser can set, and [`take_back!`]
/// disables where the function isn't a superuser's), on every major; from 17 `event_triggers =
/// off` stops every event trigger. [`catalog_only`] sets the role, the path, row security and
/// event triggers at connect too, where roll opens the session; this is for the majors before
/// 17, and for rolld's own SQL through the `/query` route, which connects as the operator's SQL
/// does, so each layer holds alone.
macro_rules! no_triggers {
    () => {
        "SET search_path = pg_catalog, pg_temp; SET ROLE NONE; SET row_security = off; \
         DO $roll_su$ BEGIN IF NOT coalesce((SELECT r.rolsuper FROM pg_catalog.pg_roles r WHERE r.rolname = current_user), false) THEN \
         RAISE EXCEPTION 'roll''s own SQL runs as the project''s superuser, and this session runs as %', current_user USING ERRCODE = 'insufficient_privilege'; \
         END IF; END $roll_su$; \
         SET session_replication_role = replica; \
         DO $roll_nt$ BEGIN IF current_setting('server_version_num')::int >= 170000 THEN SET event_triggers = off; END IF; END $roll_nt$; "
    };
}

/// [`no_triggers!`] as a value.
pub const NO_TRIGGERS: &str = no_triggers!();

/// Forgets the statements `pg_stat_statements` recorded that set a password, when the extension
/// is in this database: anyone holding `pg_read_all_stats` (roll's read-only query role did, until
/// 2026-12-18) reads their text, and before roll sent SCRAM verifiers a branch's role's `ALTER ROLE …
/// PASSWORD` carried the password itself. Only the extension's own reset is called, by its full
/// signature (its schema may be the app's, where a looser overload could be made): 3 arguments
/// before 1.11, 4 (`minmax_only`) since. A statement counts when it names a role (or user) and a
/// password as words: an app's `SELECT … password_hash …` keeps its statistics. Anything that
/// goes wrong (the library isn't loaded, an older extension) leaves the statistics as they are.
macro_rules! forget_passwords {
    () => {
        r#"DO $roll_fp$
DECLARE
  s name;
  n int;
BEGIN
  SELECT x.nspname, p.pronargs INTO s, n FROM pg_extension e JOIN pg_namespace x ON x.oid = e.extnamespace
    JOIN pg_depend d ON d.refclassid = 'pg_extension'::regclass AND d.refobjid = e.oid AND d.classid = 'pg_proc'::regclass AND d.deptype = 'e'
    JOIN pg_proc p ON p.oid = d.objid AND p.proname = 'pg_stat_statements_reset' AND p.pronamespace = e.extnamespace
  WHERE e.extname = 'pg_stat_statements' ORDER BY p.pronargs DESC LIMIT 1;
  IF n IN (3, 4) THEN
    BEGIN
      EXECUTE format('SELECT %1$I.pg_stat_statements_reset(q.userid, q.dbid, q.queryid%2$s) FROM %1$I.pg_stat_statements q
                      WHERE q.query ~* ''\m(role|user)\M'' AND q.query ~* ''\mpassword\M''',
                     s, CASE n WHEN 4 THEN ', false' ELSE '' END);
    EXCEPTION WHEN OTHERS THEN
      NULL;
    END;
  END IF;
END
$roll_fp$; "#
    };
}

/// [`forget_passwords!`] as a value.
pub const FORGET_PASSWORDS: &str = forget_passwords!();

/// What runs on a session, as a batch of its own, before any internal SQL that carries a secret
/// (a subscription's password, previews' mask salt): `pg_stat_activity` doesn't show the
/// statement, no line of the server's log holds it, an error's neither, and `pg_stat_statements`
/// keeps none of it. It sets no timeout: each caller adds its own (a subscription's batch waits a
/// minute at most, `subscriptions::FIRST`). Send it with `Control::query_internal_after`.
macro_rules! quiet {
    () => {
        "SET track_activities = off; SET log_statement = 'none'; SET log_min_error_statement = 'panic'; SET log_min_duration_statement = -1; SET pg_stat_statements.track_utility = off;"
    };
}
pub(crate) use quiet;
/// [`quiet!`] as a constant.
pub const QUIET: &str = quiet!();

/// Takes every event trigger's function back from a role that isn't a superuser, and disables the
/// trigger. An event trigger is the superuser's, and its function runs as the superuser whose
/// statement fires it, so the function is the superuser's too; but `ROLE_SQL` and `OWNER_SQL`
/// used to hand every routine in the app's schemas to the branch's app role and to `roll_owner`
/// ([`move_owned!`] keeps these now), and a role that owns one, or a writer that's a member of
/// it, can replace its body: the operator's next DDL would run it as the superuser. Taking the function back doesn't undo a body already replaced, and nothing here can
/// tell one from the operator's own, so the trigger is disabled until they've read it: the
/// warning and the trigger's comment say how to enable it again (as it was: `ENABLE ALWAYS`,
/// `ENABLE REPLICA`).
///
/// It follows [`no_triggers!`] (the pinned path; no trigger fires for its own DDL) and still
/// disables every such trigger before it changes a function's owner: before Postgres 17 nothing
/// else stops one a superuser set `ENABLE ALWAYS` or `ENABLE REPLICA` (`ALTER EVENT TRIGGER`
/// itself fires none).
///
/// Cheap and idempotent: one catalog query, and nothing more when every function is a
/// superuser's. Two at once are fine (they queue on `pg_event_trigger`, which only superusers'
/// event trigger DDL locks). The owner can hold its function's row in an open transaction: after
/// 5 s the trigger stays disabled, the warning says the function is still the role's, and the
/// next run takes it. Each warning carries [`TOOK_BACK`].
///
/// A read replica can't change either, and only a `login` trigger fires there (it has no DDL):
/// with such a trigger enabled this fails, so the operator's SQL doesn't open a session that
/// would run it; any SQL through roll on the primary clears it.
///
/// Then the same for every trigger (not an internal one) and rule on a table a superuser owns
/// (partitioned and foreign ones too) that calls a function whose owner isn't a superuser, as
/// its function or in its `WHEN` clause or action (`pg_depend`): an older [`move_owned!`] handed
/// those over too, and a trigger's or rule's functions run as whoever's statement fires it, so
/// the operator's `INSERT` would run the role's body as the superuser. Each is disabled (`ALTER
/// TABLE … DISABLE TRIGGER`/`RULE`, under the same 5 s lock timeout: a write to the table in
/// progress holds it up, a longer one fails this, and the operator's SQL with it) before its
/// functions are taken back, and its comment and the warning say how to enable it as it was. A
/// `SECURITY DEFINER` function is taken back too, and made `SECURITY INVOKER`: it ran as its
/// owner, but the owner can drop `SECURITY DEFINER` whenever it likes (skipping those would
/// leave a race), and a superuser's would run as the superuser for anyone who fires it (a
/// trigger the role puts on a table of its own). Triggers and rules on the app's own tables are
/// left alone: the role could put any there. A view's (an `INSTEAD OF` trigger, a rule, its
/// query) can't be disabled, so it's left as it is (docs/permissions.md says why), but
/// [`move_owned!`] hands none of those functions over.
///
/// Last, the database's settings: the owner can `ALTER DATABASE … SET` any setting a session may
/// set, and every session on the database starts with it, the superuser's too. Those that change
/// who a session runs as or what it sees are reset, on the database (`ALTER DATABASE … RESET`)
/// and for a superuser in it (`ALTER ROLE … IN DATABASE … RESET`; only a superuser can set those,
/// but they look the same):
/// - `role`: roll's superuser would run as the owner, under the row-level security it set;
/// - `session_authorization`: the same (Postgres ignores it at login today: only noise);
/// - `row_security`: whether policies filter rows or fail;
/// - `search_path`: whose function an unqualified name runs (the operator's SQL keeps the
///   database's path);
/// - `default_transaction_read_only`: whether roll's own writes, this reset among them, run.
///
/// Others an owner can set change neither (a timeout fails roll's SQL loudly, never runs it as
/// anyone else), and are left. Each reset is a warning with [`TOOK_BACK`]. The operator's own
/// settings look the same as the owner's, so the warning says how to keep one on a role of
/// their own: a role's own settings in the database apply to its sessions alone, and are left.
macro_rules! take_back {
    () => {
        r#"DO $roll_tb$
DECLARE
  r record;
  found jsonb;
  wait text;
  said text;
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_event_trigger e JOIN pg_proc p ON p.oid = e.evtfoid JOIN pg_roles o ON o.oid = p.proowner WHERE NOT o.rolsuper) THEN
    RETURN;
  END IF;
  IF pg_is_in_recovery() THEN
    IF EXISTS (SELECT 1 FROM pg_event_trigger e JOIN pg_proc p ON p.oid = e.evtfoid JOIN pg_roles o ON o.oid = p.proowner
               WHERE NOT o.rolsuper AND e.evtevent = 'login' AND e.evtenabled <> 'D') THEN
      RAISE EXCEPTION 'a login event trigger''s function here is owned by a role that isn''t a superuser, and a read replica can''t change that: run any SQL on the branch''s primary endpoint first (roll disables the trigger there), then this again'
        USING ERRCODE = 'object_not_in_prerequisite_state';
    END IF;
    RETURN;
  END IF;
  wait := current_setting('lock_timeout');
  PERFORM set_config('lock_timeout', '5s', true);
  -- The database's owner can set this too: the warnings below are how roll hears what was done.
  PERFORM set_config('client_min_messages', 'warning', true);
  LOCK TABLE pg_event_trigger IN SHARE ROW EXCLUSIVE MODE;
  SELECT jsonb_agg(jsonb_build_object('name', e.evtname, 'enabled', e.evtenabled, 'fn', p.oid::regprocedure::text, 'owner', o.rolname,
                                      'note', obj_description(e.oid, 'pg_event_trigger')) ORDER BY e.evtname)
    INTO found FROM pg_event_trigger e JOIN pg_proc p ON p.oid = e.evtfoid JOIN pg_roles o ON o.oid = p.proowner WHERE NOT o.rolsuper;
  FOR r IN SELECT * FROM jsonb_to_recordset(coalesce(found, '[]')) AS x(name text, enabled text) WHERE x.enabled <> 'D' LOOP
    EXECUTE format('ALTER EVENT TRIGGER %I DISABLE', r.name);
  END LOOP;
  FOR r IN SELECT * FROM jsonb_to_recordset(coalesce(found, '[]')) AS x(name text, enabled text, fn text, owner text, note text) LOOP
    said := format('event trigger %I %s: its function %s was owned by %I, which isn''t a superuser and could have replaced its body, and an event trigger''s function runs as the superuser whose statement fires it.',
                   r.name, CASE r.enabled WHEN 'D' THEN 'was disabled already' ELSE 'is disabled' END, r.fn, r.owner);
    BEGIN
      EXECUTE format('ALTER FUNCTION %s OWNER TO %I', r.fn, current_user);
      said := said || format(' The function is %I''s now. Read it', current_user)
        || CASE r.enabled WHEN 'D' THEN ' before the trigger is enabled again.'
           ELSE format(', then: ALTER EVENT TRIGGER %I %s', r.name, CASE r.enabled WHEN 'R' THEN 'ENABLE REPLICA' WHEN 'A' THEN 'ENABLE ALWAYS' ELSE 'ENABLE' END) END;
    EXCEPTION WHEN OTHERS THEN
      said := said || format(' The function is still %I''s (%s): roll takes it back with the next SQL it runs here. Leave the trigger disabled until then.', r.owner, SQLERRM);
    END;
    EXECUTE format('COMMENT ON EVENT TRIGGER %I IS %L', r.name, concat_ws(E'\n', r.note, 'roll, ' || current_date || ': ' || said));
    RAISE WARNING USING MESSAGE = said, ERRCODE = '01R0L';
  END LOOP;
  PERFORM set_config('lock_timeout', wait, true);
END
$roll_tb$;
DO $roll_tt$
DECLARE
  r record;
  f record;
  found jsonb;
  wait text;
  said text;
  kept boolean;
BEGIN
  SELECT jsonb_agg(x ORDER BY x.rel, x.kind, x.name) INTO found FROM (
    SELECT y.kind, y.name, c.oid::regclass::text AS rel, y.enabled, y.note,
           jsonb_agg(DISTINCT jsonb_build_object('fn', p.oid::regprocedure::text, 'owner', o.rolname, 'definer', p.prosecdef)) AS fns
      FROM (SELECT 'TRIGGER' AS kind, g.tgname::text AS name, g.tgrelid AS rel, g.tgenabled::text AS enabled, obj_description(g.oid, 'pg_trigger') AS note, d.refobjid AS fn
              FROM pg_trigger g JOIN pg_depend d ON d.classid = 'pg_trigger'::regclass AND d.objid = g.oid AND d.refclassid = 'pg_proc'::regclass
             WHERE NOT g.tgisinternal
            UNION ALL SELECT 'RULE', w.rulename::text, w.ev_class, w.ev_enabled::text, obj_description(w.oid, 'pg_rewrite'), d.refobjid
              FROM pg_rewrite w JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = w.oid AND d.refclassid = 'pg_proc'::regclass) y
      JOIN pg_class c ON c.oid = y.rel JOIN pg_roles co ON co.oid = c.relowner
      JOIN pg_proc p ON p.oid = y.fn JOIN pg_roles o ON o.oid = p.proowner
     WHERE co.rolsuper AND NOT o.rolsuper AND c.relkind IN ('r', 'p', 'f')
     GROUP BY y.kind, y.name, c.oid, y.enabled, y.note) x;
  -- A read replica runs no statement that fires one.
  IF found IS NULL OR pg_is_in_recovery() THEN
    RETURN;
  END IF;
  wait := current_setting('lock_timeout');
  PERFORM set_config('lock_timeout', '5s', true);
  PERFORM set_config('client_min_messages', 'warning', true);
  FOR r IN SELECT * FROM jsonb_to_recordset(found) AS x(kind text, name text, rel text, enabled text) WHERE x.enabled <> 'D' LOOP
    EXECUTE format('ALTER TABLE %s DISABLE %s %I', r.rel, r.kind, r.name);
  END LOOP;
  FOR r IN SELECT * FROM jsonb_to_recordset(found) AS x(kind text, name text, rel text, enabled text, note text, fns jsonb) LOOP
    SELECT format('%s %I on %s %s: it calls %s, %s, and a %s runs what it calls as whoever''s statement fires it, the superuser''s too.',
                  lower(r.kind), r.name, r.rel, CASE r.enabled WHEN 'D' THEN 'was disabled already' ELSE 'is disabled' END,
                  string_agg(format('%s, owned by %I', x.fn, x.owner), ', and ' ORDER BY x.fn),
                  CASE count(*) WHEN 1 THEN 'which isn''t a superuser and could have replaced its body'
                                       ELSE 'which aren''t superusers and could have replaced their bodies' END, lower(r.kind))
      INTO said FROM jsonb_to_recordset(r.fns) AS x(fn text, owner text);
    kept := true;
    FOR f IN SELECT * FROM jsonb_to_recordset(r.fns) AS x(fn text, owner text, definer boolean) ORDER BY x.fn LOOP
      BEGIN
        -- A superuser's SECURITY DEFINER function runs as the superuser for whoever fires it: a
        -- trigger of the role's own on a table of its own would run the body it wrote.
        IF f.definer THEN
          EXECUTE format('ALTER FUNCTION %s SECURITY INVOKER', f.fn);
        END IF;
        EXECUTE format('ALTER FUNCTION %s OWNER TO %I', f.fn, current_user);
        said := said || format(' %s is %I''s now', f.fn, current_user)
          || CASE WHEN f.definer THEN ', and SECURITY INVOKER: it ran as its owner, and a superuser''s would run as the superuser for anyone who fires it.' ELSE '.' END;
      EXCEPTION WHEN OTHERS THEN
        kept := false;
        said := said || format(' %s is still %I''s (%s): roll takes it back with the next SQL it runs here.', f.fn, f.owner, SQLERRM);
      END;
    END LOOP;
    said := said || CASE WHEN NOT kept THEN format(' Leave the %s disabled until then.', lower(r.kind))
                         WHEN r.enabled = 'D' THEN format(' Read what it calls before the %s is enabled again.', lower(r.kind))
                         ELSE format(' Read what it calls, then: ALTER TABLE %s %s %s %I', r.rel,
                                     CASE r.enabled WHEN 'R' THEN 'ENABLE REPLICA' WHEN 'A' THEN 'ENABLE ALWAYS' ELSE 'ENABLE' END, r.kind, r.name) END;
    EXECUTE format('COMMENT ON %s %I ON %s IS %L', r.kind, r.name, r.rel, concat_ws(E'\n', r.note, 'roll, ' || current_date || ': ' || said));
    RAISE WARNING USING MESSAGE = said, ERRCODE = '01R0L';
  END LOOP;
  PERFORM set_config('lock_timeout', wait, true);
END
$roll_tt$;
DO $roll_ts$
DECLARE
  r record;
  said text;
BEGIN
  -- A read replica can't change the settings: its primary does (it's the same catalog), and the
  -- session already runs as the superuser.
  IF pg_is_in_recovery() THEN
    RETURN;
  END IF;
  PERFORM set_config('client_min_messages', 'warning', true);
  FOR r IN SELECT s.setrole, o.rolname, split_part(c.cfg, '=', 1) AS name, substr(c.cfg, strpos(c.cfg, '=') + 1) AS value
             FROM pg_db_role_setting s LEFT JOIN pg_roles o ON o.oid = s.setrole, unnest(s.setconfig) AS c(cfg)
            WHERE s.setdatabase = (SELECT d.oid FROM pg_database d WHERE d.datname = current_database())
              AND (s.setrole = 0 OR o.rolsuper)
              AND lower(split_part(c.cfg, '=', 1)) IN ('role', 'session_authorization', 'row_security', 'search_path', 'default_transaction_read_only')
            ORDER BY o.rolname NULLS FIRST, 3 LOOP
    said := format('the setting %s = %L %s', r.name, r.value,
                   CASE WHEN r.setrole = 0 THEN format('on database %I', current_database())
                        ELSE format('for role %I in database %I', r.rolname, current_database()) END);
    BEGIN
      IF r.setrole = 0 THEN
        EXECUTE format('ALTER DATABASE %I RESET %I', current_database(), r.name);
      ELSE
        EXECUTE format('ALTER ROLE %I IN DATABASE %I RESET %I', r.rolname, current_database(), r.name);
      END IF;
      said := said || ' is reset';
    EXCEPTION WHEN OTHERS THEN
      said := said || format(' is still set (%s): roll resets it with the next SQL it runs here', SQLERRM);
    END;
    said := said || format(': every session on the database starts with it, the superuser''s too, and the database''s owner is a role handed to code. '
      'roll resets role, session_authorization, row_security, search_path and default_transaction_read_only there, and leaves every other setting. '
      'If it was yours, set it on your own role, whose sessions alone take it: ALTER ROLE <role> IN DATABASE %I SET %s = %L', current_database(), r.name, r.value);
    RAISE WARNING USING MESSAGE = said, ERRCODE = '01R0L';
  END LOOP;
END
$roll_ts$; "#
    };
}

/// [`take_back!`] on a session of its own (after [`no_triggers!`]): what runs before the
/// operator's SQL, which keeps the database's path and its triggers.
pub const TAKE_BACK: &str = concat!(no_triggers!(), take_back!());

/// The SQLSTATE of [`take_back!`]'s warnings (class 01, a warning; no code of Postgres's): each
/// says what was done to one event trigger, trigger or rule.
pub const TOOK_BACK: &str = "01R0L";

/// The roles a writer joins, and whose objects [`READER_SQL`] lets `roll_reader` read: every
/// role that owns the database or something in the app's schemas, except a predefined one, a
/// superuser, one that may make roles, databases or replication connections or bypass row
/// security, and one that is a member (by any path) of a superuser or of any predefined role but
/// `pg_database_owner` (`pg_read_all_data`, `pg_read_all_stats`, `pg_write_all_data`,
/// `pg_monitor`, `pg_signal_backend`, the server's files and programs, …). Membership in those
/// would pass on more than ownership: roll secrets' Postgres link's roles hold
/// `pg_read_all_data`, and one that ran a migration owns tables.
macro_rules! owners {
    () => {
        r#"SELECT DISTINCT o.rolname FROM (
    SELECT n.nspowner AS owner FROM pg_namespace n WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
    UNION SELECT c.relowner FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
    UNION SELECT p.proowner FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
    UNION SELECT t.typowner FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
    UNION SELECT d.datdba FROM pg_database d WHERE d.datname = current_database()
) x JOIN pg_roles o ON o.oid = x.owner
WHERE NOT (o.rolsuper OR o.rolcreaterole OR o.rolcreatedb OR o.rolreplication OR o.rolbypassrls)
  AND o.rolname NOT LIKE 'roll\_wr\_%' AND o.rolname NOT LIKE 'roll\_ro\_%' AND o.rolname <> 'roll_reader'
  -- Predefined roles take no members (pg_database_owner owns `public`: the database's owner, so
  -- the writer has it through roll_owner).
  AND o.rolname NOT LIKE 'pg\_%'
  AND NOT EXISTS (SELECT 1 FROM pg_roles s WHERE (s.rolsuper OR (s.rolname LIKE 'pg\_%' AND s.rolname <> 'pg_database_owner'))
                  AND s.oid <> o.oid AND pg_has_role(o.oid, s.oid, 'MEMBER'))"#
    };
}

/// `roll_reader` (no login, never a superuser, a member of nothing): what read-only SQL's role
/// joins and all it joins. It holds `USAGE` on the app's schemas and `SELECT` on the tables,
/// views and sequences the database's owners ([`owners!`]) own there, and nothing else: no
/// owner's rights (so row-level security filters it, and it can't signal the app's sessions),
/// no predefined role (so no catalog credential and no other session's statement).
///
/// Each owner's default privileges grant it `SELECT` on what that role makes from then on, and
/// `USAGE` on its schemas; what's there already is granted once here. Cheap and idempotent: it
/// grants only what's missing, takes no lock an app's query holds (a `GRANT` locks no table), and
/// two at once are fine. It runs where roll already sets a database up: a branch's role
/// ([`ROLE_SQL`]), a write ([`OWNER_SQL`]), and on a read only when the database has no
/// `roll_reader` yet. A table the superuser still owns (made through its own connection string)
/// isn't granted: the next write gives it to `roll_owner`, and its run of this grants it.
macro_rules! reader {
    () => {
        concat!(
        r#"DO $roll_rd$
DECLARE
  r record;
  rr oid;
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'roll_reader') THEN
    BEGIN
      CREATE ROLE roll_reader NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS;
    EXCEPTION WHEN duplicate_object OR unique_violation THEN
      NULL; -- a query beside this one made it first
    END;
  END IF;
  rr := (SELECT oid FROM pg_roles WHERE rolname = 'roll_reader');
  FOR r IN SELECT n.nspname FROM pg_namespace n WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname NOT IN ('information_schema', 'roll_guard')
             AND NOT has_schema_privilege(rr, n.oid, 'USAGE') LOOP
    BEGIN
      EXECUTE format('GRANT USAGE ON SCHEMA %I TO roll_reader', r.nspname);
    EXCEPTION WHEN internal_error THEN
      NULL; -- "tuple concurrently updated": a query beside this one granted it
    END;
  END LOOP;
  FOR r IN "#,
        owners!(),
        r#" LOOP
    IF NOT EXISTS (SELECT 1 FROM pg_default_acl d JOIN pg_roles o ON o.oid = d.defaclrole, aclexplode(d.defaclacl) a
                   WHERE o.rolname = r.rolname AND d.defaclnamespace = 0 AND d.defaclobjtype = 'r' AND a.grantee = rr AND a.privilege_type = 'SELECT') THEN
      BEGIN
        EXECUTE format('ALTER DEFAULT PRIVILEGES FOR ROLE %I GRANT SELECT ON TABLES TO roll_reader', r.rolname);
        EXECUTE format('ALTER DEFAULT PRIVILEGES FOR ROLE %I GRANT SELECT ON SEQUENCES TO roll_reader', r.rolname);
        EXECUTE format('ALTER DEFAULT PRIVILEGES FOR ROLE %I GRANT USAGE ON SCHEMAS TO roll_reader', r.rolname);
      EXCEPTION WHEN internal_error OR unique_violation THEN
        NULL;
      END;
    END IF;
  END LOOP;
  FOR r IN SELECT c.oid::regclass AS name FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_roles o ON o.oid = c.relowner
           WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname NOT IN ('information_schema', 'roll_guard') AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
             AND o.rolname IN ("#,
        owners!(),
        r#") AND NOT has_table_privilege(rr, c.oid, 'SELECT') LOOP
    BEGIN
      EXECUTE format('GRANT SELECT ON %s TO roll_reader', r.name);
    EXCEPTION WHEN internal_error THEN
      NULL;
    END;
  END LOOP;
END
$roll_rd$; "#
        )
    };
}

/// [`OWNER_SQL`]'s moves, as a macro.
macro_rules! owner_move {
    () => {
        concat!(
            r#"DO $roll$
DECLARE
  r record;
  me oid := (SELECT oid FROM pg_roles WHERE rolname = current_user);
  role text := 'roll_owner';
BEGIN
"#,
            move_owned!(),
            "END\n$roll$; "
        )
    };
}

/// [`OWNER_SQL`]'s setup, as a macro.
macro_rules! owner_setup {
    () => {
        r#"DO $roll$
DECLARE
  r record;
  role text := 'roll_owner';
  -- The event trigger's body. pg_has_role answers true for a superuser and any role, so the
  -- session's own role is looked at first: the project's superuser (the operator's SQL, a grant
  -- that may admin, roll's own work) drops; any other member, direct or through another role,
  -- doesn't. A role that can't be found counts as no superuser.
  guard text := $f$
    BEGIN
      IF pg_catalog.pg_has_role(session_user, 'roll_no_drop', 'MEMBER')
         AND NOT COALESCE((SELECT r.rolsuper FROM pg_catalog.pg_roles r WHERE r.rolname = session_user), false) THEN
        RAISE EXCEPTION 'dropping needs delete on this endpoint: ask for it (access_request_access) and run it again'
          USING ERRCODE = 'insufficient_privilege';
      END IF;
    END $f$;
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = role) THEN
    BEGIN
      EXECUTE format('CREATE ROLE %I NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS', role);
    EXCEPTION WHEN duplicate_object OR unique_violation THEN
      NULL; -- a query beside this one made it first
    END;
  END IF;
  IF (SELECT r2.rolsuper FROM pg_database d JOIN pg_roles r2 ON r2.oid = d.datdba WHERE d.datname = current_database()) THEN
    EXECUTE format('ALTER DATABASE %I OWNER TO %I', current_database(), role);
  ELSE
    -- The database is a branch's role's (made before this one was): what this role takes and
    -- keeps (a writer's objects, a copy's) stays the app's to change, as a member.
    FOR r IN SELECT o.rolname FROM pg_database d JOIN pg_roles o ON o.oid = d.datdba
             WHERE d.datname = current_database() AND o.rolname <> role AND NOT pg_has_role(o.oid, role::name, 'MEMBER') LOOP
      EXECUTE format('GRANT %I TO %I', role, r.rolname);
    END LOOP;
  END IF;
  -- Dropping objects needs `delete`: a writer whose grant may not delete is a member of
  -- roll_no_drop, and an event trigger in roll_guard (the superuser's, never handed to an owner
  -- role, so no writer can change or disable it) refuses its drops.
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'roll_no_drop') THEN
    BEGIN
      CREATE ROLE roll_no_drop NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS;
    EXCEPTION WHEN duplicate_object OR unique_violation THEN
      NULL;
    END;
  END IF;
  -- Made once, and made again when its body isn't this one (a database from before a fix).
  IF NOT EXISTS (SELECT 1 FROM pg_event_trigger t JOIN pg_proc p ON p.oid = t.evtfoid WHERE t.evtname = 'roll_no_drop' AND p.prosrc = guard) THEN
    BEGIN
      CREATE SCHEMA IF NOT EXISTS roll_guard;
      EXECUTE format('ALTER SCHEMA roll_guard OWNER TO %I', current_user);
      REVOKE ALL ON SCHEMA roll_guard FROM PUBLIC;
      GRANT USAGE ON SCHEMA roll_guard TO PUBLIC;
      EXECUTE format('CREATE OR REPLACE FUNCTION roll_guard.no_drop() RETURNS event_trigger LANGUAGE plpgsql SET search_path = pg_catalog AS %L', guard);
      IF NOT EXISTS (SELECT 1 FROM pg_event_trigger WHERE evtname = 'roll_no_drop') THEN
        CREATE EVENT TRIGGER roll_no_drop ON sql_drop EXECUTE FUNCTION roll_guard.no_drop();
      END IF;
    EXCEPTION WHEN duplicate_object OR duplicate_schema OR duplicate_function OR unique_violation OR internal_error THEN
      -- A query beside this one was making it ("tuple concurrently updated" is an internal
      -- error): it committed before this failed, so it's there now, or this is another failure.
      IF NOT EXISTS (SELECT 1 FROM pg_event_trigger t JOIN pg_proc p ON p.oid = t.evtfoid WHERE t.evtname = 'roll_no_drop' AND p.prosrc = guard) THEN
        RAISE;
      END IF;
    END;
  END IF;
END
$roll$; "#
    };
}

/// Makes (or re-passwords) the role and gives it the app's objects: what the superuser owns,
/// and what the roles of the project's other branches (`{others}`: an array literal) own in
/// this branch's copy. Those roles log in here no more (`NOLOGIN`, no password). `{role}` and `{password}` (a SCRAM verifier) are quoted literals.
/// Extension members, the system schemas, and sequences owned by a column (they follow their
/// table) are left as they are. Only the catalog's names resolve, and no trigger fires. Changing an owner locks the
/// object: on a database in use (the root branch's, an app connected) it waits 10 s at most for
/// each, then fails with nothing changed, never queueing the app's queries behind a long
/// transaction. It starts by forgetting the statements that set a password
/// ([`forget_passwords!`]), and by taking back what an older one handed over: event triggers',
/// and superusers' tables' triggers' and rules' functions ([`take_back!`]); and it ends by
/// forgetting its own, which holds the role's verifier.
pub const ROLE_SQL: &str = concat!(
    no_triggers!(),
    forget_passwords!(),
    take_back!(),
    r#"SET lock_timeout = '10s'; DO $roll$
DECLARE
  r record;
  me oid;
  role text := {role};
  pw text := {password};
  others text[] := {others};
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = role) THEN
    EXECUTE format('ALTER ROLE %I LOGIN PASSWORD %L NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS', role, pw);
  ELSE
    EXECUTE format('CREATE ROLE %I LOGIN PASSWORD %L NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS', role, pw);
  END IF;
  EXECUTE format('ALTER DATABASE %I OWNER TO %I', current_database(), role);
  -- What the database's owner role took over (SQL from a token that may only write) stays the
  -- app's to change: it's a member.
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'roll_owner') THEN
    EXECUTE format('GRANT roll_owner TO %I', role);
  END IF;
  -- Another branch's role came with this copy with the password it had at the branch point,
  -- which no rotation since reaches: nothing logs in here as it.
  FOR r IN SELECT o.rolname FROM pg_roles o WHERE o.rolname <> role AND o.rolname = ANY (others) AND NOT o.rolsuper AND o.rolcanlogin LOOP
    EXECUTE format('ALTER ROLE %I NOLOGIN PASSWORD NULL', r.rolname);
  END LOOP;
  FOR me IN SELECT o.oid FROM pg_roles o WHERE o.rolname <> role AND (o.rolname = current_user OR (o.rolname = ANY (others) AND NOT o.rolsuper)) LOOP
"#,
    move_owned!(),
    "  END LOOP;\nEND\n$roll$; ",
    reader!(),
    forget_passwords!()
);

/// The database's owner role (`roll_owner`, no login, never a superuser): it takes the
/// database and the objects the project's superuser owns in the app's schemas, so SQL from a
/// token that may only write runs as a member of it, never as the superuser (docs/mcp.md,
/// decision 6). Idempotent and cheap after the first run; run before each such query, it also
/// takes what was made since through the superuser's own connection string, and replaces the
/// drop guard's function when its body isn't today's. Two at once are fine. It starts with
/// [`take_back!`]: an event trigger's function, and one a superuser's table's trigger or rule
/// calls, is never an owner role's.
///
/// It's [`OWNER_SETUP_SQL`], [`OWNER_MOVE_SQL`] and [`READER_SQL`]: a write runs them one at a
/// time, the moves under a lock timeout (an `ALTER … OWNER` waits on the app's open
/// transactions, and the app's queries would queue behind it).
pub const OWNER_SQL: &str = concat!(no_triggers!(), take_back!(), owner_setup!(), owner_move!(), reader!());

/// [`OWNER_SQL`]'s first part: `roll_owner`, the database's owner, `roll_no_drop` and its guard.
/// Nothing in it waits on an app's lock.
pub const OWNER_SETUP_SQL: &str = concat!(no_triggers!(), take_back!(), owner_setup!());

/// [`OWNER_SQL`]'s moves: what the superuser owns in the app's schemas goes to `roll_owner`.
/// Each `ALTER … OWNER` takes its object's lock.
pub const OWNER_MOVE_SQL: &str = owner_move!();

/// [`owners!`] as a value.
pub const OWNERS_SQL: &str = owners!();

/// [`reader!`] on a session of roll's own, after [`no_triggers!`].
pub const READER_SQL: &str = concat!(no_triggers!(), reader!());

/// SQL (roll's own, as the superuser, after [`READER_SQL`]) that makes `roll_reader` read what
/// `role` makes from now on, as an owner's default privileges do. `role` is a plain identifier.
pub fn reader_reads_sql(role: &str) -> String {
    ["SELECT ON TABLES", "SELECT ON SEQUENCES", "USAGE ON SCHEMAS"].iter().map(|what| format!("ALTER DEFAULT PRIVILEGES FOR ROLE {role} GRANT {what} TO roll_reader; ")).collect()
}

/// A `DO` block that fails unless `role` (a plain identifier) holds no superuser and no
/// predefined role but `pg_database_owner`, by any path: what every role roll hands out on a
/// database is checked against once its grants are made (`pg_read_all_data` reads the catalogs'
/// credentials, `pg_read_all_stats` every session's statement, `pg_signal_backend` ends them).
pub fn no_predefined_sql(role: &str) -> String {
    no_predefined_but_sql(role, &[])
}

/// [`no_predefined_sql`], allowing exactly the predefined roles in `allowed` (plain names) too:
/// a data copy's role holds `pg_write_all_data` and nothing else.
pub fn no_predefined_but_sql(role: &str, allowed: &[&str]) -> String {
    let allowed: String = allowed.iter().map(|r| format!(", '{r}'")).collect();
    format!(
        "DO $roll_np$ DECLARE held text; BEGIN \
           SELECT pg_catalog.string_agg(r.rolname, ', ') INTO held FROM pg_catalog.pg_roles r \
            WHERE (r.rolsuper OR (r.rolname LIKE 'pg\\_%' AND r.rolname NOT IN ('pg_database_owner'{allowed}))) AND r.rolname <> '{role}' \
              AND pg_catalog.pg_has_role('{role}', r.oid, 'MEMBER'); \
           IF held IS NOT NULL THEN \
             RAISE EXCEPTION 'the role roll made would hold %, which reads or does more than the app''s own roles: a role it joins is a member of it', held \
               USING ERRCODE = 'insufficient_privilege'; \
           END IF; \
         END $roll_np$; "
    )
}

/// The pooler's login lookup (docs/postgres/pooled-url.md, "Phase 2b", "Auth"): PgBouncer's
/// `auth_query` calls `roll_pooler.lookup($1)` in the `postgres` database as `roll_pooler`, on
/// every login, and checks the client's SCRAM proof against what it returns. Made as roll's own
/// SQL ([`crate::SqlAs::Internal`], after [`no_triggers!`]) in that database, whose owner is the
/// superuser (a branch's role owns `main`, never `postgres`), when a compute's pooler is first
/// used. The pg-engine coordinator's rules (2026-12-10, and on #2317):
/// - the function is `SECURITY DEFINER` with `search_path = pg_catalog, pg_temp`, and every name
///   in it is the catalog's (operators too), so no owner of anything can redirect it;
/// - its owner, `roll_pooler_owner`, is `NOLOGIN`, not a superuser, a member of nothing and with
///   no members, and holds only `SELECT` on the six columns of `pg_authid` it reads; no other role
///   holds a grant on `pg_authid`;
/// - `EXECUTE` is the owner's and `roll_pooler`'s alone, and the schema's `USAGE` only
///   `roll_pooler`'s; `roll_pooler`, the pooler's login, has no password, no attribute beyond
///   `LOGIN` and no memberships (`pg_hba.conf`'s `peer` line on the socket is its only way in, and
///   it rejects both roles everywhere else), and from 17 `event_triggers = off`;
/// - it returns exactly one row, always with a verifier: the role's own only when it can log in,
///   isn't a superuser, a member of one or a replication role, has a SCRAM verifier and hasn't
///   passed `VALID UNTIL`; for every other name (no such role, `roll`, `roll_pooler`, a decoy) one
///   no proof matches, the same each time for a name, keyed by `roll_pooler_owner`'s own random
///   `rolpassword` (never a login: the role is `NOLOGIN`), so the pooler runs the whole exchange
///   and every refusal is the same one. Who may read `pg_authid` (a superuser, `pg_read_all_data`'s
///   members: roll secrets' Postgres link's roles; never roll's read-only and writer query roles,
///   which tenants' SQL runs as: the reader holds only `roll_reader`, a writer only the app's owners) can tell that key, and so "no such role" from "refused", as they could read every verifier.
///   Its iterations are 4,096, Postgres' default: a role a tenant gave another `scram_iterations`
///   can be told from a missing one by the count the exchange offers.
///
/// When every rule holds already it writes nothing. Otherwise the schema is made again from
/// nothing (its function and their grants with it), the roles' attributes, memberships and grants
/// on `pg_authid` are put back, and the rules are checked once more: one still broken fails.
pub const POOLER_SQL: &str = concat!(
    no_triggers!(),
    r#"DO $roll_pl$
DECLARE
  r record;
  ok boolean;
  body text := $roll_body$
  SELECT who, COALESCE(
    (SELECT a.rolpassword FROM pg_catalog.pg_authid a
      WHERE a.rolname OPERATOR(pg_catalog.=) who AND a.rolcanlogin AND NOT a.rolsuper AND NOT a.rolreplication
        AND a.rolpassword OPERATOR(pg_catalog.~~) 'SCRAM-SHA-256$%'
        AND (a.rolvaliduntil IS NULL OR a.rolvaliduntil OPERATOR(pg_catalog.>) pg_catalog.now())
        AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles m, pg_catalog.pg_roles s
                        WHERE m.rolname OPERATOR(pg_catalog.=) who AND s.rolsuper AND s.oid OPERATOR(pg_catalog.<>) m.oid
                          AND pg_catalog.pg_has_role(m.oid, s.oid, 'MEMBER'))),
    (SELECT 'SCRAM-SHA-256$4096:'
        OPERATOR(pg_catalog.||) pg_catalog.encode(pg_catalog.substr(pg_catalog.sha256(pg_catalog.convert_to(k.rolpassword OPERATOR(pg_catalog.||) ':salt:' OPERATOR(pg_catalog.||) who, 'UTF8')), 1, 16), 'base64')
        OPERATOR(pg_catalog.||) '$' OPERATOR(pg_catalog.||) pg_catalog.encode(pg_catalog.sha256(pg_catalog.convert_to(k.rolpassword OPERATOR(pg_catalog.||) ':stored:' OPERATOR(pg_catalog.||) who, 'UTF8')), 'base64')
        OPERATOR(pg_catalog.||) ':' OPERATOR(pg_catalog.||) pg_catalog.encode(pg_catalog.sha256(pg_catalog.convert_to(k.rolpassword OPERATOR(pg_catalog.||) ':server:' OPERATOR(pg_catalog.||) who, 'UTF8')), 'base64')
      FROM pg_catalog.pg_authid k WHERE k.rolname OPERATOR(pg_catalog.=) 'roll_pooler_owner'))
$roll_body$;
  -- Every rule, as one predicate ($1: the body).
  rules text := $roll_rules$
  SELECT
    EXISTS (SELECT 1 FROM pg_proc p JOIN pg_roles o ON o.oid = p.proowner
            WHERE p.oid = to_regprocedure('roll_pooler.lookup(text)') AND p.prosrc = $1 AND p.prosecdef
              AND p.proconfig = ARRAY['search_path=pg_catalog, pg_temp'] AND o.rolname = 'roll_pooler_owner'
              AND (SELECT array_agg(x.grantee::regrole::text ORDER BY x.grantee::regrole::text) FROM aclexplode(p.proacl) x)
                  = ARRAY['roll_pooler', 'roll_pooler_owner'])
    AND EXISTS (SELECT 1 FROM pg_authid o WHERE o.rolname = 'roll_pooler_owner' AND o.rolpassword IS NOT NULL
                  AND NOT (o.rolcanlogin OR o.rolsuper OR o.rolcreaterole OR o.rolcreatedb OR o.rolreplication OR o.rolbypassrls))
    AND EXISTS (SELECT 1 FROM pg_authid l WHERE l.rolname = 'roll_pooler' AND l.rolcanlogin AND l.rolpassword IS NULL
                  AND NOT (l.rolsuper OR l.rolcreaterole OR l.rolcreatedb OR l.rolreplication OR l.rolbypassrls))
    AND NOT EXISTS (SELECT 1 FROM pg_auth_members m JOIN pg_roles o ON o.oid = m.roleid OR o.oid = m.member
                    WHERE o.rolname IN ('roll_pooler', 'roll_pooler_owner'))
    AND EXISTS (SELECT 1 FROM pg_namespace n JOIN pg_roles o ON o.oid = n.nspowner WHERE n.nspname = 'roll_pooler' AND o.rolsuper
                  AND (SELECT array_agg(x.grantee::regrole::text || ':' || x.privilege_type) FROM aclexplode(n.nspacl) x WHERE x.grantee <> n.nspowner)
                      = ARRAY['roll_pooler:USAGE'])
    AND (SELECT array_agg(a.attname::text ORDER BY a.attname) FROM pg_attribute a, aclexplode(a.attacl) x
         WHERE a.attrelid = 'pg_catalog.pg_authid'::regclass AND x.grantee = 'roll_pooler_owner'::regrole AND x.privilege_type = 'SELECT')
        = ARRAY['rolcanlogin', 'rolname', 'rolpassword', 'rolreplication', 'rolsuper', 'rolvaliduntil']
    AND NOT EXISTS (SELECT 1 FROM pg_attribute a, aclexplode(a.attacl) x
                    WHERE a.attrelid = 'pg_catalog.pg_authid'::regclass AND (x.grantee <> 'roll_pooler_owner'::regrole OR x.privilege_type <> 'SELECT'))
    AND NOT EXISTS (SELECT 1 FROM pg_class c, aclexplode(c.relacl) x WHERE c.oid = 'pg_catalog.pg_authid'::regclass AND x.grantee <> c.relowner)
$roll_rules$;
BEGIN
  IF current_database() <> 'postgres' THEN
    RAISE EXCEPTION 'the pooler''s lookup is made in the postgres database, not %', current_database();
  END IF;
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'roll_pooler_owner') AND EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'roll_pooler') THEN
    EXECUTE rules INTO ok USING body;
    IF ok THEN
      RETURN;
    END IF;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'roll_pooler_owner') THEN
    CREATE ROLE roll_pooler_owner NOLOGIN;
  END IF;
  ALTER ROLE roll_pooler_owner NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
  IF (SELECT rolpassword IS NULL FROM pg_authid WHERE rolname = 'roll_pooler_owner') THEN
    EXECUTE format('ALTER ROLE roll_pooler_owner PASSWORD %L', encode(sha256(convert_to(gen_random_uuid()::text || gen_random_uuid()::text, 'UTF8')), 'hex'));
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'roll_pooler') THEN
    CREATE ROLE roll_pooler LOGIN;
  END IF;
  ALTER ROLE roll_pooler LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS PASSWORD NULL;
  ALTER ROLE roll_pooler SET search_path = pg_catalog, pg_temp;
  IF current_setting('server_version_num')::int >= 170000 THEN
    ALTER ROLE roll_pooler SET event_triggers = off;
  END IF;
  -- Memberships either way, whoever granted them.
  FOR r IN SELECT m.roleid::regrole AS role, m.member::regrole AS member, m.grantor::regrole AS grantor
           FROM pg_auth_members m JOIN pg_roles o ON o.oid = m.roleid OR o.oid = m.member
           WHERE o.rolname IN ('roll_pooler', 'roll_pooler_owner') LOOP
    EXECUTE format('REVOKE %s FROM %s GRANTED BY %s CASCADE', r.role, r.member, r.grantor);
  END LOOP;
  -- Grants on pg_authid: none but the owner's six columns.
  FOR r IN SELECT DISTINCT CASE x.grantee WHEN 0 THEN 'PUBLIC' ELSE x.grantee::regrole::text END AS grantee
           FROM pg_attribute a, aclexplode(a.attacl) x WHERE a.attrelid = 'pg_catalog.pg_authid'::regclass
           UNION SELECT CASE x.grantee WHEN 0 THEN 'PUBLIC' ELSE x.grantee::regrole::text END
           FROM pg_class c, aclexplode(c.relacl) x WHERE c.oid = 'pg_catalog.pg_authid'::regclass AND x.grantee <> c.relowner LOOP
    EXECUTE format('REVOKE ALL ON pg_catalog.pg_authid FROM %s CASCADE', r.grantee);
  END LOOP;
  GRANT SELECT (rolname, rolpassword, rolcanlogin, rolsuper, rolreplication, rolvaliduntil) ON pg_catalog.pg_authid TO roll_pooler_owner;
  -- The schema and its function from nothing: their grants are only these.
  IF EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'roll_pooler') THEN
    DROP SCHEMA roll_pooler CASCADE;
  END IF;
  CREATE SCHEMA roll_pooler;
  REVOKE ALL ON SCHEMA roll_pooler FROM PUBLIC;
  GRANT USAGE ON SCHEMA roll_pooler TO roll_pooler;
  EXECUTE format('CREATE FUNCTION roll_pooler.lookup(who text) RETURNS TABLE (usename text, passwd text) '
                 'LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS %L', body);
  ALTER FUNCTION roll_pooler.lookup(text) OWNER TO roll_pooler_owner;
  REVOKE ALL ON FUNCTION roll_pooler.lookup(text) FROM PUBLIC;
  GRANT EXECUTE ON FUNCTION roll_pooler.lookup(text) TO roll_pooler;
  EXECUTE rules INTO ok USING body;
  IF NOT ok THEN
    RAISE EXCEPTION 'the pooler''s login lookup can''t be made as it must be (a grant or membership roll couldn''t take back): its logins stay refused';
  END IF;
END
$roll_pl$;"#
);

/// Startup options of every session roll opens for its own SQL as the project's superuser: it
/// runs as the superuser, and only the catalog's names resolve. The database's owner is a role
/// handed to customer code (a branch's app role, a writer through `roll_owner`), and an owner can
/// `ALTER DATABASE … SET` what a session starts with: `role = <itself>` (the superuser's session
/// would run as the owner, under the row-level security it set), `search_path` to a schema of its
/// own (where a function named as one roll calls would run as the superuser), or
/// `default_transaction_read_only` (roll's own writes fail). A setting sent at connect outranks
/// the database's and the role's, and is what `RESET` goes back to: `role=none` is the session's
/// own user. `row_security=off` makes row-level security an error for a session that isn't a
/// superuser, never a silent filter. From Postgres 17 no event trigger fires either: each is a
/// superuser's, but its function may be another's to rewrite (one made before roll kept those
/// from the app's roles), and it runs as the superuser whose DDL fires it. Every such session
/// also starts with [`NO_TRIGGERS`], which sets the role and row security again and checks it's
/// a superuser. The operator's own SQL keeps the database's settings, `role` included
/// ([`crate::SqlAs::Owner`]); [`take_back!`] resets the hazardous ones before it runs.
pub fn catalog_only(pg_version: u32) -> &'static str {
    if pg_version >= 17 {
        "-c role=none -c row_security=off -c default_transaction_read_only=off -c search_path=pg_catalog,pg_temp -c event_triggers=off"
    } else {
        "-c role=none -c row_security=off -c default_transaction_read_only=off -c search_path=pg_catalog,pg_temp"
    }
}

/// Extensions that only a superuser may make, which roll makes on a tenant's word
/// ([`crate::Control::create_extension`]) where tenants never hold the superuser. Each is in every
/// compute's image, and its script was read for what a database's owner could plant: it runs as
/// the superuser with `search_path` its schema (`public`, the owner's to write), and every name it
/// calls is the catalog's or one it makes itself (a function of the same signature there
/// already makes it fail, never run the owner's). Nothing that reaches the network (`dblink`,
/// `postgres_fdw`), the server's files (`file_fdw`, `adminpack`), WAL or raw pages
/// (`pg_walinspect`, `pageinspect`).
/// - `pg_stat_statements`: preloaded by every compute; `postgres_slow_queries` reads it.
pub const ROLL_MADE_EXTENSIONS: &[&str] = &["pg_stat_statements"];

/// Makes `name` (one of [`ROLL_MADE_EXTENSIONS`], so a plain identifier) in `public`, if it
/// isn't there: after [`NO_TRIGGERS`], on a session of roll's own.
pub fn extension_sql(name: &str) -> String {
    assert!(ROLL_MADE_EXTENSIONS.contains(&name), "{name} isn't an extension roll makes");
    format!("CREATE EXTENSION IF NOT EXISTS \"{name}\" WITH SCHEMA public")
}

/// `ROLE_SQL` for `role` with `password`, taking what `others` (the roles of the project's
/// other branches) own here too. The role gets the password's [`app_verifier`] (`secret`: the
/// deployment's), never the password itself.
pub fn role_sql(role: &str, password: &str, others: &[String], secret: &str) -> String {
    let quote = |v: &str| format!("'{}'", v.replace('\'', "''"));
    let others = format!("ARRAY[{}]::text[]", others.iter().map(|o| quote(o)).collect::<Vec<_>>().join(", "));
    ROLE_SQL.replace("{role}", &quote(role)).replace("{password}", &quote(&app_verifier(role, password, secret))).replace("{others}", &others)
}

/// A branch's own role's verifier: the same for the same role and password every time it's made
/// again (a restore, a reset, each deploy's `ensure_app_role`), so the keys the pooled URL holds
/// for it stay good (docs/postgres/pooled-url.md, decision 2). Its salt is keyed by `secret`, the
/// deployment's, so it's still one of its own for every role and deployment. A password roll
/// didn't make (anything but printable ASCII) gets a random salt, as [`scram_verifier`].
pub fn app_verifier(role: &str, password: &str, secret: &str) -> String {
    use roll_crypto::hmac::Mac;
    let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    m.update(b"roll app role salt\0");
    m.update(role.as_bytes());
    m.update(b"\0");
    m.update(password.as_bytes());
    let salt: [u8; 16] = m.finalize().into_bytes()[..16].try_into().unwrap();
    salted_verifier(password, &salt).unwrap_or_else(|| scram_verifier(password))
}

/// The verifier Postgres would store for `password` with `salt`, at its default 4,096
/// iterations. Only for a password SASLprep leaves as it is (printable ASCII): `None` for any
/// other.
fn salted_verifier(password: &str, salt: &[u8; 16]) -> Option<String> {
    use base64::Engine as _;
    use roll_crypto::hmac::Mac;
    use roll_crypto::sha2::Digest;
    const ITERATIONS: u32 = 4096;
    if !password.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return None;
    }
    let hmac = |key: &[u8], data: &[u8]| -> [u8; 32] {
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(key).expect("HMAC takes any key length");
        m.update(data);
        m.finalize().into_bytes().into()
    };
    // Hi(): PBKDF2 with HMAC-SHA-256, one block.
    let mut u = hmac(password.as_bytes(), &[&salt[..], &1u32.to_be_bytes()].concat());
    let mut salted = u;
    for _ in 1..ITERATIONS {
        u = hmac(password.as_bytes(), &u);
        salted = std::array::from_fn(|i| salted[i] ^ u[i]);
    }
    let stored: [u8; 32] = roll_crypto::sha2::Sha256::digest(hmac(&salted, b"Client Key")).into();
    let server = hmac(&salted, b"Server Key");
    let b64 = base64::engine::general_purpose::STANDARD;
    Some(format!("SCRAM-SHA-256${ITERATIONS}:{}${}:{}", b64.encode(salt), b64.encode(stored), b64.encode(server)))
}

/// A SCRAM-SHA-256 verifier for `password` (RFC 5802/7677:
/// `SCRAM-SHA-256$4096:<salt>$<StoredKey>:<ServerKey>`, as Postgres stores it). Postgres takes
/// it as a role's password, so the password itself never reaches the database: a statement
/// that fails is logged by the compute with its text.
pub fn scram_verifier(password: &str) -> String {
    postgres_protocol::password::scram_sha_256(password.as_bytes())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_roles_password_goes_to_postgres_as_a_verifier() {
        let password = crate::ids::new_password();
        let sql = super::role_sql("br_1", &password, &[], "deployment-secret");
        // Made again with the same password, the role keeps its verifier: the pooled URL's keys hold.
        assert_eq!(super::role_sql("br_1", &password, &[], "deployment-secret"), sql);
        assert_ne!(super::app_verifier("br_2", &password, "deployment-secret"), super::app_verifier("br_1", &password, "deployment-secret"));
        assert!(!sql.contains(&password));
        let verifier = sql.split("pw text := '").nth(1).and_then(|v| v.split('\'').next()).unwrap();
        let (head, keys) = verifier.split_once('$').and_then(|(m, rest)| Some((m, rest.split_once('$')?))).unwrap();
        assert_eq!(head, "SCRAM-SHA-256");
        let (iterations, salt) = keys.0.split_once(':').unwrap();
        assert_eq!(iterations, "4096");
        use base64::Engine as _;
        let b64 = |v: &str| base64::engine::general_purpose::STANDARD.decode(v).unwrap().len();
        assert_eq!(b64(salt), 16);
        let (stored, server) = keys.1.split_once(':').unwrap();
        assert_eq!((b64(stored), b64(server)), (32, 32));
    }

    /// A real client's proof (tokio-postgres' SCRAM) checks out against the verifier, as
    /// Postgres checks it: `SHA-256(ClientProof XOR HMAC(StoredKey, AuthMessage)) = StoredKey`.
    #[test]
    fn a_salted_verifier_is_what_postgres_would_store() {
        use base64::Engine as _;
        use roll_crypto::hmac::Mac;
        use postgres_protocol::authentication::sasl::{ChannelBinding, ScramSha256};
        use roll_crypto::sha2::Digest;
        let b64 = base64::engine::general_purpose::STANDARD;
        let v = super::salted_verifier("s3cret-Pass_1", &[7; 16]).unwrap();
        assert_eq!(super::salted_verifier("s3cret-Pass_1", &[7; 16]).as_ref(), Some(&v));
        assert_eq!(super::salted_verifier("with space", &[7; 16]), None);
        let (_, rest) = v.split_once(':').unwrap();
        let (salt, keys) = rest.split_once('$').unwrap();
        let stored = b64.decode(keys.split_once(':').unwrap().0).unwrap();
        let mut client = ScramSha256::new(b"s3cret-Pass_1", ChannelBinding::unsupported());
        let first = String::from_utf8(client.message().to_vec()).unwrap();
        let first_bare = first.strip_prefix("n,,").unwrap();
        let nonce = first_bare.split("r=").nth(1).unwrap();
        let server_first = format!("r={nonce}server,s={salt},i=4096");
        client.update(server_first.as_bytes()).unwrap();
        let last = String::from_utf8(client.message().to_vec()).unwrap();
        let (without_proof, proof) = last.rsplit_once(",p=").unwrap();
        let auth = format!("{first_bare},{server_first},{without_proof}");
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&stored).unwrap();
        m.update(auth.as_bytes());
        let signature = m.finalize().into_bytes();
        let key: Vec<u8> = b64.decode(proof).unwrap().iter().zip(signature).map(|(p, s)| p ^ s).collect();
        assert_eq!(roll_crypto::sha2::Sha256::digest(&key).to_vec(), stored);
    }
}
