-- The functions a masking transaction makes for itself (`mask.rs`), in its own session's
-- `pg_temp`: gone with the connection, and nothing the branch's role made can stand in for one.
-- No body holds the salt: it's an argument, so it's in no catalog row.

-- A hash's first 240 bits as a number.
CREATE FUNCTION pg_temp.roll_bits(h bytea) RETURNS numeric LANGUAGE plpgsql IMMUTABLE AS $roll$
DECLARE
  x constant text := encode(h, 'hex');
BEGIN
  RETURN ((('x' || substr(x, 1, 15))::bit(60)::bigint::numeric * 1152921504606846976 + ('x' || substr(x, 16, 15))::bit(60)::bigint) * 1152921504606846976
          + ('x' || substr(x, 31, 15))::bit(60)::bigint) * 1152921504606846976 + ('x' || substr(x, 46, 15))::bit(60)::bigint;
END
$roll$;

-- `format` and `phone`: every digit becomes a digit, every ASCII letter a letter of its case, and
-- any other character past ASCII one of its own 256-character Unicode block. Everything else
-- stays where it is, and so do the first `keep` digits (`phone`: a country code), so length,
-- separators and character classes are the value's own. One-to-one: the characters that change
-- are read as one number (each position its own radix) and put through a keyed Feistel
-- permutation of that number's range (8 rounds, each keyed by SHA-256 over the salt, the round,
-- the halves' sizes and the other half), 16 characters at a time, each block keyed by the ones
-- before it. Two different values never come out the same, so a unique index holds.
CREATE FUNCTION pg_temp.roll_format(salt text, v text, keep int) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $roll$
DECLARE
  n constant int := char_length(v);
  at int[] := '{}';     -- the positions that change
  digit int[] := '{}';  -- what each holds, as a digit of its radix
  radix int[] := '{}';
  base int[] := '{}';   -- the code point its digit 0 is
  c int; m int; s int; e int; h int; kept int := 0;
  l numeric; r numeric; a numeric; b numeric;
  key text := salt; pre text; x text; out text := v;
BEGIN
  IF v IS NULL THEN RETURN NULL; END IF;
  FOR p IN 1..n LOOP
    c := ascii(substr(v, p, 1));
    IF c < 48 THEN CONTINUE;
    ELSIF c < 58 THEN
      IF kept < keep THEN kept := kept + 1; ELSE at := at || p; digit := digit || (c - 48); radix := radix || 10; base := base || 48; END IF;
    ELSIF c BETWEEN 97 AND 122 THEN at := at || p; digit := digit || (c - 97); radix := radix || 26; base := base || 97;
    ELSIF c BETWEEN 65 AND 90 THEN at := at || p; digit := digit || (c - 65); radix := radix || 26; base := base || 65;
    ELSIF c BETWEEN 128 AND 255 THEN at := at || p; digit := digit || (c - 128); radix := radix || 128; base := base || 128;
    ELSIF c > 255 THEN at := at || p; digit := digit || (c % 256); radix := radix || 256; base := base || (c - c % 256);
    END IF;
  END LOOP;
  m := coalesce(array_length(at, 1), 0);
  s := 1;
  WHILE s <= m LOOP
    e := least(s + 15, m);
    h := s + (e - s + 1) / 2;  -- the right half starts here
    l := 0; a := 1; r := 0; b := 1;
    FOR k IN s..h - 1 LOOP l := l * radix[k] + digit[k]; a := a * radix[k]; END LOOP;
    FOR k IN h..e LOOP r := r * radix[k] + digit[k]; b := b * radix[k]; END LOOP;
    -- A later block is keyed by what came before it, as it was.
    IF e < m THEN x := md5(key || ':' || l || ':' || r); END IF;
    pre := key || chr(1) || a || ':' || b || ':';
    IF a > 1099511627776 OR b > 1099511627776 THEN
      -- Halves past 40 bits (characters past ASCII): 240 bits of each round's hash.
      FOR i IN 0..7 LOOP
        IF i % 2 = 1 THEN r := (r + pg_temp.roll_bits(sha256(convert_to(pre || i || ':' || l, 'UTF8')))) % b;
        ELSE l := (l + pg_temp.roll_bits(sha256(convert_to(pre || i || ':' || r, 'UTF8')))) % a;
        END IF;
      END LOOP;
    ELSE
      FOR i IN 0..7 LOOP
        IF i % 2 = 1 THEN r := (r + ('x' || substr(encode(sha256(convert_to(pre || i || ':' || l, 'UTF8')), 'hex'), 1, 15))::bit(60)::bigint) % b;
        ELSIF a > 1 THEN l := (l + ('x' || substr(encode(sha256(convert_to(pre || i || ':' || r, 'UTF8')), 'hex'), 1, 15))::bit(60)::bigint) % a;
        END IF;
      END LOOP;
    END IF;
    FOR k IN REVERSE h - 1..s LOOP out := overlay(out placing chr(base[k] + (l % radix[k])::int) from at[k] for 1); l := div(l, radix[k]); END LOOP;
    FOR k IN REVERSE e..h LOOP out := overlay(out placing chr(base[k] + (r % radix[k])::int) from at[k] for 1); r := div(r, radix[k]); END LOOP;
    key := salt || x;
    s := e + 1;
  END LOOP;
  RETURN out;
