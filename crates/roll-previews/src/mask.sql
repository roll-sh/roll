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
CREATE FUNCTION pg_temp.roll_mask_leaf(j jsonb, rule text, salt text, uniq boolean) RETURNS jsonb LANGUAGE plpgsql IMMUTABLE AS $roll$
DECLARE
  t constant text := jsonb_typeof(j);
BEGIN
  IF t = 'object' THEN
    RETURN coalesce((SELECT jsonb_object_agg(key, pg_temp.roll_mask_leaf(value, rule, salt, uniq)) FROM jsonb_each(j)), '{}');
  ELSIF t = 'array' THEN
    RETURN coalesce((SELECT jsonb_agg(pg_temp.roll_mask_leaf(value, rule, salt, uniq) ORDER BY i) FROM jsonb_array_elements(j) WITH ORDINALITY AS x (value, i)), '[]');
  ELSIF t = 'null' OR rule = 'null' THEN
    RETURN 'null';
  ELSIF t = 'number' AND rule IN ('format', 'postcode', 'phone') THEN
    RETURN to_jsonb(pg_temp.roll_mask(rule, salt, j #>> '{}', uniq, false)::numeric);
  END IF;
  RETURN to_jsonb(pg_temp.roll_mask(rule, salt, j #>> '{}', uniq, false));
END
$roll$;

-- `j` with what's at `path` (from its part `i`) masked under `rule`. Arrays on the way are
-- walked, every element's; a key that holds dots is found too (`a.b` as one key, as search's
-- field masks find it). A path the value doesn't have changes nothing.
CREATE FUNCTION pg_temp.roll_mask_json(j jsonb, path text[], i int, rule text, salt text, uniq boolean) RETURNS jsonb LANGUAGE plpgsql IMMUTABLE AS $roll$
DECLARE
  t constant text := jsonb_typeof(j);
  n constant int := array_length(path, 1);
  key text;
  o jsonb := j;
BEGIN
  IF t = 'array' THEN
    RETURN coalesce((SELECT jsonb_agg(pg_temp.roll_mask_json(value, path, i, rule, salt, uniq) ORDER BY k) FROM jsonb_array_elements(j) WITH ORDINALITY AS x (value, k)), '[]');
  ELSIF t IS DISTINCT FROM 'object' THEN
    RETURN j;
  END IF;
  FOR k IN i..n LOOP
    key := array_to_string(path[i:k], '.');
    IF o ? key THEN
      o := jsonb_set(o, ARRAY[key], CASE WHEN k = n THEN pg_temp.roll_mask_leaf(o -> key, rule, salt, uniq) ELSE pg_temp.roll_mask_json(o -> key, path, k + 1, rule, salt, uniq) END);
    END IF;
  END LOOP;
  RETURN o;
END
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
