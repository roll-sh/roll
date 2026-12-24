-- Tables that two concurrent transactions' DDL damaged before `txn/catmerge.rs` merged a table's
-- changes by what they are: run it in each database, as a superuser. It only reads (every row of every
-- table, several times). No rows and no warnings: nothing found.
--
--   twice      a column is there twice: both transactions changed it. The later one is the extra: the
--              rows hold nothing in it but what was written since.
--   not null   a NOT NULL constraint named after one column stands on another.
--   partition  a partition without an index its parent has.
--   values     a column holds values that aren't of its type: it was moved to the end, and the columns
--              after it one to the left. (A column of any text type takes any value, so it is its
--              neighbours that show it.)
--   duplicate  a unique index over rows with the same key: one was written by a transaction that didn't
--              know the index.
--   missing    an index without some of the table's rows, for the same reason (REINDEX puts them in).
--
-- What leaves no trace: columns of one type that changed places without a NOT NULL of their own, and
-- values lost to a new column's default or NULL. Compare those with what the application wrote.
SELECT 'twice' AS found, attrelid::regclass AS table, quote_ident(attname) AS column,
       'positions ' || string_agg(attnum::text, ', ' ORDER BY attnum) AS detail
FROM pg_attribute a JOIN pg_class c ON c.oid = attrelid
WHERE attnum > 0 AND NOT attisdropped AND c.oid >= 16384
GROUP BY attrelid, attname HAVING count(*) > 1
UNION ALL
SELECT 'not null', conrelid::regclass, quote_ident(a.attname), 'constraint ' || quote_ident(conname)
FROM pg_constraint k JOIN pg_class c ON c.oid = conrelid JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = conkey[1]
WHERE contype = 'n' AND c.oid >= 16384
  AND EXISTS (SELECT FROM pg_attribute o WHERE o.attrelid = c.oid AND o.attnum > 0 AND NOT o.attisdropped
              AND o.attname <> a.attname AND conname = c.relname || '_' || o.attname || '_not_null')
UNION ALL
SELECT 'partition', h.inhrelid::regclass, NULL, 'no part of ' || i.indexrelid::regclass
FROM pg_index i JOIN pg_class c ON c.oid = i.indrelid AND c.relkind = 'p' JOIN pg_inherits h ON h.inhparent = i.indrelid
WHERE i.indisvalid AND NOT h.inhdetachpending
  AND NOT EXISTS (SELECT FROM pg_index x JOIN pg_inherits p ON p.inhrelid = x.indexrelid
                  WHERE x.indrelid = h.inhrelid AND p.inhparent = i.indexrelid);

DO $$
DECLARE c record; n bigint;
BEGIN
  FOR c IN SELECT a.attrelid::regclass AS t, quote_ident(attname) AS col, format_type(atttypid, atttypmod) AS ty
           FROM pg_attribute a JOIN pg_class r ON r.oid = attrelid JOIN pg_type y ON y.oid = atttypid
           WHERE relkind IN ('r', 'm') AND r.oid >= 16384 AND attnum > 0 AND NOT attisdropped AND typcategory <> 'S'
             AND NOT EXISTS (SELECT FROM pg_attribute o WHERE o.attrelid = a.attrelid AND o.attname = a.attname AND o.attnum <> a.attnum AND NOT o.attisdropped)
           ORDER BY 1, attnum LOOP
    BEGIN
      EXECUTE format('SELECT count(*) FROM %s WHERE NOT pg_input_is_valid(%s::text, %L)', c.t, c.col, c.ty) INTO n;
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
    IF i.uniq THEN
      EXECUTE format('SELECT count(*) FROM (SELECT FROM %s WHERE (%s) AND %s GROUP BY %s HAVING count(*) > 1) d', i.t, i.pred, CASE WHEN i.nnd THEN 'true' ELSE cond END, keys) INTO n;
      IF n > 0 THEN
        RAISE WARNING 'duplicate: % of %: % keys more than once', i.ix, i.t, n;
      END IF;
    END IF;
    CONTINUE WHEN i.first = 0;
    cond := format('SELECT count(*) FROM %s WHERE (%s) AND %s IS NOT NULL', i.t, i.pred, pg_get_indexdef(i.oid, 1, false));
    EXECUTE cond INTO n;
    PERFORM set_config('enable_indexscan', 'on', true), set_config('enable_indexonlyscan', 'on', true), set_config('enable_seqscan', 'off', true);
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || cond INTO plan;
    -- (Another index may be the cheaper one for it: this one is then not looked at.)
    CONTINUE WHEN position(format('"Index Name": "%s"', i.name) IN plan::text) = 0;
    EXECUTE cond INTO m;
    IF m <> n THEN
      RAISE WARNING 'missing: % of %: % rows of %', i.ix, i.t, m, n;
    END IF;
  END LOOP;
END $$;
