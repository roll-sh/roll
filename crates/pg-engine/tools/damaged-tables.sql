-- Tables that two concurrent transactions' DDL damaged before `txn/catmerge.rs` merged a table's
-- changes by what they are: run it in each database, as a superuser. It only reads (every row of every
-- table, several times). No rows and no warnings: nothing found.
--
--   twice      a column is there twice: both transactions changed it. The later one is the extra: the
--              rows hold nothing in it but what was written since.
--   not null?  a NOT NULL constraint named after one column stands on another: it may be damage, or the
--              column was renamed and its old name given to a new one.
--   partition  a partition without an index its parent has.
--   values     a column holds values that aren't of its type: it was moved to the end, and the columns
--              after it one to the left. (A column of any text type takes any value, so it is its
--              neighbours that show it.)
--   duplicate  a unique index over rows with the same key: one was written by a transaction that didn't
--              know the index.
--   missing    an index without some of the table's rows, for the same reason (REINDEX puts them in).
--   outside    rows in a partition that its bounds don't let in: written by one that didn't know them.
--   orphans    rows whose foreign key refers to no row.
--
-- And what a PL/pgSQL function wrote whose variable was named like a column, before cand/a367-61: the
-- variable stood for the column in the table's own expressions (under `variable_conflict = use_variable`).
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
-- What leaves no trace: columns of one type that changed places without a NOT NULL of their own, and
-- values lost to a new column's default or NULL. Compare those with what the application wrote.
--
-- Indexes, generated columns and domains call their owners' functions: each query over a table runs as the
-- table's owner, in a SECURITY DEFINER function (a temporary one), where no function can take back the role
-- of who runs this. They run with an empty search_path: one that relies on another path is a warning.
CREATE FUNCTION pg_temp.count_as_owner(q text) RETURNS bigint LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
  AS 'DECLARE n bigint; BEGIN EXECUTE q INTO n; RETURN n; END';
CREATE FUNCTION pg_temp.plan_as_owner(q text) RETURNS json LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
  AS 'DECLARE p json; BEGIN EXECUTE ''EXPLAIN (FORMAT JSON) '' || q INTO p; RETURN p; END';
CREATE PROCEDURE pg_temp.as_owner(t regclass) LANGUAGE plpgsql AS $$
DECLARE o name := (SELECT rolname FROM pg_roles JOIN pg_class c ON c.relowner = pg_roles.oid WHERE c.oid = t);
BEGIN
  EXECUTE format('ALTER FUNCTION pg_temp.count_as_owner(text) OWNER TO %I', o);
  EXECUTE format('ALTER FUNCTION pg_temp.plan_as_owner(text) OWNER TO %I', o);
END $$;
SELECT set_config('search_path', '', false);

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
                  WHERE x.indrelid = h.inhrelid AND p.inhparent = i.indexrelid);

DO $$
DECLARE c record; n bigint;
BEGIN
  -- (A domain's values as its base type's: those from before a check that isn't valid may break it.
  -- Composite types, and arrays of domains, may hold such: not looked at.)
  FOR c IN WITH RECURSIVE base(of, typ) AS (
             SELECT oid, oid FROM pg_type
             UNION ALL
             SELECT of, typbasetype FROM base JOIN pg_type ON oid = typ WHERE typtype = 'd')
           SELECT a.attrelid::regclass AS t, quote_ident(attname) AS col,
                  CASE WHEN y.oid = atttypid THEN format_type(atttypid, atttypmod) ELSE format_type(y.oid, NULL) END AS ty
           FROM pg_attribute a JOIN pg_class r ON r.oid = attrelid JOIN base b ON b.of = atttypid JOIN pg_type y ON y.oid = b.typ AND y.typtype <> 'd'
           WHERE relkind IN ('r', 'm') AND r.oid >= 16384 AND attnum > 0 AND NOT attisdropped AND y.typcategory <> 'S'
             AND y.typtype <> 'c' AND NOT EXISTS (SELECT FROM pg_type e WHERE e.oid = y.typelem AND y.typcategory = 'A' AND e.typtype IN ('c', 'd'))
             AND NOT EXISTS (SELECT FROM pg_attribute o WHERE o.attrelid = a.attrelid AND o.attname = a.attname AND o.attnum <> a.attnum AND NOT o.attisdropped)
           ORDER BY 1, attnum LOOP
    BEGIN
      CALL pg_temp.as_owner(c.t);
      n := pg_temp.count_as_owner(format('SELECT count(*) FROM %s WHERE NOT pg_input_is_valid(%s::text, %L)', c.t, c.col, c.ty));
    EXCEPTION WHEN OTHERS THEN
      RAISE WARNING 'values: %.% (%): %', c.t, c.col, c.ty, SQLERRM;
      CONTINUE;
    END;
    IF n > 0 THEN
      RAISE WARNING 'values: %.% (%): % rows hold something else', c.t, c.col, c.ty, n;
    END IF;
  END LOOP;
