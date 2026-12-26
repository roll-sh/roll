CREATE TABLE cpr_t(f1 text COMPRESSION lz4);
INSERT INTO cpr_t VALUES (repeat('123456789', 1004));
ALTER TABLE cpr_t ALTER COLUMN f1 SET COMPRESSION pglz;
INSERT INTO cpr_t VALUES (repeat('123456789', 1004));
SELECT xmin::text::int - (select min(xmin::text::int) from cpr_t), pg_column_compression(f1) FROM cpr_t;
CREATE TABLE cpr_p(f1 text COMPRESSION lz4) partition by hash (f1);
CREATE TABLE cpr_p1 partition of cpr_p for values with (modulus 1, remainder 0);
INSERT INTO cpr_p VALUES (repeat('123456789', 1004));
ALTER TABLE cpr_p1 ALTER COLUMN f1 SET COMPRESSION pglz;
INSERT INTO cpr_p VALUES (repeat('123456789', 1004));
SELECT pg_column_compression(f1) FROM cpr_p1;
-- copies keep the method they were stored with
create table cpr_copy (f1 text compression pglz);
insert into cpr_copy select f1 from cpr_t;
select pg_column_compression(f1) from cpr_copy;
update cpr_t set f1 = f1;
select pg_column_compression(f1) from cpr_t;
drop table cpr_t, cpr_p, cpr_copy;
-- Copy a compressed value into a tuple too small to trigger TOAST itself.
-- A newly formed value with identical bytes and xmin is still uncompressed.
CREATE TABLE cpr_src(i int, t text COMPRESSION pglz, pad text STORAGE PLAIN);
INSERT INTO cpr_src SELECT i, repeat('abc',100), repeat('z',1800) FROM generate_series(1,300) i;
CREATE TABLE cpr_dst(i int PRIMARY KEY, t text COMPRESSION lz4);
BEGIN;
INSERT INTO cpr_dst SELECT i,t FROM cpr_src;
INSERT INTO cpr_dst VALUES (301,repeat('abc',100)), (302,NULL);
COMMIT;
SELECT count(*), count(pg_column_compression(t)), min(pg_column_size(t)), max(pg_column_size(t)) FROM cpr_dst;
SELECT i, pg_column_compression(t), pg_column_size(t) FROM cpr_dst WHERE i IN (1,300,301,302) ORDER BY i;
SELECT pg_column_compression(t), count(*), sum(pg_column_size(t)) FROM cpr_dst GROUP BY pg_column_compression(t) ORDER BY 1;
SELECT coalesce(pg_column_compression(t),'plain'), count(*) FROM cpr_dst GROUP BY 1 HAVING coalesce(pg_column_compression(t),'plain') <> 'lz4' ORDER BY 1;
SELECT pg_column_size(t), count(*) FROM cpr_dst GROUP BY pg_column_size(t) ORDER BY 1;
DROP TABLE cpr_src, cpr_dst;
