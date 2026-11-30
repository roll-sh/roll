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
/// it), or a trigger's on a superuser's table that stays the superuser's (an extension's, another
/// superuser's). Its owner could rewrite its body, and the next DDL roll or the operator runs as
/// the superuser would run it.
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
             AND NOT EXISTS (SELECT 1 FROM pg_trigger g JOIN pg_class c ON c.oid = g.tgrelid JOIN pg_roles o ON o.oid = c.relowner
                             WHERE g.tgfoid = p.oid AND o.rolsuper AND (c.relowner <> me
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

/// The start of roll's own DDL as the project's superuser: only the catalog's names resolve, and
/// no trigger fires. `session_replication_role = replica` stops ordinary triggers, and event
/// triggers not set `ENABLE ALWAYS` (which only a superuser can set), on every major; from 17
/// `event_triggers = off` stops every event trigger. [`catalog_only`] sets that at connect too:
/// this is for the majors before it, and for rolld's own SQL through the `/query` route, which
/// connects as the operator's SQL does.
macro_rules! no_triggers {
    () => {
        "SET search_path = pg_catalog, pg_temp; SET session_replication_role = replica; \
         DO $roll_nt$ BEGIN IF current_setting('server_version_num')::int >= 170000 THEN SET event_triggers = off; END IF; END $roll_nt$; "
    };
}

/// [`no_triggers!`] as a value.
pub const NO_TRIGGERS: &str = no_triggers!();

/// Makes (or re-passwords) the role and gives it the app's objects: what the superuser owns,
/// and what the roles of the project's other branches (`{others}`: an array literal) own in
/// this branch's copy. `{role}` and `{password}` are quoted literals. Extension members, the
/// system schemas, and sequences owned by a column (they follow their table) are left as they
/// are. Only the catalog's names resolve, and no trigger fires. Changing an owner locks the
/// object: on a database in use (the root branch's, an app connected) it waits 10 s at most for
/// each, then fails with nothing changed, never queueing the app's queries behind a long
/// transaction.
pub const ROLE_SQL: &str = concat!(
    no_triggers!(),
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
  FOR me IN SELECT o.oid FROM pg_roles o WHERE o.rolname <> role AND (o.rolname = current_user OR (o.rolname = ANY (others) AND NOT o.rolsuper)) LOOP
"#,
    move_owned!(),
    "  END LOOP;\nEND\n$roll$;"
);

/// The database's owner role (`roll_owner`, no login, never a superuser): it takes the
/// database and the objects the project's superuser owns in the app's schemas, so SQL from a
/// token that may only write runs as a member of it, never as the superuser (docs/mcp.md,
/// decision 6). Idempotent and cheap after the first run; run before each such query, it also
/// takes what was made since through the superuser's own connection string, and replaces the
/// drop guard's function when its body isn't today's. Two at once are fine.
pub const OWNER_SQL: &str = concat!(
    no_triggers!(),
    r#"DO $roll$
DECLARE
  r record;
  me oid := (SELECT oid FROM pg_roles WHERE rolname = current_user);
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
"#,
    move_owned!(),
    "END\n$roll$;"
);

/// The roles a writer joins: every role that owns the database or something in the app's schemas,
/// except a predefined one, a superuser, one that may make roles, databases or replication connections or bypass
/// row security, and one that is a member (by any path) of a superuser or of the roles that run
/// programs or read and write the server's files. Membership in those would pass on more than
/// ownership.
pub const OWNERS_SQL: &str = r#"SELECT DISTINCT o.rolname FROM (
    SELECT n.nspowner AS owner FROM pg_namespace n WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
    UNION SELECT c.relowner FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
    UNION SELECT p.proowner FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
    UNION SELECT t.typowner FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
    UNION SELECT d.datdba FROM pg_database d WHERE d.datname = current_database()
) x JOIN pg_roles o ON o.oid = x.owner
WHERE NOT (o.rolsuper OR o.rolcreaterole OR o.rolcreatedb OR o.rolreplication OR o.rolbypassrls)
  AND o.rolname NOT LIKE 'roll\_wr\_%' AND o.rolname NOT LIKE 'roll\_ro\_%'
  -- Predefined roles take no members (pg_database_owner owns `public`: the database's owner, so
  -- the writer has it through roll_owner).
  AND o.rolname NOT LIKE 'pg\_%'
  AND NOT EXISTS (SELECT 1 FROM pg_roles s WHERE (s.rolsuper OR s.rolname IN ('pg_execute_server_program', 'pg_read_server_files', 'pg_write_server_files'))
                  AND s.oid <> o.oid AND pg_has_role(o.oid, s.oid, 'MEMBER'))"#;

/// Startup options of every session roll opens for its own SQL as the project's superuser: only
/// the catalog's names resolve. The database's owner is a role handed to customer code (a
/// branch's app role, a writer through `roll_owner`), and an owner can `ALTER DATABASE … SET
/// search_path` to a schema of its own, where a function named as one roll calls would run as
/// the superuser. A setting sent at connect outranks the database's and the role's, and is what
/// `RESET` goes back to. From Postgres 17 no event trigger fires either: each is a superuser's,
/// but its function may be another's to rewrite (one made before roll kept those from the app's
/// roles), and it runs as the superuser whose DDL fires it. Before 17 the SQL starts with
/// [`NO_TRIGGERS`] where it does DDL. The operator's own SQL keeps the database's path and its
/// triggers ([`crate::SqlAs::Owner`]).
pub fn catalog_only(pg_version: u32) -> &'static str {
    if pg_version >= 17 { "-c search_path=pg_catalog,pg_temp -c event_triggers=off" } else { "-c search_path=pg_catalog,pg_temp" }
}

/// `ROLE_SQL` for `role` with `password`, taking what `others` (the roles of the project's
/// other branches) own here too.
pub fn role_sql(role: &str, password: &str, others: &[String]) -> String {
    let quote = |v: &str| format!("'{}'", v.replace('\'', "''"));
    let others = format!("ARRAY[{}]::text[]", others.iter().map(|o| quote(o)).collect::<Vec<_>>().join(", "));
    ROLE_SQL.replace("{role}", &quote(role)).replace("{password}", &quote(password)).replace("{others}", &others)
}
