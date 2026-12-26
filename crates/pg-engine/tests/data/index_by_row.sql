-- index_by_row.tar.gz: run in "postgres" by roll-engine 9f2536b94c (index key format 4), stopped with SIGTERM: what DELETE and UPDATE left in
-- indexes on functions that were replaced (their old entries), and an index whose function finds another only by its writers' search_path.
CREATE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 * 10; END $$;
CREATE FUNCTION p(int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 % 2 = 0; END $$;
CREATE TABLE t (id int PRIMARY KEY, b int, t text);
CREATE UNIQUE INDEX t_f ON t (f(b));
CREATE UNIQUE INDEX t_p ON t (b) WHERE p(b);
CREATE INDEX t_h ON t USING hash (f(b));
CREATE INDEX t_l ON t (lower(t));
CREATE FUNCTION trim_mail(text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN btrim($1); END $$;
CREATE FUNCTION norm(text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN lower(trim_mail($1)); END $$;
CREATE TABLE m (id int PRIMARY KEY, t text);
CREATE UNIQUE INDEX m_n ON m (norm(t));
INSERT INTO t SELECT g, g, 'T' || g FROM generate_series(1, 40) g;
INSERT INTO m SELECT g, ' M' || g FROM generate_series(1, 40) g;
CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 * 10 + 1; END $$;
CREATE OR REPLACE FUNCTION p(int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 % 2 = 1; END $$;
DELETE FROM t WHERE id IN (3, 4);
UPDATE t SET b = b + 1000 WHERE id IN (5, 6);
CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 * 10; END $$;
CREATE OR REPLACE FUNCTION p(int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 % 2 = 0; END $$;