END $$;

DO $$
DECLARE i record; keys text; cond text; n bigint; m bigint; plan json;
BEGIN
  FOR i IN SELECT x.indexrelid::regclass AS ix, x.indrelid::regclass AS t, c.relname AS name, x.indisunique AS uniq, x.indnullsnotdistinct AS nnd,
                  x.indnkeyatts AS n, x.indexrelid AS oid, x.indkey[0] AS first, coalesce(pg_get_expr(indpred, indrelid), 'true') AS pred
           FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid JOIN pg_am a ON a.oid = c.relam
           WHERE x.indexrelid >= 16384 AND c.relkind = 'i' AND amname = 'btree' AND indisvalid AND indisready
             AND c.relnamespace <> 'pg_toast'::regnamespace AND c.relpersistence <> 't'
           ORDER BY 1 LOOP
    SELECT string_agg('(' || pg_get_indexdef(i.oid, k, false) || ')', ', '),
           string_agg('(' || pg_get_indexdef(i.oid, k, false) || ') IS NOT NULL', ' AND ') INTO keys, cond FROM generate_series(1, i.n) k;
    PERFORM set_config('enable_indexscan', 'off', true), set_config('enable_indexonlyscan', 'off', true), set_config('enable_bitmapscan', 'off', true), set_config('enable_seqscan', 'on', true);
    CALL pg_temp.as_owner(i.t);
    IF i.uniq THEN
      n := pg_temp.count_as_owner(format('SELECT count(*) FROM (SELECT FROM %s WHERE (%s) AND %s GROUP BY %s HAVING count(*) > 1) d', i.t, i.pred, CASE WHEN i.nnd THEN 'true' ELSE cond END, keys));
      IF n > 0 THEN
        RAISE WARNING 'duplicate: % of %: % keys more than once', i.ix, i.t, n;
      END IF;
    END IF;
    CONTINUE WHEN i.first = 0;
    cond := format('SELECT count(*) FROM %s WHERE (%s) AND %s IS NOT NULL', i.t, i.pred, pg_get_indexdef(i.oid, 1, false));
    n := pg_temp.count_as_owner(cond);
    PERFORM set_config('enable_indexscan', 'on', true), set_config('enable_indexonlyscan', 'on', true), set_config('enable_seqscan', 'off', true);
    plan := pg_temp.plan_as_owner(cond);
    -- (Another index may be the cheaper one for it: this one is then not looked at.)
    CONTINUE WHEN position(format('"Index Name": "%s"', i.name) IN plan::text) = 0;
    m := pg_temp.count_as_owner(cond);
    IF m <> n THEN
      RAISE WARNING 'missing: % of %: % rows of %', i.ix, i.t, m, n;
    END IF;
  END LOOP;
END $$;

DO $$
DECLARE c record; i record; keys text; same text; given text; q text; n bigint; plan json;
BEGIN
  FOR c IN SELECT a.attrelid::regclass AS t, quote_ident(attname) AS col, pg_get_expr(adbin, adrelid) AS expr, format_type(atttypid, atttypmod) AS ty
           FROM pg_attribute a JOIN pg_class r ON r.oid = attrelid JOIN pg_attrdef d ON adrelid = attrelid AND adnum = attnum
           WHERE relkind = 'r' AND r.oid >= 16384 AND attgenerated = 's' AND NOT attisdropped ORDER BY 1, attnum LOOP
    BEGIN
      CALL pg_temp.as_owner(c.t);
      n := pg_temp.count_as_owner(format('SELECT count(*) FROM ONLY %s WHERE %s::text IS DISTINCT FROM (%s)::%s::text', c.t, c.col, c.expr, c.ty));
    EXCEPTION WHEN OTHERS THEN
      RAISE WARNING 'generated: %.%: %', c.t, c.col, SQLERRM;
      CONTINUE;
    END;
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
    BEGIN
      CALL pg_temp.as_owner(i.t);
      plan := pg_temp.plan_as_owner(q);
      IF NOT jsonb_path_exists(plan::jsonb, '$.** ? (@."Index Name" == $ix && @."Index Cond" like_regex " = ")', jsonb_build_object('ix', i.name)) THEN
        RAISE NOTICE 'entries: % of % not looked at: another index is cheaper for its keys', i.ix, i.t;
        CONTINUE;
      END IF;
      n := pg_temp.count_as_owner(q);
    EXCEPTION WHEN OTHERS THEN
      RAISE WARNING 'entries: % of %: %', i.ix, i.t, SQLERRM;
      CONTINUE;
    END;
    IF n > 0 THEN
      RAISE WARNING 'entries: % of %: % rows aren''t under their keys', i.ix, i.t, n;
    END IF;
  END LOOP;
