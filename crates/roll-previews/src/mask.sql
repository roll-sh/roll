-- The functions a masking transaction makes for itself (`mask.rs`), in its own session's
-- `pg_temp`: gone with the connection, and nothing the branch's role made can stand in for one.
-- No body holds the salt: it's an argument, so it's in no catalog row.

-- `format`, `postcode` and `phone`: every digit becomes a digit, every ASCII letter a letter of
-- its case, and a character past ASCII one of its own 32 (the code points from its multiple of 32:
-- an accented or Cyrillic capital stays one). Everything else stays where it is, and so do the
-- first `keep` digits (`phone`: a country code), so length, separators and character classes are
-- the value's own.
--
-- One-to-one: the characters that change are read 16 at a time as one number (each position its
-- own radix) and put through a keyed Feistel permutation of that number's range (8 rounds, each
-- keyed by 60 bits of SHA-256 over the salt, the halves' sizes, the round and the other half); a
-- later 16 is keyed by the ones before it, as they were (so values that start with the same 16
-- start with the same 16 here). Two different values never come out the same, so a unique index
-- holds. (The hash is written out in each round: calling a function for it doubled the rewrite's
-- time.)
CREATE FUNCTION pg_temp.roll_format(salt text, v text, keep int) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $roll$
DECLARE
  ch text[] := string_to_array(v, NULL);
  n constant int := coalesce(array_length(ch, 1), 0);
  at int[]; digit int[]; radix int[]; base int[];  -- the 16 being read: where, what, of how many, from which code point
  m int := 0;                                      -- how many of them so far
  c int; kept int := 0; h int;
  l bigint; r bigint; a bigint; b bigint;
  key text := salt; pre text; nxt text;
BEGIN
  IF v IS NULL THEN RETURN NULL; END IF;
  FOR p IN 1..n + 1 LOOP
    IF p <= n THEN
      c := ascii(ch[p]);
      IF c BETWEEN 48 AND 57 THEN
        IF kept < keep THEN kept := kept + 1; CONTINUE; END IF;
        m := m + 1; at[m] := p; digit[m] := c - 48; radix[m] := 10; base[m] := 48;
      ELSIF c BETWEEN 97 AND 122 THEN m := m + 1; at[m] := p; digit[m] := c - 97; radix[m] := 26; base[m] := 97;
      ELSIF c BETWEEN 65 AND 90 THEN m := m + 1; at[m] := p; digit[m] := c - 65; radix[m] := 26; base[m] := 65;
      ELSIF c > 127 THEN m := m + 1; at[m] := p; digit[m] := c % 32; radix[m] := 32; base[m] := c - c % 32;
      ELSE CONTINUE;
      END IF;
      CONTINUE WHEN m < 16;
    END IF;
    CONTINUE WHEN m = 0;
    h := m / 2;  -- the left half's size
    l := 0; a := 1; r := 0; b := 1;
    FOR k IN 1..h LOOP l := l * radix[k] + digit[k]; a := a * radix[k]; END LOOP;
    FOR k IN h + 1..m LOOP r := r * radix[k] + digit[k]; b := b * radix[k]; END LOOP;
    -- What may follow is keyed by this 16 as it was.
    IF m = 16 THEN nxt := md5(key || ':' || l || ':' || r); END IF;
    pre := key || ':' || a || ':' || b || ':';
    FOR i IN 0..7 LOOP
      IF i % 2 = 1 THEN r := (r + ('x' || substr(encode(sha256(convert_to(pre || i || ':' || l, 'UTF8')), 'hex'), 1, 15))::bit(60)::bigint) % b;
      ELSIF a > 1 THEN l := (l + ('x' || substr(encode(sha256(convert_to(pre || i || ':' || r, 'UTF8')), 'hex'), 1, 15))::bit(60)::bigint) % a;
      END IF;
    END LOOP;
    FOR k IN REVERSE m..h + 1 LOOP ch[at[k]] := chr(base[k] + (r % radix[k])::int); r := r / radix[k]; END LOOP;
    FOR k IN REVERSE h..1 LOOP ch[at[k]] := chr(base[k] + (l % radix[k])::int); l := l / radix[k]; END LOOP;
    key := salt || nxt;
    m := 0;
  END LOOP;
  RETURN array_to_string(ch, '');