END
$roll$;

-- One text value under `rule`. The dictionary rules pick by a keyed hash of the value (many
-- values share a pick, so none is found again from one); where a unique index covers the column
-- (`uniq`) they'd collide, so the value is replaced one-to-one instead, as `format` does.
CREATE FUNCTION pg_temp.roll_mask(rule text, salt text, v text, uniq boolean) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $roll$
DECLARE
  h bytea;
BEGIN
  IF v IS NULL THEN RETURN NULL; END IF;
  CASE
    WHEN rule = 'redact' THEN RETURN '***';
    WHEN rule = 'hash' THEN RETURN md5(salt || v);
    WHEN rule = 'email' THEN RETURN 'user-' || left(md5(salt || v), 12) || '@example.invalid';
    WHEN rule LIKE 'fixed:%' THEN RETURN substr(rule, 7);
    WHEN rule = 'phone' THEN RETURN pg_temp.roll_format(salt, v, coalesce(char_length(substring(v from '^\+([0-9]{1,3})[^0-9]')), 0));
    WHEN rule = 'format' OR uniq THEN RETURN pg_temp.roll_format(salt, v, 0);
    ELSE NULL;
  END CASE;
  h := sha256(convert_to(salt || chr(1) || v, 'UTF8'));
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
-- path stays as it was). A null stays a null; `null` writes one. A number stays a number under
-- `format` and `phone`; every other rule writes a string.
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
  ELSIF t = 'number' AND rule IN ('format', 'phone') THEN
    RETURN to_jsonb(pg_temp.roll_mask(rule, salt, j #>> '{}', uniq)::numeric);
  END IF;
  RETURN to_jsonb(pg_temp.roll_mask(rule, salt, j #>> '{}', uniq));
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

-- Whether a unique index (or an exclusion constraint) covers `col` of `rel`, by its key, its
-- expressions or its predicate, on the table or any partition of it.
CREATE FUNCTION pg_temp.roll_unique(rel regclass, col text) RETURNS boolean LANGUAGE sql STABLE AS $roll$
  SELECT EXISTS (SELECT 1 FROM pg_index i JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attname = col AND a.attnum > 0 AND NOT a.attisdropped
    WHERE (i.indisunique OR i.indisexclusion) AND i.indrelid IN (SELECT rel::oid UNION ALL SELECT relid::oid FROM pg_partition_tree(rel))
      AND (a.attnum = ANY (i.indkey::int2[]) OR concat(i.indexprs::text, i.indpred::text) ~ (':varattno ' || a.attnum || ' ')))
$roll$;

-- `j` (what a JSON rewrite made) as the column's own type: `json`, `jsonb`, or text that holds JSON.
CREATE FUNCTION pg_temp.roll_as(like_ anyelement, j jsonb) RETURNS anyelement LANGUAGE plpgsql IMMUTABLE AS $roll$
BEGIN
  RETURN j;
END
$roll$;
