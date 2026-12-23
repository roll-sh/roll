-- Anonymous records keep the types of their fields in each input.
CREATE TABLE ra (i int, t text);
CREATE TABLE rb (i bigint, t varchar(10));
INSERT INTO ra VALUES (1,'x'), (2,'y'), (null,null);
INSERT INTO rb VALUES (1,'x'), (3,'z'), (null,null);
SELECT ROW(i,t) FROM ra UNION SELECT ROW(i,t) FROM rb ORDER BY 1;
SELECT ROW(i,t) FROM ra INTERSECT SELECT ROW(i,t) FROM rb;
SELECT ROW(i,t) FROM ra INTERSECT SELECT ROW(i::int,t::text) FROM rb;
SELECT ROW(i,t) FROM ra EXCEPT SELECT ROW(i::int,t) FROM rb;
SELECT ROW(null::int) UNION SELECT ROW(null::bigint);
SELECT ROW(1) UNION SELECT ROW(2) UNION SELECT ROW(3::bigint);
SELECT ROW(1) UNION SELECT ROW(1,2);
SELECT ROW() UNION SELECT ROW(1);
SELECT 1,ROW(1) UNION SELECT 2,ROW(1::bigint);
SELECT ROW('a'::text COLLATE "C") UNION SELECT ROW('a'::text);
SELECT ROW(ROW(1)) UNION SELECT ROW(ROW(1::bigint));
SELECT ROW(1,2) UNION SELECT ROW(1,3::bigint);
SELECT ROW(1,2) INTERSECT ALL SELECT ROW(1,3::bigint);
SELECT ROW('a'::varchar(3)) EXCEPT SELECT ROW('a'::varchar(8));

-- No comparison, or the preceding field decides it.
SELECT ROW(CASE WHEN i=1 THEN ROW(1) ELSE ROW(2::bigint) END) FROM generate_series(1,1) i UNION SELECT ROW(ROW(1));
SELECT ROW(1,2) UNION SELECT ROW(2,3::bigint);
SELECT ROW(1,2) EXCEPT ALL SELECT ROW(NULL::int,3::bigint);
SELECT ROW(1) UNION SELECT ROW(2::bigint) WHERE false;
SELECT ROW(1) UNION ALL SELECT ROW(2::bigint);
SELECT ROW(1) INTERSECT SELECT ROW(2::bigint) LIMIT 0;

-- A sorted SetOp compares groups only as far as the caller reads.
SELECT ROW(i,i) FROM generate_series(1,3) i EXCEPT SELECT ROW(2,1::bigint) LIMIT 1;
SELECT ROW(i,i) FROM generate_series(1,3) i EXCEPT SELECT ROW(2,1::bigint) LIMIT 2;
SELECT ROW(i,i) FROM generate_series(1,3) i INTERSECT SELECT ROW(2,1::bigint);
-- Merge Append stops before comparing the second group. A single Sort
-- over Append has to compare all its input before returning the first row.
SELECT ROW(i,i) FROM ra UNION SELECT ROW(i::int+1,i) FROM rb LIMIT 1;
SELECT ROW(i,i) FROM ra UNION SELECT ROW(i::int+1,i) FROM rb LIMIT 2;
SELECT ROW(i,i) FROM generate_series(1,1000) i UNION SELECT ROW(2,1::bigint) LIMIT 1;

SET work_mem = '64kB';
SELECT count(*) FROM (SELECT ROW(i,i) FROM generate_series(1,20000) i UNION SELECT ROW(1,1::bigint)) s;
SELECT count(*) FROM (SELECT ROW(i,i) FROM generate_series(1,3000) i EXCEPT SELECT ROW(3000,1::bigint)) s;
SELECT count(*) FROM (SELECT ROW(i,i) FROM generate_series(1,3000) i UNION SELECT ROW(3001,1::bigint)) s;