END
$roll$;

-- A value set aside (`park`) and taken back (`unpark`). A one-to-one rule writes values of the
-- kind the column already holds, so a row's new value can be one a row not yet rewritten still
-- has, which a unique index refuses though no two rows end up the same: such a column is
-- rewritten to its new values set aside, then to the values themselves (`mask.rs`).
--
-- Set aside: the first character moved to the last private-use plane, so the length stays the
-- value's own. Values aren't expected to start in that plane; one that does is taken back moved
-- too (masked all the same, but two such could then be one, and the mask fail). Only where the
-- database's encoding has the plane (UTF-8).
CREATE FUNCTION pg_temp.roll_park(v text) RETURNS text LANGUAGE sql IMMUTABLE AS $roll$
  SELECT CASE WHEN v <> '' AND ascii(v) < 65536 AND getdatabaseencoding() = 'UTF8' THEN chr(1048576 + ascii(v)) || substr(v, 2) ELSE v END
$roll$;
CREATE FUNCTION pg_temp.roll_unpark(v text) RETURNS text LANGUAGE sql IMMUTABLE AS $roll$
  SELECT CASE WHEN ascii(v) >= 1048576 THEN chr(ascii(v) - 1048576) || substr(v, 2) ELSE v END
$roll$;

-- One text value under `rule`. The word-list rules pick by a keyed hash of the value (many
-- values share a pick, so none is found again from one); where a unique index covers the column
-- (`uniq`) two rows could get one pick, so there the value is replaced one-to-one instead, as
-- `format` does. `park`: a one-to-one rule's value comes back set aside (`roll_park`).
CREATE FUNCTION pg_temp.roll_mask(rule text, salt text, v text, uniq boolean, park boolean) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $roll$
DECLARE
  h bytea;
  o text;
BEGIN
  IF v IS NULL THEN RETURN NULL; END IF;
  CASE
    WHEN rule = 'redact' THEN RETURN '***';
    WHEN rule = 'hash' THEN RETURN md5(salt || v);
    WHEN rule = 'email' THEN RETURN 'user-' || left(md5(salt || v), 12) || '@example.invalid';
    WHEN rule LIKE 'fixed:%' THEN RETURN substr(rule, 7);
    WHEN rule = 'phone' THEN o := pg_temp.roll_format(salt, v, coalesce(char_length(substring(v from '^\+([0-9]{1,3})[^0-9]')), 0));
    WHEN rule IN ('format', 'postcode') OR uniq THEN o := pg_temp.roll_format(salt, v, 0);
    ELSE NULL;
  END CASE;
  IF o IS NOT NULL THEN RETURN CASE WHEN park THEN pg_temp.roll_park(o) ELSE o END; END IF;
  h := sha256(convert_to(salt || ':' || v, 'UTF8'));
  RETURN CASE rule
    WHEN 'first_name' THEN split_part(:first:, ' ', 1 + get_byte(h, 0) % 128)
    WHEN 'last_name' THEN split_part(:last:, ' ', 1 + get_byte(h, 1) % 128)
    WHEN 'name' THEN split_part(:first:, ' ', 1 + get_byte(h, 0) % 128) || ' ' || split_part(:last:, ' ', 1 + get_byte(h, 1) % 128)
    WHEN 'city' THEN split_part(:city:, ' ', 1 + get_byte(h, 2) % 128)
    WHEN 'street' THEN (1 + (get_byte(h, 5) * 256 + get_byte(h, 6)) % 998) || ' ' || split_part(:street:, ' ', 1 + get_byte(h, 3) % 64) || ' ' || split_part(:way:, ' ', 1 + get_byte(h, 4) % 8)
    WHEN 'address' THEN (1 + (get_byte(h, 5) * 256 + get_byte(h, 6)) % 998) || ' ' || split_part(:street:, ' ', 1 + get_byte(h, 3) % 64) || ' ' || split_part(:way:, ' ', 1 + get_byte(h, 4) % 8)
                        || ', ' || split_part(:city:, ' ', 1 + get_byte(h, 2) % 128)
  END;
