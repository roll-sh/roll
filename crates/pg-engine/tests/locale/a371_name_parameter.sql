-- A parameter of a type with a collation of its own (name, a domain) has the call's in the body, the default too: in every row.
CREATE DATABASE locale_np LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C' TEMPLATE template0;
\c locale_np
CREATE DOMAIN dc AS text COLLATE "C";
CREATE FUNCTION w(int) RETURNS text LANGUAGE sql IMMUTABLE AS $$SELECT (ARRAY['a','A','b','B','_x','e'])[1+$1%6]$$;
CREATE TABLE t(id int, nm name, v int);
INSERT INTO t SELECT x, w(x), x FROM generate_series(1, 18) x;
CREATE FUNCTION s_plain(name) RETURNS bool LANGUAGE sql IMMUTABLE AS $$SELECT $1::text < 'b'$$;
CREATE FUNCTION p_plain(name) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN (SELECT $1::text < 'b'); END$$;
CREATE FUNCTION s_sub(name) RETURNS bool LANGUAGE sql IMMUTABLE AS $$SELECT x < 'b' FROM (SELECT $1::text x OFFSET 0) z$$;
CREATE FUNCTION p_sub(name) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN (SELECT x < 'b' FROM (SELECT $1::text x OFFSET 0) z); END$$;
CREATE FUNCTION s_srf(name) RETURNS bool LANGUAGE sql IMMUTABLE AS $$SELECT x < 'b' FROM (SELECT string_to_table($1::text, ',') x OFFSET 0) z$$;
CREATE FUNCTION p_srf(name) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN (SELECT x < 'b' FROM (SELECT string_to_table($1::text, ',') x OFFSET 0) z); END$$;
CREATE FUNCTION s_top(name) RETURNS bool LANGUAGE sql IMMUTABLE AS $$SELECT max(x) < 'b' FROM (SELECT $1::text x) z$$;
CREATE FUNCTION p_top(name) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN (SELECT max(x) < 'b' FROM (SELECT $1::text x) z); END$$;
SELECT string_agg(left(s_plain(w(id)::name)::text, 1), '' ORDER BY id) s_plain, string_agg(left(s_sub(w(id)::name)::text, 1), '' ORDER BY id) s_sub, string_agg(left(s_srf(w(id)::name)::text, 1), '' ORDER BY id) s_srf, string_agg(left(s_top(w(id)::name)::text, 1), '' ORDER BY id) s_top, string_agg(left(p_plain(w(id)::name)::text, 1), '' ORDER BY id) p_plain, string_agg(left(p_sub(w(id)::name)::text, 1), '' ORDER BY id) p_sub, string_agg(left(p_srf(w(id)::name)::text, 1), '' ORDER BY id) p_srf, string_agg(left(p_top(w(id)::name)::text, 1), '' ORDER BY id) p_top FROM t;
SELECT string_agg(left(s_plain(nm)::text, 1), '' ORDER BY id) s_plain, string_agg(left(s_sub(nm)::text, 1), '' ORDER BY id) s_sub, string_agg(left(s_srf(nm)::text, 1), '' ORDER BY id) s_srf, string_agg(left(s_top(nm)::text, 1), '' ORDER BY id) s_top, string_agg(left(p_plain(nm)::text, 1), '' ORDER BY id) p_plain, string_agg(left(p_sub(nm)::text, 1), '' ORDER BY id) p_sub, string_agg(left(p_srf(nm)::text, 1), '' ORDER BY id) p_srf, string_agg(left(p_top(nm)::text, 1), '' ORDER BY id) p_top FROM t;
SELECT string_agg(left(s_plain(nm COLLATE "en-US-x-icu")::text, 1), '' ORDER BY id) s_plain, string_agg(left(s_sub(nm COLLATE "en-US-x-icu")::text, 1), '' ORDER BY id) s_sub, string_agg(left(s_srf(nm COLLATE "en-US-x-icu")::text, 1), '' ORDER BY id) s_srf, string_agg(left(s_top(nm COLLATE "en-US-x-icu")::text, 1), '' ORDER BY id) s_top, string_agg(left(p_plain(nm COLLATE "en-US-x-icu")::text, 1), '' ORDER BY id) p_plain, string_agg(left(p_sub(nm COLLATE "en-US-x-icu")::text, 1), '' ORDER BY id) p_sub, string_agg(left(p_srf(nm COLLATE "en-US-x-icu")::text, 1), '' ORDER BY id) p_srf, string_agg(left(p_top(nm COLLATE "en-US-x-icu")::text, 1), '' ORDER BY id) p_top FROM t;
SELECT string_agg(left(s_plain(NULL::name)::text, 1), '' ORDER BY id) s_plain, string_agg(left(s_sub(NULL::name)::text, 1), '' ORDER BY id) s_sub, string_agg(left(s_srf(NULL::name)::text, 1), '' ORDER BY id) s_srf, string_agg(left(s_top(NULL::name)::text, 1), '' ORDER BY id) s_top, string_agg(left(p_plain(NULL::name)::text, 1), '' ORDER BY id) p_plain, string_agg(left(p_sub(NULL::name)::text, 1), '' ORDER BY id) p_sub, string_agg(left(p_srf(NULL::name)::text, 1), '' ORDER BY id) p_srf, string_agg(left(p_top(NULL::name)::text, 1), '' ORDER BY id) p_top FROM t;
CREATE FUNCTION sd_plain(dc) RETURNS bool LANGUAGE sql IMMUTABLE AS $$SELECT $1::text < 'b'$$;
CREATE FUNCTION pd_plain(dc) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN (SELECT $1::text < 'b'); END$$;
CREATE FUNCTION sd_sub(dc) RETURNS bool LANGUAGE sql IMMUTABLE AS $$SELECT x < 'b' FROM (SELECT $1::text x OFFSET 0) z$$;
CREATE FUNCTION pd_sub(dc) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN (SELECT x < 'b' FROM (SELECT $1::text x OFFSET 0) z); END$$;
CREATE FUNCTION sd_srf(dc) RETURNS bool LANGUAGE sql IMMUTABLE AS $$SELECT x < 'b' FROM (SELECT string_to_table($1::text, ',') x OFFSET 0) z$$;
CREATE FUNCTION pd_srf(dc) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN (SELECT x < 'b' FROM (SELECT string_to_table($1::text, ',') x OFFSET 0) z); END$$;
CREATE FUNCTION sd_top(dc) RETURNS bool LANGUAGE sql IMMUTABLE AS $$SELECT max(x) < 'b' FROM (SELECT $1::text x) z$$;
CREATE FUNCTION pd_top(dc) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN (SELECT max(x) < 'b' FROM (SELECT $1::text x) z); END$$;
SELECT string_agg(left(sd_plain(w(id))::text, 1), '' ORDER BY id) sd_plain, string_agg(left(sd_sub(w(id))::text, 1), '' ORDER BY id) sd_sub, string_agg(left(sd_srf(w(id))::text, 1), '' ORDER BY id) sd_srf, string_agg(left(sd_top(w(id))::text, 1), '' ORDER BY id) sd_top, string_agg(left(pd_plain(w(id))::text, 1), '' ORDER BY id) pd_plain, string_agg(left(pd_sub(w(id))::text, 1), '' ORDER BY id) pd_sub, string_agg(left(pd_srf(w(id))::text, 1), '' ORDER BY id) pd_srf, string_agg(left(pd_top(w(id))::text, 1), '' ORDER BY id) pd_top FROM t;
SELECT string_agg(left(sd_plain(w(id)::dc)::text, 1), '' ORDER BY id) sd_plain, string_agg(left(sd_sub(w(id)::dc)::text, 1), '' ORDER BY id) sd_sub, string_agg(left(sd_srf(w(id)::dc)::text, 1), '' ORDER BY id) sd_srf, string_agg(left(sd_top(w(id)::dc)::text, 1), '' ORDER BY id) sd_top, string_agg(left(pd_plain(w(id)::dc)::text, 1), '' ORDER BY id) pd_plain, string_agg(left(pd_sub(w(id)::dc)::text, 1), '' ORDER BY id) pd_sub, string_agg(left(pd_srf(w(id)::dc)::text, 1), '' ORDER BY id) pd_srf, string_agg(left(pd_top(w(id)::dc)::text, 1), '' ORDER BY id) pd_top FROM t;
SELECT string_agg(left(sd_plain(nm::text)::text, 1), '' ORDER BY id) sd_plain, string_agg(left(sd_sub(nm::text)::text, 1), '' ORDER BY id) sd_sub, string_agg(left(sd_srf(nm::text)::text, 1), '' ORDER BY id) sd_srf, string_agg(left(sd_top(nm::text)::text, 1), '' ORDER BY id) sd_top, string_agg(left(pd_plain(nm::text)::text, 1), '' ORDER BY id) pd_plain, string_agg(left(pd_sub(nm::text)::text, 1), '' ORDER BY id) pd_sub, string_agg(left(pd_srf(nm::text)::text, 1), '' ORDER BY id) pd_srf, string_agg(left(pd_top(nm::text)::text, 1), '' ORDER BY id) pd_top FROM t;
-- An index holds what its table's rows give.
CREATE INDEX t_s ON t(v) WHERE s_srf((w(id))::name);
CREATE INDEX t_p ON t(v) WHERE p_srf((w(id))::name);
SET enable_seqscan = off;
SELECT count(*), sum(id) FROM t WHERE v > 0 AND s_srf((w(id))::name);
SELECT count(*), sum(id) FROM t WHERE v > 0 AND p_srf((w(id))::name);
