-- NOT EXISTS over an outer join whose missing side has an equality of its own, planned as a filter or below a sort: it isn't asked again of the rows that lack that side.
CREATE SCHEMA a365_nn; SET search_path = a365_nn; CREATE TABLE o(k int, v int); INSERT INTO o VALUES (1, 2), (5, 5); CREATE TABLE a(k int, v int); INSERT INTO a VALUES (7, 7); CREATE TABLE b(k int); INSERT INTO b VALUES (1); CREATE TABLE c(k int); INSERT INTO c VALUES (1); ANALYZE o, a, b, c;
CREATE VIEW wa AS SELECT k, v FROM a x WHERE EXISTS (SELECT FROM a y WHERE x.k = y.k); CREATE VIEW l AS SELECT coalesce(y.k, 2) k FROM c x LEFT JOIN c y ON x.k = y.k;
SELECT * FROM o WHERE NOT EXISTS (SELECT FROM wa a LEFT JOIN (b JOIN l c ON coalesce(b.k, 1) = coalesce(c.k, 2)) ON a.k = b.k WHERE coalesce(b.k, 1) = o.k AND coalesce(c.k, 2) = o.v);
SELECT * FROM o WHERE NOT EXISTS (SELECT FROM (b JOIN l c ON coalesce(b.k, 1) = coalesce(c.k, 2)) RIGHT JOIN wa a ON a.k = b.k WHERE coalesce(b.k, 1) = o.k AND coalesce(c.k, 2) = o.v);
SELECT * FROM o WHERE NOT EXISTS (SELECT FROM wa a LEFT JOIN (b JOIN l c ON coalesce(b.k, 1) = coalesce(c.k, 2)) ON a.k = b.k WHERE coalesce(b.k, 1) = o.k AND coalesce(c.k, 2) = o.v AND coalesce(b.k, 1) = coalesce(c.k, 2));
SELECT * FROM o WHERE NOT EXISTS (SELECT FROM a LEFT JOIN (b JOIN c ON coalesce(b.k, 1) = coalesce(c.k, 2)) ON a.k = b.k WHERE coalesce(b.k, 1) = o.k AND coalesce(c.k, 2) = o.v);
SELECT * FROM o WHERE NOT EXISTS (SELECT FROM b JOIN c ON b.k = c.k WHERE b.k = o.k AND c.k = o.v) ORDER BY k;
DELETE FROM o WHERE NOT EXISTS (SELECT FROM wa a LEFT JOIN (b JOIN l c ON coalesce(b.k, 1) = coalesce(c.k, 2)) ON a.k = b.k WHERE coalesce(b.k, 1) = o.k AND coalesce(c.k, 2) = o.v) RETURNING *; SELECT * FROM o;
SET client_min_messages = error; DROP SCHEMA a365_nn CASCADE;
