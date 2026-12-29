-- Tables that two concurrent transactions' DDL damaged before `txn/catmerge.rs` merged a table's
-- changes by what they are: run it in each database, as a superuser. It only reads (every row of every
-- table, several times). No rows and no warnings: nothing found, in what it looks at (the end of
-- this comment says what it doesn't).
--
-- WHOSE TABLES: it compares each index and each stored generated column with what their expressions give, so it runs the
-- functions in the index expressions, index predicates and generated columns of every table: each query over a table with
-- the rights of the table's owner, in a SECURITY DEFINER function (a temporary one), where no function can take back the
-- role of who runs this. The `rights` part reads catalogs only and runs none of them: `psql -v rights=1 -f
-- damaged-tables.sql` stops after it.
--
--   twice      a column is there twice: both transactions changed it. The later one is the extra: the
--              rows hold nothing in it but what was written since.
--   not null?  a NOT NULL constraint named after one column stands on another: it may be damage, or the
--              column was renamed and its old name given to a new one.
--   partition  a partition without an index its parent has.
--   invalid    an index no query reads: an upgrade of the index keys or a CREATE INDEX CONCURRENTLY could
--              not finish it. REINDEX says why, and makes it valid once that is mended.
--   no class   a PRIMARY KEY, UNIQUE or index on a type without a btree operator class (point, box, xml ..), which
--              builds before cand/a370-3 took and PostgreSQL doesn't. It goes on working. But no dump of it loads whole,
--              there or here: the rows do, the constraint and foreign keys to it don't. In its place: EXCLUDE USING gist
--              (col WITH ~=) for a point, box, circle or polygon, else a unique index on col::text.
--   old order  a table partitioned by an enum or another type whose order index key format 5 put right:
--              its rows are where the order before put them. Every partition is read. Its rows can be
--              loaded only through it: pg_dump --load-via-partition-root (18's does so by itself).
--   old place  a table partitioned by an expression over strings, made before cand/a371-67: its rows lie where the
--              database's default collation puts them, 18.6 puts them by the one the expression derives. Every query finds
--              them. A dump of it is loaded with --load-via-partition-root, and FROM .. TO bounds may be refused then. (Or a new
--              table whose key derives the default one beside a column that has another: nothing is wrong with that.)
--   values     a column holds values that aren't of its type: it was moved to the end, and the columns
--              after it one to the left. (A column of any text type takes any value, so it is its
--              neighbours that show it.) Or the ON UPDATE CASCADE of a foreign key between two types
--              wrote it, before cand/a370-8: 105.4 in a bigint, a time of day in a date, six letters
--              in a varchar(4). UPDATE t SET col = col::text::<the referenced type>::<its own> puts it
--              right (a value too big for the type has to be changed by hand).
--   duplicate  a unique index over rows with the same key: one was written by a transaction that didn't
--              know the index. Or, in a table partitioned by hash that is listed as `old order`: equal keys
--              went to two partitions, each with its own index, and still can. Remove the extra rows, then
--              dump and restore the table, or TRUNCATE and fill it: a new one refuses them.
--              Or the index is by a btree operator class of yours, whose function builds before cand/a370-15
--              didn't ask what a duplicate is: they took 5 beside -5 where it compares absolute values.
--   conflict   rows that an exclusion constraint or a key WITHOUT OVERLAPS doesn't let stand beside each other. Builds
--              before cand/a371-23 compared the texts of its columns without their collations ('a' beside 'A'), found
--              nothing in an SP-GiST index over strings, took an extension's operator by the session's search_path, and gave
--              a constraint added to a table that had partitions to none of them (`partition` lists those, and new rows go
--              on conflicting); before cand/a371-29 a key WITHOUT OVERLAPS could lack the partition key. Change or remove
--              rows until none is listed, then ALTER TABLE .. DROP CONSTRAINT and ADD it: one without the partition key is
--              refused, as in PostgreSQL.
--   missing    an index without some of the table's rows, for the same reason (REINDEX puts them in).
--   stale      an index with entries of rows the table doesn't have, or with other values than the rows have.
--              Before cand/a364-68 a foreign key's action (ON DELETE SET NULL, SET DEFAULT or CASCADE, ON UPDATE)
--              that waited for another session's UPDATE of the row wrote back what it had read before: that
--              UPDATE is lost, and its values are what the index still holds. Read them from it before REINDEX:
--              SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT col FROM t WHERE col IS NOT NULL.
--              Or CREATE INDEX CONCURRENTLY or REINDEX CONCURRENTLY built it, before cand/a371-7, while others wrote the
--              table: the rows are right then, and REINDEX is all it needs (`missing` and `entries` too).
--   outside    rows in a partition that its bounds don't let in: written by one that didn't know them.
--   orphans    rows whose foreign key refers to no row. (Before cand/a370-5 a DELETE or UPDATE of the
--              referenced row didn't find them through an index on a char(n) or an ICU collation's text.)
--              Of a temporal key (PERIOD): rows whose period the referenced ones don't cover. (Before
--              cand/a364-68 a reference was accepted to a row whose key another transaction was changing.)
--   names      a definition that names a type without its schema (a table's row type in a cast, or any type
--              of yours in a column definition list, XMLTABLE, JSON_TABLE or RETURNING), stored before
--              cand/a369-4: it means whatever type has that name on the search_path of whoever uses it. Make
--              it again (CREATE OR REPLACE VIEW, a new index, ALTER .. SET DEFAULT, ..).
--   (Tables and other objects recorded as an extension's by mistake, which DROP EXTENSION would drop and pg_dump leaves out,
--   aren't looked for here: extension-members.sql.)
--   rights     a right on an object of any kind that doesn't come from its owner, through whomever: the owner's
--              REVOKE doesn't reach it. (A column's right granted by who had the option on the whole table is one
--              when that option is gone: PostgreSQL leaves those too.) Its grantor may not grant it (a GRANT made beside ALTER ... OWNER TO, or
--              beside the REVOKE of the grant option it was made with, before cand/a364-69), or has the option by
--              a grant of their own only, to themselves or in a ring (before cand/a364-70). Listed by grantor, of a
--              ring one, with the statements that end them, to be run as a superuser: the owner grants the option
--              and takes it back, and what was granted by it with it. The grantor keeps the rights they had; if a
--              grantee should have the right, the owner has to grant it. (Not listed: what a member of a role
--              granted that has the option. It ends with that role's option, or not at all, as in PostgreSQL.)
--
-- And what a PL/pgSQL function wrote whose variable was named like a column, before cand/a367-61: the
-- variable stood for the column in the table's own expressions (under `variable_conflict = use_variable`).
-- Or what a session wrote with an `abs`, a `lower` or a `=` of somebody's before pg_catalog on its search_path, before
-- cand/a367-57: the table's expressions took that one. (What a DEFAULT gave it so can't be found.)
--   generated  a stored generated column holds something else than its expression gives (UPDATE the rows).
--   entries    a btree index on expressions or with a predicate lacks rows under the keys they give
--              (REINDEX). An entry too many for its predicate isn't found.
--
-- And definitions of a database that an older version made, whose names nobody can tell the meaning of any more
-- (they were stored without a schema, and none or several objects of the definition's owner or a superuser have
-- the name; the log named each when the database was first opened by a version that keeps meanings):
--   undecided  a view, or a table's default, CHECK, index, trigger, rule or policy, a domain or a function's
--              argument default or BEGIN ATOMIC body that fails when it is used: make it again. Each is planned,
--              none is run. Policies: those that apply to PUBLIC.
--
-- What can't be found: a table partitioned by an expression that was a call of a SQL function that only gives its
-- argument back, PARTITION BY .. (f(a)), was stored as partitioned by `a`. Compare pg_get_partkeydef(oid) of the
-- partitioned tables with what the application's scripts say; make such a table again (a new one with the key as
-- meant, INSERT .. SELECT, rename). No row is lost or found wrongly until then.
--
-- What leaves no trace: columns of one type that changed places without a NOT NULL of their own, and
-- values lost to a new column's default or NULL. Compare those with what the application wrote.
--
-- NOT LOOKED AT is not the same as not damaged. VACUUM the database first: without it the planner takes another index
-- for many. What an index holds is read of btree indexes only. One the planner still takes another for (two of the
-- same columns, say) is named in a NOTICE with the REINDEX that makes it right. So is every hash, hnsw and ivfflat
-- index: those can lack rows too if they were built CONCURRENTLY while others wrote the table (before cand/a371-7;
-- hnsw and ivfflat before cand/a371-9), and nothing here can tell. GIN, GiST, SP-GiST and BRIN indexes aren't looked at
-- either, and needn't be for that: their scans read the table's rows. Nor are the indexes of temporary and of TOAST tables.
-- (Names are read, and written, with their schemas. The caller's path is tried where a function in an index needs it.)
DO $$ BEGIN PERFORM set_config('damaged.path', current_setting('search_path'), false); END $$;
SET search_path = pg_catalog, pg_temp;
WITH RECURSIVE objects(kind, name, rel, owner, acl, whole) AS (
  SELECT CASE relkind WHEN 'S' THEN 'SEQUENCE' ELSE 'TABLE' END, oid::regclass::text, NULL::text, relowner, relacl, NULL::aclitem[] FROM pg_class WHERE relkind NOT IN ('i', 'I', 't', 'c')
  UNION ALL SELECT 'COLUMN', format('%s (%I)', attrelid::regclass, attname), attrelid::regclass::text, relowner, attacl, relacl FROM pg_attribute JOIN pg_class c ON c.oid = attrelid WHERE attacl IS NOT NULL
  UNION ALL SELECT 'SCHEMA', quote_ident(nspname), NULL, nspowner, nspacl, NULL FROM pg_namespace
  UNION ALL SELECT CASE prokind WHEN 'p' THEN 'PROCEDURE' ELSE 'FUNCTION' END, oid::regprocedure::text, NULL, proowner, proacl, NULL FROM pg_proc
  UNION ALL SELECT 'TYPE', oid::regtype::text, NULL, typowner, typacl, NULL FROM pg_type t WHERE NOT EXISTS (SELECT FROM pg_type e WHERE e.typarray = t.oid)
  UNION ALL SELECT 'LANGUAGE', quote_ident(lanname), NULL, lanowner, lanacl, NULL FROM pg_language
  UNION ALL SELECT 'FOREIGN DATA WRAPPER', quote_ident(fdwname), NULL, fdwowner, fdwacl, NULL FROM pg_foreign_data_wrapper
  UNION ALL SELECT 'FOREIGN SERVER', quote_ident(srvname), NULL, srvowner, srvacl, NULL FROM pg_foreign_server
  UNION ALL SELECT 'LARGE OBJECT', oid::text, NULL, lomowner, lomacl, NULL FROM pg_largeobject_metadata
  UNION ALL SELECT 'DATABASE', quote_ident(datname), NULL, datdba, datacl, NULL FROM pg_database
  UNION ALL SELECT 'TABLESPACE', quote_ident(spcname), NULL, spcowner, spcacl, NULL FROM pg_tablespace
  UNION ALL SELECT 'PARAMETER', parname, NULL, 10, paracl, NULL FROM pg_parameter_acl
), rights AS MATERIALIZED (
  SELECT kind, name, rel, owner, a.* FROM objects, aclexplode(acl) a
), options AS MATERIALIZED (
  SELECT kind, name, owner, a.* FROM objects, aclexplode(acl || whole) a WHERE is_grantable
), based(kind, name, privilege_type, who) AS (
  -- (Who has the option from the owner, through whomever. A member of a role that has it may grant too.)
  SELECT DISTINCT kind, name, privilege_type, owner FROM options
  UNION
  SELECT o.kind, o.name, o.privilege_type, o.grantee FROM based b JOIN options o USING (kind, name, privilege_type) WHERE pg_has_role(o.grantor, b.who, 'USAGE')
), loose AS MATERIALIZED (
  SELECT r.* FROM rights r
  WHERE grantor <> owner AND NOT EXISTS (SELECT FROM based b WHERE (b.kind, b.name, b.privilege_type) = (r.kind, r.name, r.privilege_type) AND pg_has_role(r.grantor, b.who, 'USAGE'))
), resting(kind, name, privilege_type, who, on_who) AS (
  -- (Whose grants fall with those of `on_who`: a REVOKE .. CASCADE takes them along.)
  SELECT DISTINCT kind, name, privilege_type, grantor, grantor FROM loose
  UNION
  SELECT l.kind, l.name, l.privilege_type, l.grantee, r.on_who FROM resting r JOIN loose l USING (kind, name, privilege_type) WHERE l.is_grantable AND l.grantor = r.who
), listed AS (
  -- (Of a ring, whose every grantor takes all the others along, one.)
  SELECT l.*, (SELECT count(*) FROM resting r JOIN loose o ON (o.kind, o.name, o.privilege_type, o.grantor) = (r.kind, r.name, r.privilege_type, r.who)
               WHERE (r.kind, r.name, r.privilege_type, r.on_who) = (l.kind, l.name, l.privilege_type, l.grantor) AND r.who <> l.grantor) AS more,
         EXISTS (SELECT FROM rights x WHERE (x.kind, x.name, x.privilege_type, x.grantee, x.grantor) = (l.kind, l.name, l.privilege_type, l.grantor, l.owner)) AS has
  FROM loose l
  WHERE NOT EXISTS (SELECT FROM resting r WHERE (r.kind, r.name, r.privilege_type, r.who) = (l.kind, l.name, l.privilege_type, l.grantor) AND r.on_who <> l.grantor
    AND EXISTS (SELECT FROM loose o WHERE (o.kind, o.name, o.privilege_type, o.grantor) = (r.kind, r.name, r.privilege_type, r.on_who))
    AND (r.on_who < l.grantor OR NOT EXISTS (SELECT FROM resting b WHERE (b.kind, b.name, b.privilege_type, b.who, b.on_who) = (r.kind, r.name, r.privilege_type, r.on_who, l.grantor))))
), grantors AS (
  SELECT kind, name, rel, grantor, privilege_type, has, max(more) AS more, string_agg(CASE grantee WHEN 0 THEN 'PUBLIC' ELSE grantee::regrole::text END, ', ' ORDER BY grantee) AS grantees
  FROM listed GROUP BY kind, name, rel, grantor, privilege_type, has
), told AS (
  SELECT kind, name, grantor, grantees, has, max(more) AS more, string_agg(privilege_type, ', ' ORDER BY privilege_type) AS list,
         string_agg(privilege_type || CASE kind WHEN 'COLUMN' THEN substr(name, length(rel) + 1) ELSE '' END, ', ' ORDER BY privilege_type) AS what,
         CASE kind WHEN 'COLUMN' THEN 'TABLE ' || rel ELSE kind || ' ' || name END AS object
  FROM grantors GROUP BY kind, name, rel, grantor, grantees, has)
SELECT 'rights' AS found, NULL::regclass AS table, NULL::text AS column,
       format('%s on %s %s for %s, granted by %s%s: ', list, kind, name, grantees, grantor::regrole, CASE WHEN more > 0 THEN format(' (with it go %s more)', more) END) ||
       format('GRANT %1$s ON %2$s TO %3$s WITH GRANT OPTION; REVOKE %4$s%1$s ON %2$s FROM %3$s CASCADE;', what, object, grantor::regrole, CASE WHEN has THEN 'GRANT OPTION FOR ' ELSE '' END) AS detail
FROM told
ORDER BY 4;
\if :{?rights}
  \quit
\endif
-- Each query over a table as the table's owner, with the search_path it is given: the caller's own only there.
CREATE FUNCTION pg_temp.count_as_owner(q text, path text) RETURNS bigint LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
  AS 'DECLARE n bigint; BEGIN PERFORM set_config(''search_path'', path, true); EXECUTE q INTO n; RETURN n; END';
CREATE FUNCTION pg_temp.sums_as_owner(q text, path text, OUT n bigint, OUT s numeric) LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
  AS 'BEGIN PERFORM set_config(''search_path'', path, true); EXECUTE q INTO n, s; END';
CREATE FUNCTION pg_temp.plan_as_owner(q text, path text) RETURNS json LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
  AS 'DECLARE p json; BEGIN PERFORM set_config(''search_path'', path, true); EXECUTE ''EXPLAIN (FORMAT JSON) '' || q INTO p; RETURN p; END';
CREATE PROCEDURE pg_temp.as_owner(t regclass) LANGUAGE plpgsql AS $$
DECLARE o name := (SELECT rolname FROM pg_roles JOIN pg_class c ON c.relowner = pg_roles.oid WHERE c.oid = t);
BEGIN
  EXECUTE format('ALTER FUNCTION pg_temp.count_as_owner(text, text) OWNER TO %I', o);
  EXECUTE format('ALTER FUNCTION pg_temp.sums_as_owner(text, text) OWNER TO %I', o);
  EXECUTE format('ALTER FUNCTION pg_temp.plan_as_owner(text, text) OWNER TO %I', o);
END $$;
SELECT 'twice' AS found, attrelid::regclass AS table, quote_ident(attname) AS column,
       'positions ' || string_agg(attnum::text, ', ' ORDER BY attnum) AS detail
FROM pg_attribute a JOIN pg_class c ON c.oid = attrelid
WHERE attnum > 0 AND NOT attisdropped AND c.oid >= 16384
GROUP BY attrelid, attname HAVING count(*) > 1
UNION ALL
SELECT 'not null?', conrelid::regclass, quote_ident(a.attname), 'constraint ' || quote_ident(conname)
FROM pg_constraint k JOIN pg_class c ON c.oid = conrelid JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = conkey[1]
WHERE contype = 'n' AND c.oid >= 16384
  AND EXISTS (SELECT FROM pg_attribute o WHERE o.attrelid = c.oid AND o.attnum > 0 AND NOT o.attisdropped
              AND o.attname <> a.attname AND conname = c.relname || '_' || o.attname || '_not_null')
UNION ALL
SELECT 'partition', h.inhrelid::regclass, NULL, 'no part of ' || i.indexrelid::regclass
FROM pg_index i JOIN pg_class c ON c.oid = i.indrelid AND c.relkind = 'p' JOIN pg_inherits h ON h.inhparent = i.indrelid
  JOIN pg_class part ON part.oid = h.inhrelid AND part.relkind <> 'f'
WHERE i.indisvalid AND NOT h.inhdetachpending
  AND NOT EXISTS (SELECT FROM pg_index x JOIN pg_inherits p ON p.inhrelid = x.indexrelid
                  WHERE x.indrelid = h.inhrelid AND p.inhparent = i.indexrelid)
UNION ALL
SELECT 'invalid', indrelid::regclass, NULL, 'index ' || indexrelid::regclass || CASE
         WHEN indisunique AND indisready THEN ', unique: rows hold duplicates, new ones are refused'
         WHEN indisunique THEN ', unique: it has no entries to find duplicates by'
         ELSE '' END
FROM pg_index JOIN pg_class ON oid = indexrelid
WHERE NOT indisvalid AND relkind = 'i' AND oid >= 16384
UNION ALL
SELECT 'no class', indrelid::regclass, NULL, 'index ' || indexrelid::regclass || CASE WHEN indisprimary THEN ', its primary key' ELSE '' END
FROM pg_index JOIN pg_class ON oid = indexrelid
WHERE 0 = ANY(indclass::oid[]) AND relkind IN ('i', 'I') AND oid >= 16384
UNION ALL
SELECT 'old order', partrelid::regclass, NULL, 'left in the order, or hashed, as builds before had it'
FROM pg_partitioned_table WHERE array_length(partclass::oid[], 1) > partnatts
UNION ALL
SELECT 'old place', partrelid::regclass, NULL, 'placed under the default collation: ' || pg_get_partkeydef(partrelid)
FROM pg_partitioned_table, pg_get_expr(partexprs, partrelid) e
WHERE EXISTS (SELECT FROM generate_series(0, partnatts - 1) i WHERE partattrs[i] = 0 AND partcollation[i] = 'pg_catalog."default"'::regcollation)
  AND (e ~* '\mcollate\M' OR EXISTS (SELECT FROM pg_attribute WHERE attrelid = partrelid AND attnum > 0 AND NOT attisdropped
                                       AND attcollation NOT IN (0, 'pg_catalog."default"'::regcollation) AND strpos(e, quote_ident(attname)) > 0));

DO $$
DECLARE c record; n bigint; path text := 'pg_catalog, pg_temp';
BEGIN
  -- (A domain's values as its base type's: those from before a check that isn't valid may break it.
  -- Composite types, and arrays of domains, may hold such: not looked at.)
  FOR c IN WITH RECURSIVE base(of, typ) AS (
             SELECT oid, oid FROM pg_type
             UNION ALL
             SELECT of, typbasetype FROM base JOIN pg_type ON oid = typ WHERE typtype = 'd')
           SELECT a.attrelid::regclass AS t, quote_ident(attname) AS col,
                  CASE WHEN y.oid = atttypid THEN format_type(atttypid, atttypmod) ELSE format_type(y.oid, NULL) END AS ty,
                  CASE WHEN y.typname IN ('int2', 'int4', 'int8') THEN 'numeric' WHEN y.typname = 'float4' THEN 'float8' WHEN y.typname = 'date' THEN 'timestamp' END AS near
           FROM pg_attribute a JOIN pg_class r ON r.oid = attrelid JOIN base b ON b.of = atttypid JOIN pg_type y ON y.oid = b.typ AND y.typtype <> 'd'
           WHERE relkind IN ('r', 'm') AND r.oid >= 16384 AND attnum > 0 AND NOT attisdropped AND (y.typcategory <> 'S' OR y.typname IN ('varchar', 'bpchar') AND atttypmod > 4)
             AND y.typtype <> 'c' AND NOT EXISTS (SELECT FROM pg_type e WHERE e.oid = y.typelem AND y.typcategory = 'A' AND e.typtype IN ('c', 'd'))
             AND NOT EXISTS (SELECT FROM pg_attribute o WHERE o.attrelid = a.attrelid AND o.attname = a.attname AND o.attnum <> a.attnum AND NOT o.attisdropped)
           ORDER BY 1, attnum LOOP
    BEGIN
      -- (What it holds as text, read as the column's type, is the same text again.)
      CALL pg_temp.as_owner(c.t);
      n := pg_temp.count_as_owner(format('SELECT count(*) FROM %s WHERE CASE WHEN pg_input_is_valid(%2$s::text, %3$L) THEN %2$s::text::%3$s::text <> %2$s::text ELSE %2$s IS NOT NULL END', c.t, c.col, c.ty), path);
    EXCEPTION WHEN OTHERS THEN
      RAISE WARNING 'values: %.% (%): %', c.t, c.col, c.ty, SQLERRM;
      CONTINUE;
    END;
    IF n > 0 THEN
      RAISE WARNING 'values: %.% (%): % rows hold something else', c.t, c.col, c.ty, n;
    ELSIF c.near IS NOT NULL THEN
      -- (A numeric 7 in a bigint reads as 7: a cast that takes the column's type at its word fails on it.)
      BEGIN
        n := pg_temp.count_as_owner(format('SELECT count(%s::%s) FROM %s', c.col, c.near, c.t), path);
      EXCEPTION WHEN OTHERS THEN
        RAISE WARNING 'values: %.% (%): some rows hold a value of another type that looks the same: %', c.t, c.col, c.ty, SQLERRM;
      END;
    END IF;
  END LOOP;
END $$;

DO $$
DECLARE i record; keys text; cond text; n bigint; m bigint; a numeric; b numeric; plan json; cols text; way text; names text; same text; path text;
BEGIN
  FOR i IN SELECT x.indexrelid::regclass AS ix, x.indrelid::regclass AS t, amname FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid JOIN pg_am a ON a.oid = c.relam
           WHERE x.indexrelid >= 16384 AND c.relkind = 'i' AND amname IN ('hash', 'hnsw', 'ivfflat') AND indisvalid AND c.relpersistence <> 't' ORDER BY 1 LOOP
    RAISE NOTICE 'not looked at: % of %, a % index. If it was built CONCURRENTLY: REINDEX INDEX %;', i.ix, i.t, i.amname, i.ix;
  END LOOP;
  FOR i IN SELECT x.indexrelid::regclass AS ix, x.indnatts AS natts, x.indrelid::regclass AS t, c.relname AS name, x.indisunique AS uniq, x.indnullsnotdistinct AS nnd, c.relkind = 'I' AS parted,
                  x.indnkeyatts AS n, x.indexrelid AS oid, x.indkey[0] AS first, coalesce(pg_get_expr(indpred, indrelid), 'true') AS pred,
                  EXISTS (SELECT FROM pg_opclass o JOIN pg_amproc ON amprocfamily = opcfamily AND amprocnum = 1 AND amproclefttype = opcintype AND amprocrighttype = opcintype
                                 JOIN pg_proc f ON f.oid = amproc JOIN pg_language l ON l.oid = prolang
                          WHERE o.oid = ANY(x.indclass::oid[]) AND f.oid >= 16384 AND lanname NOT IN ('c', 'internal')) AS made
           FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid JOIN pg_am a ON a.oid = c.relam
           WHERE x.indexrelid >= 16384 AND (c.relkind = 'i' OR c.relkind = 'I' AND indisunique) AND amname = 'btree' AND indisvalid AND indisready
             AND c.relnamespace <> 'pg_toast'::regnamespace AND c.relpersistence <> 't' AND 0 <> ALL(indclass::oid[])
           ORDER BY 1 LOOP
    CALL pg_temp.as_owner(i.t);
    <<way>> FOR pass IN 1..2 LOOP BEGIN
      path := CASE pass WHEN 1 THEN 'pg_catalog, pg_temp' ELSE current_setting('damaged.path') END;
      SELECT string_agg('(' || pg_get_indexdef(i.oid, k, false) || ')', ', '),
             string_agg('(' || pg_get_indexdef(i.oid, k, false) || ') IS NOT NULL', ' AND ') INTO keys, cond FROM generate_series(1, i.n) k;
      PERFORM set_config('enable_indexscan', 'off', true), set_config('enable_indexonlyscan', 'off', true), set_config('enable_bitmapscan', 'off', true), set_config('enable_seqscan', 'on', true);
      IF i.uniq AND i.made THEN
        -- (Each row beside the one before it in the classes' order, by their functions.)
        SELECT string_agg(format('(%s) AS c%s', pg_get_indexdef(i.oid, k, false), k), ', '), string_agg(format('c%s, lag(c%1$s) OVER w AS p%1$s', k), ', '),
               string_agg(format('c%s USING OPERATOR(%I.%s)', k, n.nspname, p.oprname), ', '),
               string_agg(format('CASE WHEN c%s IS NULL OR p%1$s IS NULL THEN c%1$s IS NULL AND p%1$s IS NULL ELSE %s(c%1$s, p%1$s) = 0 END', k, amproc::oid::regproc), ' AND ')
          INTO keys, names, way, same
          FROM generate_series(1, i.n) k JOIN pg_index x ON x.indexrelid = i.oid JOIN pg_opclass o ON o.oid = x.indclass[k - 1]
            JOIN pg_amop ON amopfamily = opcfamily AND amopstrategy = 1 AND amoplefttype = opcintype AND amoprighttype = opcintype
            JOIN pg_operator p ON p.oid = amopopr JOIN pg_namespace n ON n.oid = p.oprnamespace
            JOIN pg_amproc ON amprocfamily = opcfamily AND amprocnum = 1 AND amproclefttype = opcintype AND amprocrighttype = opcintype;
        n := pg_temp.count_as_owner(format('SELECT count(*) FROM (SELECT %s, lag(1) OVER w AS row FROM (SELECT %s FROM %s WHERE (%s) AND %s) x WINDOW w AS (ORDER BY %s)) y WHERE row = 1 AND %s',
                       names, keys, i.t, i.pred, CASE WHEN i.nnd THEN 'true' ELSE cond END, way, same), path);
        IF n > 0 THEN
          RAISE WARNING 'duplicate: % of %: % rows with the key of another, by its operator class', i.ix, i.t, n;
        END IF;
      ELSIF i.uniq THEN
        n := pg_temp.count_as_owner(format('SELECT count(*) FROM (SELECT FROM %s WHERE (%s) AND %s GROUP BY %s HAVING count(*) > 1) d', i.t, i.pred, CASE WHEN i.nnd THEN 'true' ELSE cond END, keys), path);
        IF n > 0 THEN
          RAISE WARNING 'duplicate: % of %: % keys more than once', i.ix, i.t, n;
        END IF;
      END IF;
      EXIT way WHEN i.first = 0 OR i.parted;
      IF i.made THEN
        RAISE NOTICE 'not looked at but for duplicates: % of %, by an operator class of yours. REINDEX INDEX %;', i.ix, i.t, i.ix;
        EXIT way;
      END IF;
      -- (How many rows, and what they hold in the index's columns: an index-only scan says what the entries do. In the
      -- index's order and without a sort, so that no index of fewer or other columns is taken.)
      SELECT string_agg(pg_get_indexdef(i.oid, k, false), ', '), string_agg('c' || k, ', '),
             string_agg(CASE WHEN k <= i.n THEN format('%s%s%s', pg_get_indexdef(i.oid, k, false), CASE WHEN pg_index_column_has_property(i.ix, k, 'desc') THEN ' DESC' ELSE '' END,
                                                       CASE WHEN pg_index_column_has_property(i.ix, k, 'nulls_first') THEN ' NULLS FIRST' ELSE ' NULLS LAST' END) END, ', ')
        INTO cols, names, way FROM generate_series(1, i.natts) k WHERE (SELECT indkey[k - 1] FROM pg_index WHERE indexrelid = i.oid) <> 0;
      cond := format('SELECT count(*), sum(hashtextextended(ROW(%s)::text, 0)::numeric) FROM (SELECT %s FROM %s WHERE (%s) AND %s IS NOT NULL', names, cols, i.t, i.pred, pg_get_indexdef(i.oid, 1, false));
      SELECT * INTO n, a FROM pg_temp.sums_as_owner(format('%s OFFSET 0) x(%s)', cond, names), path);
      cond := format('%s ORDER BY %s OFFSET 0) x(%s)', cond, way, names);
      m := NULL;
      PERFORM set_config('enable_indexscan', 'on', true), set_config('enable_indexonlyscan', 'on', true), set_config('enable_seqscan', 'off', true), set_config('enable_sort', 'off', true);
      plan := pg_temp.plan_as_owner(cond, path);
      IF position(format('"Index Name": %s', to_json(i.name::text)) IN plan::text) = 0 THEN
        RAISE NOTICE 'not looked at: % of %, another index stands in for it (not after a VACUUM, maybe). REINDEX INDEX %;', i.ix, i.t, i.ix;
      ELSE
        SELECT * INTO m, b FROM pg_temp.sums_as_owner(cond, path);
      END IF;
      PERFORM set_config('enable_sort', 'on', true);
      EXIT way WHEN m IS NULL;
      IF m < n THEN
        RAISE WARNING 'missing: % of %: % rows of %', i.ix, i.t, m, n;
      ELSIF m > n THEN
        RAISE WARNING 'stale: % of %: entries of % rows, the table has %', i.ix, i.t, m, n;
      ELSIF a IS DISTINCT FROM b THEN
        RAISE WARNING 'stale: % of %: its entries hold other values than the rows', i.ix, i.t;
      END IF;
      EXIT way;
    EXCEPTION WHEN OTHERS THEN
      -- (A function in it calls another without its schema: once more with the caller's search_path.)
      CONTINUE way WHEN pass = 1 AND SQLSTATE IN ('42883', '42P01', '42704', '42703');
      RAISE NOTICE 'not looked at: % of %: %', i.ix, i.t, SQLERRM;
      EXIT way;
    END; END LOOP;
  END LOOP;
END $$;

DO $$
DECLARE i record; keys text; same text; n bigint;
BEGIN
  FOR i IN SELECT k.conname, k.conrelid::regclass AS t, k.conexclop, x.indexrelid AS oid, x.indnkeyatts AS n, coalesce(pg_get_expr(indpred, indrelid), 'true') AS pred
           FROM pg_constraint k JOIN pg_index x ON x.indexrelid = k.conindid JOIN pg_class c ON c.oid = k.conrelid
           WHERE conexclop IS NOT NULL AND conparentid = 0 AND conrelid >= 16384 AND c.relpersistence <> 't'
             -- (No other was damaged so: it compares what has other bytes as equal, has rows in several tables, or is by such an index or operator.)
             AND (c.relkind = 'p' OR EXISTS (SELECT FROM pg_class ix JOIN pg_am m ON m.oid = ix.relam WHERE ix.oid = x.indexrelid AND amname = 'spgist')
                  OR EXISTS (SELECT FROM unnest(k.conexclop) o WHERE o >= 16384) OR EXISTS (SELECT FROM pg_attribute WHERE attrelid = x.indexrelid AND atttypid = 'bpchar'::regtype AND atttypmod = -1)
                  OR EXISTS (SELECT FROM pg_collation l WHERE l.oid = ANY(x.indcollation::oid[]) AND NOT collisdeterministic))
           ORDER BY k.conrelid::regclass::text, conname LOOP
    <<way>> FOR pass IN 1..2 LOOP BEGIN
      PERFORM set_config('search_path', CASE pass WHEN 1 THEN 'pg_catalog, pg_temp' ELSE current_setting('damaged.path') END, true);
      SELECT string_agg(format('(%s)%s AS c%s', pg_get_indexdef(i.oid, k, false), CASE WHEN l.oid IS NULL OR l.collname = 'default' THEN '' ELSE format(' COLLATE %I.%I', m.nspname, l.collname) END, k), ', '),
             string_agg(format('a.c%s OPERATOR(%I.%s) b.c%1$s', k, n.nspname, p.oprname), ' AND ')
        INTO keys, same
        FROM generate_series(1, i.n) k JOIN pg_index x ON x.indexrelid = i.oid JOIN pg_operator p ON p.oid = i.conexclop[k] JOIN pg_namespace n ON n.oid = p.oprnamespace
          LEFT JOIN pg_collation l ON l.oid = x.indcollation[k - 1] LEFT JOIN pg_namespace m ON m.oid = l.collnamespace;
      EXECUTE format('WITH k AS MATERIALIZED (SELECT tableoid AS o, ctid AS r, %s FROM %s WHERE (%s)) SELECT count(*) FROM k a WHERE EXISTS (SELECT FROM k b WHERE (a.o, a.r) <> (b.o, b.r) AND %s)', keys, i.t, i.pred, same) INTO n;
      IF n > 0 THEN
        RAISE WARNING 'conflict: % of %: % rows', quote_ident(i.conname), i.t, n;
      END IF;
      EXIT way;
    EXCEPTION WHEN OTHERS THEN
      CONTINUE way WHEN pass = 1 AND SQLSTATE IN ('42883', '42P01', '42704', '42703');
      RAISE NOTICE 'not looked at: % of %: %', quote_ident(i.conname), i.t, SQLERRM;
      EXIT way;
    END; END LOOP;
  END LOOP;
END $$;

DO $$
DECLARE c record; i record; keys text; same text; given text; q text; n bigint; plan json; path text;
BEGIN
  FOR c IN SELECT a.attrelid::regclass AS t, quote_ident(attname) AS col, pg_get_expr(adbin, adrelid) AS expr, format_type(atttypid, atttypmod) AS ty
           FROM pg_attribute a JOIN pg_class r ON r.oid = attrelid JOIN pg_attrdef d ON adrelid = attrelid AND adnum = attnum
           WHERE relkind = 'r' AND r.oid >= 16384 AND attgenerated = 's' AND NOT attisdropped ORDER BY 1, attnum LOOP
    n := 0;
    <<way>> FOR pass IN 1..2 LOOP BEGIN
      path := CASE pass WHEN 1 THEN 'pg_catalog, pg_temp' ELSE current_setting('damaged.path') END;
      CALL pg_temp.as_owner(c.t);
      n := pg_temp.count_as_owner(format('SELECT count(*) FROM ONLY %s WHERE %s::text IS DISTINCT FROM (%s)::%s::text', c.t, c.col, c.expr, c.ty), path);
      EXIT way;
    EXCEPTION WHEN OTHERS THEN
      CONTINUE way WHEN pass = 1 AND SQLSTATE IN ('42883', '42P01', '42704', '42703');
      RAISE WARNING 'generated: %.%: %', c.t, c.col, SQLERRM;
      EXIT way;
    END; END LOOP;
    IF n > 0 THEN
      RAISE WARNING 'generated: %.%: % rows hold something else', c.t, c.col, n;
    END IF;
  END LOOP;
  -- (Each key the rows give, looked for in the index itself; keys with a NULL aren't.)
  PERFORM set_config('enable_seqscan', 'off', true), set_config('enable_hashjoin', 'off', true), set_config('enable_mergejoin', 'off', true),
          set_config('enable_material', 'off', true), set_config('enable_memoize', 'off', true), set_config('enable_tidscan', 'off', true), set_config('enable_nestloop', 'on', true),
          set_config('enable_indexscan', 'on', true), set_config('enable_indexonlyscan', 'on', true), set_config('enable_bitmapscan', 'on', true);
  FOR i IN SELECT x.indexrelid::regclass AS ix, x.indrelid::regclass AS t, r.relname AS name, x.indexrelid AS oid, x.indnkeyatts AS n,
                  coalesce(pg_get_expr(indpred, indrelid), 'true') AS pred
           FROM pg_index x JOIN pg_class r ON r.oid = x.indexrelid JOIN pg_am a ON a.oid = r.relam
           WHERE x.indexrelid >= 16384 AND r.relkind = 'i' AND amname = 'btree' AND indisvalid AND indisready
             AND r.relpersistence <> 't' AND (indexprs IS NOT NULL OR indpred IS NOT NULL) ORDER BY 1 LOOP
    SELECT string_agg(format('(%s) AS k%s', pg_get_indexdef(i.oid, k, false), k), ', '),
           string_agg(format('(%s) = o.k%s', pg_get_indexdef(i.oid, k, false), k), ' AND '),
           string_agg(format('(%s) IS NOT NULL', pg_get_indexdef(i.oid, k, false)), ' AND ') INTO keys, same, given FROM generate_series(1, i.n) k;
    q := format('SELECT count(*) FROM (SELECT ctid AS at, %s FROM ONLY %s WHERE (%s) AND %s) o WHERE (SELECT count(*) FROM ONLY %2$s WHERE (%3$s) AND %5$s AND ctid = o.at) = 0',
                keys, i.t, i.pred, given, same);
    n := 0;
    <<way>> FOR pass IN 1..2 LOOP BEGIN
      path := CASE pass WHEN 1 THEN 'pg_catalog, pg_temp' ELSE current_setting('damaged.path') END;
      CALL pg_temp.as_owner(i.t);
      plan := pg_temp.plan_as_owner(q, path);
      IF NOT jsonb_path_exists(plan::jsonb, '$.** ? (@."Index Name" == $ix && @."Index Cond" like_regex " = ")', jsonb_build_object('ix', i.name)) THEN
        RAISE NOTICE 'entries: % of % not looked at: another index is cheaper for its keys. REINDEX INDEX %;', i.ix, i.t, i.ix;
        EXIT way;
      END IF;
      n := pg_temp.count_as_owner(q, path);
      EXIT way;
    EXCEPTION WHEN OTHERS THEN
      CONTINUE way WHEN pass = 1 AND SQLSTATE IN ('42883', '42P01', '42704', '42703');
      RAISE WARNING 'entries: % of %: %', i.ix, i.t, SQLERRM;
      EXIT way;
    END; END LOOP;
    IF n > 0 THEN
      RAISE WARNING 'entries: % of %: % rows aren''t under their keys', i.ix, i.t, n;
    END IF;
  END LOOP;
END $$;

DO $$
DECLARE r record; n bigint; pairs text; nulls text; period text;
BEGIN
  FOR r IN SELECT oid::regclass AS t, pg_get_partition_constraintdef(oid) AS bounds FROM pg_class
           WHERE relispartition AND relkind = 'r' AND oid >= 16384 ORDER BY 1 LOOP
    CONTINUE WHEN r.bounds IS NULL;
    CALL pg_temp.as_owner(r.t);
    n := pg_temp.count_as_owner(format('SELECT count(*) FROM ONLY %s WHERE (%s) IS FALSE', r.t, r.bounds), 'pg_catalog, pg_temp');
    IF n > 0 THEN
      RAISE WARNING 'outside: %: % rows its bounds leave out', r.t, n;
    END IF;
  END LOOP;
  FOR r IN SELECT k.* FROM pg_constraint k WHERE contype = 'f' AND convalidated AND conparentid = 0 AND conrelid >= 16384
             AND coalesce((to_jsonb(k) ->> 'conenforced')::bool, true)
           ORDER BY conrelid::regclass::text, conname LOOP
    -- (Compared as the foreign key does: by its own operator, under the referenced column's collation.)
    SELECT string_agg(format('p.%I OPERATOR(%s.%s) c.%I', b.attname, o.oprnamespace::regnamespace, o.oprname, a.attname)
                      || CASE WHEN b.attcollation <> 0 AND a.attcollation <> b.attcollation THEN ' COLLATE ' || b.attcollation::regcollation ELSE '' END, ' AND '),
           string_agg(format('c.%I IS NOT NULL', a.attname), ' AND ') INTO pairs, nulls
      FROM unnest(r.conkey, r.confkey, r.conpfeqop) AS u(k, f, op) JOIN pg_operator o ON o.oid = u.op
      JOIN pg_attribute a ON a.attrelid = r.conrelid AND a.attnum = u.k JOIN pg_attribute b ON b.attrelid = r.confrelid AND b.attnum = u.f;
    -- (Two tables, maybe of two owners: as whoever runs this then, if only built-in types are compared.)
    pairs := format('SELECT count(*) FROM %s c WHERE %s AND NOT EXISTS (SELECT FROM %s p WHERE %s)', r.conrelid::regclass, nulls, r.confrelid::regclass, pairs);
    BEGIN
      IF coalesce((to_jsonb(r) ->> 'conperiod')::bool, false) THEN
        -- (The last column is the period: its rows together have to cover it.)
        SELECT string_agg(format('p.%I = c.%I', b.attname, a.attname), ' AND ') FILTER (WHERE u.n < cardinality(r.conkey)),
               format('SELECT count(*) FROM %1$s c WHERE %2$s AND NOT coalesce((SELECT c.%3$I <@ range_agg(p.%4$I) FROM %5$s p WHERE p.%4$I && c.%3$I AND ', r.conrelid::regclass, nulls,
                      max(a.attname) FILTER (WHERE u.n = cardinality(r.conkey)), max(b.attname) FILTER (WHERE u.n = cardinality(r.conkey)), r.confrelid::regclass) INTO pairs, period
          FROM unnest(r.conkey, r.confkey) WITH ORDINALITY AS u(k, f, n)
          JOIN pg_attribute a ON a.attrelid = r.conrelid AND a.attnum = u.k JOIN pg_attribute b ON b.attrelid = r.confrelid AND b.attnum = u.f;
        pairs := period || pairs || '), false)';
      END IF;
      IF (SELECT count(DISTINCT relowner) FROM pg_class WHERE oid IN (r.conrelid, r.confrelid)) = 1 THEN
        CALL pg_temp.as_owner(r.conrelid);
        n := pg_temp.count_as_owner(pairs, 'pg_catalog, pg_temp');
      ELSIF EXISTS (SELECT FROM pg_attribute WHERE (attrelid = r.conrelid AND attnum = ANY (r.conkey) OR attrelid = r.confrelid AND attnum = ANY (r.confkey)) AND atttypid >= 16384) THEN
        RAISE NOTICE 'orphans: % of % not looked at: its tables have two owners, and a key a type of theirs', r.conname, r.conrelid::regclass;
        CONTINUE;
      ELSE
        EXECUTE pairs INTO n;
      END IF;
    EXCEPTION WHEN OTHERS THEN
      RAISE WARNING 'orphans: % of %: %', r.conname, r.conrelid::regclass, SQLERRM;
      CONTINUE;
    END;
    IF n > 0 THEN
      RAISE WARNING 'orphans: % of %: % rows', r.conname, r.conrelid::regclass, n;
    END IF;
  END LOOP;
END $$;

DO $$
DECLARE d record; m text;
BEGIN
  -- (What is stored with its schema shows it where only pg_catalog is on the path.)
  PERFORM set_config('search_path', 'pg_catalog', true);
  FOR d IN SELECT 'index ' || indexrelid::regclass AS what, pg_get_indexdef(indexrelid) AS def FROM pg_index WHERE indexrelid >= 16384
           UNION ALL SELECT 'view ' || oid::regclass, pg_get_viewdef(oid) FROM pg_class WHERE relkind IN ('v', 'm') AND oid >= 16384
           UNION ALL SELECT 'constraint ' || quote_ident(conname) || coalesce(' of ' || nullif(conrelid, 0)::regclass, ' of ' || contypid::regtype), pg_get_constraintdef(oid) FROM pg_constraint WHERE contype = 'c' AND oid >= 16384
           UNION ALL SELECT format('default of %s.%I', adrelid::regclass, attname), pg_get_expr(adbin, adrelid) FROM pg_attrdef JOIN pg_attribute ON attrelid = adrelid AND attnum = adnum WHERE adrelid >= 16384
           UNION ALL SELECT format('policy %I of %s', polname, polrelid::regclass), concat_ws(' ', pg_get_expr(polqual, polrelid), pg_get_expr(polwithcheck, polrelid)) FROM pg_policy
           UNION ALL SELECT format('trigger %I of %s', tgname, tgrelid::regclass), pg_get_triggerdef(oid) FROM pg_trigger WHERE NOT tgisinternal
           UNION ALL SELECT format('rule %I of %s', rulename, ev_class::regclass), pg_get_ruledef(oid) FROM pg_rewrite WHERE rulename <> '_RETURN' AND oid >= 16384
           UNION ALL SELECT format('statistics %s.%I', stxnamespace::regnamespace, stxname), pg_get_statisticsobjdef(oid) FROM pg_statistic_ext
           UNION ALL SELECT 'function ' || oid::regprocedure, pg_get_functiondef(oid) FROM pg_proc WHERE prosqlbody IS NOT NULL AND oid >= 16384 LOOP
    SELECT string_agg(DISTINCT x[1], ', ') INTO m FROM regexp_matches(d.def, '::("[^"]+"|[a-z_][a-z0-9_$]*)(?![a-z0-9_$."])', 'g') x
      WHERE to_regtype(x[1]) IS NULL AND EXISTS (SELECT FROM pg_type WHERE typname = btrim(x[1], '"') AND oid >= 16384);
    IF m IS NOT NULL THEN
      RAISE WARNING 'names: % names the type % without its schema', d.what, m;
    ELSIF d.def IS NULL THEN
      RAISE WARNING 'names: % can''t be shown: a name in it isn''t found', d.what;
    END IF;
  END LOOP;
  FOR d IN SELECT oid::regclass AS v FROM pg_class WHERE relkind IN ('v', 'm') AND oid >= 16384 ORDER BY 1 LOOP
    BEGIN
      CALL pg_temp.as_owner(d.v);
      PERFORM pg_temp.plan_as_owner(format('SELECT * FROM %s', d.v), 'pg_catalog, pg_temp');
    EXCEPTION WHEN undefined_object OR undefined_function OR undefined_table OR undefined_column THEN
      RAISE WARNING 'names: view %: %', d.v, SQLERRM;
    END;
  END LOOP;
END $$;

DO $$
DECLARE r record; q text; as_role name; w text;
BEGIN
  FOR r IN SELECT c.oid::regclass::text AS t, relkind::text AS kind, relrowsecurity AS rls, rolname AS owner FROM pg_class c JOIN pg_roles o ON o.oid = relowner
           WHERE relkind IN ('r', 'p', 'v', 'm') AND c.oid >= 16384 AND relpersistence <> 't'
           UNION ALL
           SELECT format_type(y.oid, NULL), 'domain', false, rolname FROM pg_type y JOIN pg_roles o ON o.oid = typowner WHERE typtype = 'd' AND y.oid >= 16384
           UNION ALL
           SELECT p.oid::regproc || '(' || coalesce((SELECT string_agg('NULL::' || format_type(a, NULL), ', ' ORDER BY n) FROM unnest(proargtypes::oid[]) WITH ORDINALITY u(a, n)
                    WHERE n <= pronargs - k), '') || ')', 'function', false, rolname
           FROM pg_proc p JOIN pg_roles o ON o.oid = proowner, generate_series(0, pronargdefaults) k
           WHERE p.oid >= 16384 AND prokind = 'f' AND prorettype <> ALL ('{trigger,event_trigger,internal}'::regtype[]) AND (prosqlbody IS NOT NULL AND k = 0 OR k > 0)
             AND NOT EXISTS (SELECT FROM unnest(proargtypes::oid[]) a JOIN pg_type y ON y.oid = a WHERE typtype = 'p')
           ORDER BY 2, 1 LOOP
    FOR q, as_role IN SELECT * FROM (VALUES
        ('SELECT * FROM ' || r.t, r.owner, r.kind IN ('r', 'p', 'v', 'm')), ('INSERT INTO ' || r.t || ' DEFAULT VALUES', r.owner, r.kind IN ('r', 'p', 'v')),
        ('DELETE FROM ' || r.t, r.owner, r.kind IN ('r', 'p')),
        ('SELECT * FROM ' || r.t, 'pg_read_all_data', r.rls), ('INSERT INTO ' || r.t || ' DEFAULT VALUES', 'pg_write_all_data', r.rls),
        ('SELECT NULL::' || r.t, r.owner, r.kind = 'domain'), ('SELECT ' || r.t, r.owner, r.kind = 'function')) v(q, o, yes) WHERE yes LOOP
      BEGIN
        EXECUTE format('ALTER FUNCTION pg_temp.plan_as_owner(text, text) OWNER TO %I', as_role);
        PERFORM pg_temp.plan_as_owner(q, 'pg_catalog, pg_temp');
      EXCEPTION
        WHEN object_not_in_prerequisite_state THEN
          GET STACKED DIAGNOSTICS w = MESSAGE_TEXT;
          -- (A view nobody can write to says so with the same code.)
          IF w NOT LIKE 'cannot insert into view%' THEN
            RAISE WARNING 'undecided: % (%): %', r.t, q, w;
          END IF;
        WHEN OTHERS THEN NULL;
      END;
    END LOOP;
  END LOOP;
END $$;
DROP PROCEDURE pg_temp.as_owner(regclass);
DROP FUNCTION pg_temp.count_as_owner(text, text), pg_temp.sums_as_owner(text, text), pg_temp.plan_as_owner(text, text);
RESET search_path;
