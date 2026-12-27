-- new_places6.tar.gz: run in "postgres" by roll-engine b30449cf09 (catalog format 6), which hashes a range as 18.6 does and doesn't say so
-- in the catalog; stopped with SIGINT.
CREATE TABLE r (k int4range, n int) PARTITION BY HASH (k);
CREATE TABLE r0 PARTITION OF r FOR VALUES WITH (MODULUS 3, REMAINDER 0); CREATE TABLE r1 PARTITION OF r FOR VALUES WITH (MODULUS 3, REMAINDER 1); CREATE TABLE r2 PARTITION OF r FOR VALUES WITH (MODULUS 3, REMAINDER 2);
INSERT INTO r SELECT int4range(g, g + 2), g FROM generate_series(1, 30) g;
CREATE FUNCTION f(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT $1 + 1'; CREATE INDEX r_f ON r (f(n)); CREATE VIEW v AS SELECT f(n) m FROM r WHERE n < 5;