END $$;

DO $$
DECLARE r record; n bigint; pairs text; nulls text;
BEGIN
  FOR r IN SELECT oid::regclass AS t, pg_get_partition_constraintdef(oid) AS bounds FROM pg_class
           WHERE relispartition AND relkind = 'r' AND oid >= 16384 ORDER BY 1 LOOP
    CONTINUE WHEN r.bounds IS NULL;
    CALL pg_temp.as_owner(r.t);
    n := pg_temp.count_as_owner(format('SELECT count(*) FROM ONLY %s WHERE (%s) IS FALSE', r.t, r.bounds));
    IF n > 0 THEN
      RAISE WARNING 'outside: %: % rows its bounds leave out', r.t, n;
    END IF;
  END LOOP;
  FOR r IN SELECT k.* FROM pg_constraint k WHERE contype = 'f' AND convalidated AND conparentid = 0 AND conrelid >= 16384
             AND NOT coalesce((to_jsonb(k) ->> 'conperiod')::bool, false) AND coalesce((to_jsonb(k) ->> 'conenforced')::bool, true)
           ORDER BY conrelid::regclass::text, conname LOOP
    SELECT string_agg(format('p.%I = c.%I', b.attname, a.attname), ' AND '), string_agg(format('c.%I IS NOT NULL', a.attname), ' AND ') INTO pairs, nulls
      FROM unnest(r.conkey, r.confkey) AS u(k, f)
      JOIN pg_attribute a ON a.attrelid = r.conrelid AND a.attnum = u.k JOIN pg_attribute b ON b.attrelid = r.confrelid AND b.attnum = u.f;
    -- (Two tables, maybe of two owners: as whoever runs this then, if only built-in types are compared.)
    pairs := format('SELECT count(*) FROM %s c WHERE %s AND NOT EXISTS (SELECT FROM %s p WHERE %s)', r.conrelid::regclass, nulls, r.confrelid::regclass, pairs);
    IF (SELECT count(DISTINCT relowner) FROM pg_class WHERE oid IN (r.conrelid, r.confrelid)) = 1 THEN
      CALL pg_temp.as_owner(r.conrelid);
      n := pg_temp.count_as_owner(pairs);
    ELSIF EXISTS (SELECT FROM pg_attribute WHERE (attrelid = r.conrelid AND attnum = ANY (r.conkey) OR attrelid = r.confrelid AND attnum = ANY (r.confkey)) AND atttypid >= 16384) THEN
      RAISE NOTICE 'orphans: % of % not looked at: its tables have two owners, and a key a type of theirs', r.conname, r.conrelid::regclass;
      CONTINUE;
    ELSE
      EXECUTE pairs INTO n;
    END IF;
    IF n > 0 THEN
      RAISE WARNING 'orphans: % of %: % rows', r.conname, r.conrelid::regclass, n;
    END IF;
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
        EXECUTE format('ALTER FUNCTION pg_temp.plan_as_owner(text) OWNER TO %I', as_role);
        PERFORM pg_temp.plan_as_owner(q);
      EXCEPTION
        WHEN object_not_in_prerequisite_state THEN
          GET STACKED DIAGNOSTICS w = MESSAGE_TEXT;
          RAISE WARNING 'undecided: % (%): %', r.t, q, w;
        WHEN OTHERS THEN NULL;
      END;
    END LOOP;
  END LOOP;
END $$;
DROP PROCEDURE pg_temp.as_owner(regclass);
DROP FUNCTION pg_temp.count_as_owner(text), pg_temp.plan_as_owner(text);
RESET search_path;