END
$roll$;

-- A JSON value's scalars under `rule`, objects and arrays walked whole (nothing under a masked
-- path stays as it was). A null stays a null, and `null` writes one. A number stays a number
-- under the rules that keep a value's shape; every other rule writes a string.
--
-- `how` (`roll_unique_path`): 0 as the rule writes; 1 one-to-one (`roll_mask`'s `uniq`); 2
-- one-to-one and set aside (`roll_park`; a number as a string whose first character is moved one
-- plane lower, plane 15, so it comes back a number); 3 masks nothing: what 2 set aside is taken
-- back (a string that starts in plane 15 and isn't a number without it stays as it is).
CREATE FUNCTION pg_temp.roll_mask_leaf(j jsonb, rule text, salt text, how int) RETURNS jsonb LANGUAGE plpgsql IMMUTABLE AS $roll$
DECLARE
  t constant text := jsonb_typeof(j);
  v text;
  c int;
BEGIN
  IF t = 'object' THEN
    RETURN coalesce((SELECT jsonb_object_agg(key, pg_temp.roll_mask_leaf(value, rule, salt, how)) FROM jsonb_each(j)), '{}');
  ELSIF t = 'array' THEN
    RETURN coalesce((SELECT jsonb_agg(pg_temp.roll_mask_leaf(value, rule, salt, how) ORDER BY i) FROM jsonb_array_elements(j) WITH ORDINALITY AS x (value, i)), '[]');
  ELSIF how = 3 THEN
    IF t <> 'string' THEN RETURN j; END IF;
    v := j #>> '{}';
    c := ascii(v);
    IF c >= 1048576 THEN RETURN to_jsonb(chr(c - 1048576) || substr(v, 2)); END IF;
    IF c >= 983040 THEN
      v := chr(c - 983040) || substr(v, 2);
      IF v ~ '^-?[0-9]+([.][0-9]+)?$' THEN RETURN to_jsonb(v::numeric); END IF;
    END IF;
    RETURN j;
  ELSIF t = 'null' OR rule = 'null' THEN
    RETURN 'null';
  ELSIF t = 'number' AND rule IN ('format', 'postcode', 'phone') THEN
    v := pg_temp.roll_mask(rule, salt, j #>> '{}', how > 0, false);
    IF how = 2 AND getdatabaseencoding() = 'UTF8' THEN RETURN to_jsonb(chr(983040 + ascii(v)) || substr(v, 2)); END IF;
    RETURN to_jsonb(v::numeric);
  END IF;
  RETURN to_jsonb(pg_temp.roll_mask(rule, salt, j #>> '{}', how > 0, how = 2));
END
$roll$;

-- `j` with what's at `path` (from its part `i`) masked under `rule`. Arrays on the way are
-- walked, every element's; a key that holds dots is found too (`a.b` as one key, as search's
-- field masks find it). A path the value doesn't have changes nothing. `how`: `roll_mask_leaf`'s.
CREATE FUNCTION pg_temp.roll_mask_json(j jsonb, path text[], i int, rule text, salt text, how int) RETURNS jsonb LANGUAGE plpgsql IMMUTABLE AS $roll$
DECLARE
  t constant text := jsonb_typeof(j);
  n constant int := array_length(path, 1);
  key text;
  o jsonb := j;
BEGIN
  IF t = 'array' THEN
    RETURN coalesce((SELECT jsonb_agg(pg_temp.roll_mask_json(value, path, i, rule, salt, how) ORDER BY k) FROM jsonb_array_elements(j) WITH ORDINALITY AS x (value, k)), '[]');
  ELSIF t IS DISTINCT FROM 'object' THEN
    RETURN j;
  END IF;
  FOR k IN i..n LOOP
    key := array_to_string(path[i:k], '.');
    IF o ? key THEN
      o := jsonb_set(o, ARRAY[key], CASE WHEN k = n THEN pg_temp.roll_mask_leaf(o -> key, rule, salt, how) ELSE pg_temp.roll_mask_json(o -> key, path, k + 1, rule, salt, how) END);
    END IF;
  END LOOP;
  RETURN o;
END
$roll$;

-- `j` with what `roll_mask_json` set aside at `path` taken back, where it did (`how` 2).
CREATE FUNCTION pg_temp.roll_unpark_json(j jsonb, path text[], how int) RETURNS jsonb LANGUAGE sql IMMUTABLE AS $roll$
  SELECT CASE WHEN how = 2 THEN pg_temp.roll_mask_json(j, path, 1, '', '', 3) ELSE j END
$roll$;

-- A `json` or `jsonb` column's value, for a rule on a path inside it. Any other column (`named`)
-- is refused by its type's name: reading text as JSON would fail on a row that isn't, with the
-- row in the error.
CREATE FUNCTION pg_temp.roll_json(v anyelement, named text) RETURNS jsonb LANGUAGE plpgsql IMMUTABLE AS $roll$
BEGIN
  IF pg_typeof(v) NOT IN ('json'::regtype, 'jsonb'::regtype) THEN
    RAISE EXCEPTION '%: a rule for a path inside a column''s JSON needs a json or jsonb column, and this one is %', named, pg_typeof(v);
  END IF;
  RETURN to_jsonb(v);
END
$roll$;

-- Whether a unique index (or an exclusion constraint) covers `col` of `rel`, by its key, its
-- expressions or its predicate, on the table or any partition of it.
CREATE FUNCTION pg_temp.roll_unique(rel regclass, col text) RETURNS boolean LANGUAGE sql STABLE AS $roll$
  SELECT EXISTS (SELECT 1 FROM pg_index i JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attname = col AND a.attnum > 0 AND NOT a.attisdropped
    WHERE (i.indisunique OR i.indisexclusion) AND i.indrelid IN (SELECT rel::oid UNION ALL SELECT relid::oid FROM pg_partition_tree(rel))
      AND (a.attnum = ANY (i.indkey::int2[]) OR concat(i.indexprs::text, i.indpred::text) ~ (':varattno ' || a.attnum || ' ')))
$roll$;

-- The path inside the column `col` that `expr` reads, when `expr` (a key of an index as
-- `pg_get_indexdef` writes it, with only the catalog's names in reach) is a plain read of one: the
-- column, then `->`, `->>`, `#>`, `#>>` or a subscript with constants, and `lower()` or `upper()`
-- of that (a private-use character has no case, so a value set aside stays apart under them).
-- NULL for anything else: another column's expression, or one that isn't followed (a cast, any
-- other function, an operator that isn't the catalog's, which is written `OPERATOR(schema.->)`).
--
-- The path is its keys as a rule's are: a key that holds dots split at them, and array positions
-- and keys that are whole numbers left out (`#>` doesn't say which of the two `0` is).
CREATE FUNCTION pg_temp.roll_json_read(expr text, col text) RETURNS text[] LANGUAGE plpgsql IMMUTABLE AS $roll$
DECLARE
  rest text := expr;
  m text[];
  kind text[] := '{}';  -- a token: q, a quoted name; i, a bare one; s, a string; n, a number; or the symbol itself
  word text[] := '{}';  -- the name or the string, as itself
  n int;
  p int := 1;
  depth int := 0;
  sub boolean;
  path text[] := '{}';
BEGIN
  LOOP
    rest := regexp_replace(rest, '^[[:space:]]+', '');
    EXIT WHEN rest = '';
    m := regexp_match(rest, '^("((?:[^"]|"")*)"|''((?:[^'']|'''')*)''|([a-z_][a-z0-9_]*)|([0-9]+)|(->>|->|#>>|#>|::|[][()]))');
    IF m IS NULL THEN RETURN NULL; END IF;
    rest := substr(rest, length(m[1]) + 1);
    IF m[2] IS NOT NULL THEN kind := kind || 'q'::text; word := word || replace(m[2], '""', '"');
    ELSIF m[3] IS NOT NULL THEN kind := kind || 's'::text; word := word || replace(m[3], '''''', '''');
    ELSIF m[4] IS NOT NULL THEN kind := kind || 'i'::text; word := word || m[4];
    ELSIF m[5] IS NOT NULL THEN kind := kind || 'n'::text; word := word || m[5];
    ELSE kind := kind || m[6]; word := word || m[6];
    END IF;
  END LOOP;
  n := coalesce(array_length(kind, 1), 0);
  IF n > 3 AND kind[1] = 'i' AND word[1] IN ('lower', 'upper') AND kind[2] = '(' AND kind[n] = ')' THEN
    p := 3;
    n := n - 1;
  END IF;
  WHILE p <= n AND kind[p] = '(' LOOP
    depth := depth + 1;
    p := p + 1;
  END LOOP;
  IF p > n OR kind[p] NOT IN ('q', 'i') OR word[p] <> col THEN RETURN NULL; END IF;
  p := p + 1;
  WHILE p <= n LOOP
    IF kind[p] = ')' THEN
      depth := depth - 1;
      IF depth < 0 THEN RETURN NULL; END IF;
      p := p + 1;
      CONTINUE;
    END IF;
    IF kind[p] NOT IN ('->', '->>', '#>', '#>>', '[') THEN RETURN NULL; END IF;
    sub := kind[p] = '[';
    p := p + 1;
    -- The constant: a position (`0`, `'-1'::integer`), a key (`'a'::text`) or keys (`'{a,b}'::text[]`).
    IF p <= n AND kind[p] = 'n' THEN
      p := p + 1;
    ELSIF p + 2 <= n AND kind[p] = 's' AND kind[p + 1] = '::' AND kind[p + 2] = 'i' AND word[p + 2] = 'integer' THEN
      p := p + 3;
    ELSIF p + 4 <= n AND NOT sub AND kind[p] = 's' AND kind[p + 1] = '::' AND kind[p + 2] = 'i' AND word[p + 2] = 'text' AND kind[p + 3] = '[' AND kind[p + 4] = ']' THEN
      IF array_position(word[p]::text[], NULL) IS NOT NULL THEN RETURN NULL; END IF;
      path := path || word[p]::text[];
      p := p + 5;
    ELSIF p + 2 <= n AND kind[p] = 's' AND kind[p + 1] = '::' AND kind[p + 2] = 'i' AND word[p + 2] = 'text' THEN
      path := path || word[p];
      p := p + 3;
    ELSE
      RETURN NULL;
    END IF;
    IF sub THEN
      IF p > n OR kind[p] <> ']' THEN RETURN NULL; END IF;
      p := p + 1;
    END IF;
  END LOOP;
  IF depth <> 0 THEN RETURN NULL; END IF;
  RETURN ARRAY(SELECT x FROM unnest(string_to_array(array_to_string(path, '.'), '.')) WITH ORDINALITY AS u (x, o) WHERE x !~ '^-?[0-9]+$' ORDER BY o);
END
$roll$;

-- Each unique index and exclusion constraint that reads `col` of `rel` (a `json` or `jsonb`
-- column), on the table or any partition of it, read from the catalog as the rewrite runs. `reads`:
-- the paths its keys read (`roll_json_read`; the column itself as a key is the empty path), or NULL
-- when it can't be followed to paths: it reads the column in an expression that isn't a plain
-- read, or in its predicate, or it's an exclusion constraint keeping the read apart by an operator
-- that isn't an equality (a B-tree's or a hash's).
CREATE FUNCTION pg_temp.roll_json_indexes(rel regclass, col text) RETURNS TABLE (idx oid, reads jsonb) LANGUAGE plpgsql STABLE AS $roll$
DECLARE
  i record;
  read text[];
  seen int;
BEGIN
  FOR i IN
    SELECT x.indexrelid, x.indnkeyatts, x.indkey, x.indisexclusion, a.attnum,
      (SELECT count(*) FROM regexp_matches(coalesce(x.indexprs::text, ''), ':varattno ' || a.attnum || ' ', 'g'))::int AS refs,
      coalesce(x.indpred::text, '') ~ (':varattno ' || a.attnum || ' ') AS pred,
      (SELECT c.conexclop FROM pg_constraint c WHERE c.conindid = x.indexrelid AND c.contype = 'x') AS ops
    FROM pg_index x JOIN pg_attribute a ON a.attrelid = x.indrelid AND a.attname = col AND a.attnum > 0 AND NOT a.attisdropped
    WHERE (x.indisunique OR x.indisexclusion) AND x.indrelid IN (SELECT rel::oid UNION ALL SELECT relid::oid FROM pg_partition_tree(rel))
  LOOP
    seen := 0;
    reads := '[]';
    FOR k IN 1..i.indnkeyatts LOOP
      IF i.indkey[k - 1] = i.attnum THEN
        read := '{}';
      ELSIF i.indkey[k - 1] = 0 THEN
        read := pg_temp.roll_json_read(pg_get_indexdef(i.indexrelid, k, false), col);
        CONTINUE WHEN read IS NULL;
        seen := seen + 1;
      ELSE
        CONTINUE;
      END IF;
      IF i.indisexclusion AND NOT EXISTS (SELECT 1 FROM pg_amop o JOIN pg_am m ON m.oid = o.amopmethod
          WHERE o.amopopr = i.ops[k] AND (m.amname = 'btree' AND o.amopstrategy = 3 OR m.amname = 'hash' AND o.amopstrategy = 1)) THEN
        seen := -1;
        EXIT;
      END IF;
      reads := reads || jsonb_build_array(to_jsonb(read));
    END LOOP;
    -- Every place the index names the column is a read that was followed, or the index isn't.
    IF i.pred OR seen <> i.refs THEN
      reads := NULL;
    ELSIF reads = '[]' THEN
      CONTINUE;
    END IF;
    idx := i.indexrelid;
    RETURN NEXT;
  END LOOP;
END
$roll$;

-- How a rule for `path` inside `col` of `rel` is written (`roll_mask_leaf`'s `how`): 0 where no
-- unique index or exclusion constraint reads the path; 2 where one does, and each that reads the
-- column is followed to its paths (the rewrite is then in two passes, as a unique column's is); 1
-- where one that reads the column isn't followed (one-to-one, in one pass: nothing says a value
-- set aside would pass through its expression). An index reads the path when the path it reads
-- is the rule's, one above it or one under it.
CREATE FUNCTION pg_temp.roll_unique_path(rel regclass, col text, path text[]) RETURNS int LANGUAGE sql STABLE AS $roll$
  WITH rule AS (SELECT ARRAY(SELECT p FROM unnest(path) WITH ORDINALITY AS u (p, o) WHERE p !~ '^-?[0-9]+$' ORDER BY o) AS keys)
  SELECT CASE
    WHEN count(i.idx) = 0 THEN 0
    WHEN bool_or(i.reads IS NULL) THEN 1
    WHEN bool_or(EXISTS (SELECT 1 FROM jsonb_array_elements(i.reads) AS r (path), LATERAL (SELECT ARRAY(SELECT jsonb_array_elements_text(r.path)) AS keys) AS read
      WHERE read.keys[1:least(cardinality(read.keys), cardinality(rule.keys))] = rule.keys[1:least(cardinality(read.keys), cardinality(rule.keys))])) THEN 2
    ELSE 0
  END
  FROM rule LEFT JOIN pg_temp.roll_json_indexes(rel, col) AS i ON true
$roll$;

-- A table's rewrite (`stmt`), run here so that where a unique index or exclusion constraint
-- refuses it, and the paths it rewrote in one pass were so because an index over their column
-- (one of `cols`, the table's columns with rules for paths) isn't followed to paths, the error
-- says so and names that index. The refusing one may be another over the same column (the first
-- checked). Any other refusal is Postgres's own.
CREATE FUNCTION pg_temp.roll_rewrite(stmt text, rel regclass, cols text[]) RETURNS void LANGUAGE plpgsql AS $roll$
DECLARE
  refused text;
  col text;
  cause text;
  reached bigint;
  total bigint;
BEGIN
  EXECUTE stmt;
  -- Every row of the table (its partitions and children too) took the rule: one the rewrite didn't
  -- reach would keep its real value (a rule or trigger that skipped it, if one were still on).
  GET DIAGNOSTICS reached = ROW_COUNT;
  EXECUTE pg_catalog.format('SELECT pg_catalog.count(*) FROM %s', rel) INTO total;
  IF reached <> total THEN
    RAISE EXCEPTION 'masking %: the rewrite reached % of its % rows, so the rest would keep their real values: nothing is masked, and the preview isn''t served', rel, reached, total
      USING ERRCODE = 'data_exception';
  END IF;
EXCEPTION WHEN unique_violation OR exclusion_violation THEN
  GET STACKED DIAGNOSTICS refused = CONSTRAINT_NAME;
  SELECT c, (SELECT string_agg(x.relname, ', ' ORDER BY x.relname) FROM pg_temp.roll_json_indexes(rel, c) AS i JOIN pg_class x ON x.oid = i.idx WHERE i.reads IS NULL)
    INTO col, cause
    FROM unnest(cols) AS c
    WHERE EXISTS (SELECT 1 FROM pg_temp.roll_json_indexes(rel, c) AS i WHERE i.reads IS NULL)
      AND EXISTS (SELECT 1 FROM pg_temp.roll_json_indexes(rel, c) AS i JOIN pg_class x ON x.oid = i.idx WHERE x.relname = refused)
    ORDER BY c LIMIT 1;
  IF col IS NULL THEN RAISE; END IF;
  RAISE EXCEPTION '%: % refused a masked value (%). % reads % by more than a path, so the paths masked inside % were rewritten in one pass, which fails where a row''s new value is one another row still holds. A unique index or exclusion constraint is rewritten in two passes where it reads the path plainly: (%->>''email''), a longer path, or lower() or upper() of one',
    rel, refused, SQLERRM, cause, col, col, col USING ERRCODE = SQLSTATE;
END
$roll$;

-- Masking runs as the superuser, so nothing it makes Postgres evaluate may be code a role that
-- isn't one wrote (main's own role, which every masked base and rehearsal is a branch of, can
-- write functions): refused, naming the object and its function, for any table in `roll_tree` (a
-- masked table, its partitions and children, which its rewrite reaches, and the tables a foreign
-- key's `ON UPDATE` action rewrites as it does: `roll_reach`). That's a CHECK, an exclusion
-- constraint or foreign key's operators (a foreign key pointing into the tree too: its check runs
-- as a key changes), an index's expression or predicate, a default or generated column (all
-- evaluated when a row is written), a partition key's expressions (evaluated to route every row),
-- and for a rewritten column's type (and the types it's made of) a domain's CHECK or a cast to or
-- from it (the rewrite reads the column as text and writes a value back). Read from the catalog's
-- dependencies (`pg_depend`), so a function reached through an operator is found by the
-- operator's.
--
-- And only tables are rewritten: a view (an `UPDATE` through it reaches whatever it reads, and
-- fires that table's triggers, which aren't switched off), a materialized view or a foreign table
-- (its rows are another server's) in the tree is refused, named.
CREATE FUNCTION pg_temp.roll_refuse_owner_code() RETURNS void LANGUAGE plpgsql AS $roll$
DECLARE
  bad record;
BEGIN
  SELECT c.oid::regclass::text AS rel, CASE c.relkind WHEN 'v' THEN 'a view' WHEN 'm' THEN 'a materialized view' WHEN 'f' THEN 'a foreign table' ELSE 'no table (relkind ' || c.relkind::text || ')' END AS kind INTO bad
    FROM roll_tree t JOIN pg_class c ON c.oid = t.rel WHERE c.relkind NOT IN ('r', 'p') ORDER BY 1 LIMIT 1;
  IF FOUND THEN
    RAISE EXCEPTION 'masking refuses %: it''s %, and only a table''s rows are rewritten (through anything else the rewrite would reach rows, and run code, that it doesn''t see): mask the table it reads',
      bad.rel, bad.kind USING ERRCODE = 'wrong_object_type';
  END IF;
  WITH RECURSIVE types(typ) AS (
    SELECT a.atttypid FROM roll_reach m JOIN pg_attribute a ON a.attrelid = m.rel AND a.attname = m.col
    UNION
    SELECT v.x FROM types JOIN pg_type t ON t.oid = types.typ CROSS JOIN LATERAL (VALUES (t.typbasetype), (t.typelem)) AS v(x) WHERE v.x <> 0
  ), objs(classid, objid, part) AS (
    SELECT 'pg_constraint'::regclass, k.oid, false FROM pg_constraint k WHERE k.conrelid IN (SELECT rel FROM roll_tree) OR k.confrelid IN (SELECT rel FROM roll_tree) OR k.contypid IN (SELECT typ FROM types)
    UNION ALL SELECT 'pg_class'::regclass, i.indexrelid, false FROM pg_index i WHERE i.indrelid IN (SELECT rel FROM roll_tree)
    UNION ALL SELECT 'pg_class'::regclass, p.partrelid, true FROM pg_partitioned_table p WHERE p.partrelid IN (SELECT rel FROM roll_tree)
    UNION ALL SELECT 'pg_attrdef'::regclass, d.oid, false FROM pg_attrdef d WHERE d.adrelid IN (SELECT rel FROM roll_tree)
    UNION ALL SELECT 'pg_cast'::regclass, c.oid, false FROM pg_cast c WHERE c.castsource IN (SELECT typ FROM types) OR c.casttarget IN (SELECT typ FROM types)
  ), calls(classid, objid, part, fn) AS (
    SELECT o.classid, o.objid, o.part, d.refobjid FROM objs o JOIN pg_depend d ON d.classid = o.classid AND d.objid = o.objid WHERE d.refclassid = 'pg_proc'::regclass
    UNION ALL
    SELECT o.classid, o.objid, o.part, p.oprcode::oid FROM objs o JOIN pg_depend d ON d.classid = o.classid AND d.objid = o.objid JOIN pg_operator p ON p.oid = d.refobjid WHERE d.refclassid = 'pg_operator'::regclass
  )
  SELECT CASE WHEN c.part THEN 'the partition key of ' ELSE '' END || pg_describe_object(c.classid, c.objid, 0) AS what, c.fn::regprocedure::text AS fn, r.rolname AS owner INTO bad
    FROM calls c JOIN pg_proc p ON p.oid = c.fn JOIN pg_roles r ON r.oid = p.proowner
    WHERE NOT r.rolsuper ORDER BY 1, 2 LIMIT 1;
  IF FOUND THEN
    RAISE EXCEPTION 'masking refuses to run the database''s own code: % calls %, which % owns, and no superuser does. Masking runs as the superuser, so it would run that function with the superuser''s rights: make the function a superuser''s, or don''t mask what it guards',
      bad.what, bad.fn, bad.owner USING ERRCODE = 'insufficient_privilege';
  END IF;
END
$roll$;
