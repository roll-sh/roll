-- A made operator class is known by its comparison function, not by its name: where a partitioned table puts its rows, and which keys of a
-- unique index are one. And the built-in functions that give the larger or the smaller of two strings, called by name.
CREATE DATABASE locale_cbf TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C';
\c locale_cbf
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE FUNCTION c_int(text, text) RETURNS int LANGUAGE internal IMMUTABLE STRICT AS 'bttextcmp';
CREATE FUNCTION c_arr(text[], text[]) RETURNS int LANGUAGE internal IMMUTABLE STRICT AS 'btarraycmp';
-- (Named as the built-in pattern classes are, and in the order of the collation; one in the order of the bytes, and not named so.)
CREATE OPERATOR CLASS my_pattern_ops FOR TYPE text USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 bttextcmp(text, text);
CREATE OPERATOR CLASS k_int FOR TYPE text USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 c_int(text, text);
CREATE OPERATOR CLASS k_byt FOR TYPE text USING btree AS OPERATOR 1 ~<~, OPERATOR 2 ~<=~, OPERATOR 3 =, OPERATOR 4 ~>=~, OPERATOR 5 ~>~, FUNCTION 1 bttext_pattern_cmp(text, text);
CREATE OPERATOR CLASS k_bpc FOR TYPE bpchar USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 bpcharcmp(bpchar, bpchar);
CREATE OPERATOR CLASS k_arr FOR TYPE text[] USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 c_arr(text[], text[]);
CREATE TABLE p(d text) PARTITION BY RANGE (d my_pattern_ops);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM ('a') TO ('M');
CREATE TABLE pd PARTITION OF p DEFAULT;
INSERT INTO p VALUES ('a'), ('A'), ('b'), ('B'), ('_x'), ('m'), ('M'), ('z'), ('Z');
SELECT tableoid::regclass::text COLLATE "C" r, string_agg(d, ' ' ORDER BY d COLLATE "C") FROM p GROUP BY 1 ORDER BY 1;
SELECT string_agg(d, ' ' ORDER BY d COLLATE "C") FROM p WHERE d < 'b';
SELECT string_agg(d, ' ' ORDER BY d COLLATE "C") FROM p WHERE d ~<~ 'a';
CREATE TABLE b(d text) PARTITION BY RANGE (d k_byt);
CREATE TABLE b1 PARTITION OF b FOR VALUES FROM ('Z') TO ('b');
CREATE TABLE bd PARTITION OF b DEFAULT;
INSERT INTO b VALUES ('a'), ('A'), ('b'), ('B'), ('_x'), ('m'), ('M'), ('z'), ('Z');
SELECT tableoid::regclass::text COLLATE "C" r, string_agg(d, ' ' ORDER BY d COLLATE "C") FROM b GROUP BY 1 ORDER BY 1;
SELECT string_agg(d, ' ' ORDER BY d COLLATE "C") FROM b WHERE d < 'b';
SELECT string_agg(d, ' ' ORDER BY d COLLATE "C") FROM b WHERE d ~<~ 'a';
SELECT string_agg(d, ' ' ORDER BY d COLLATE "C") FROM b WHERE d ~>=~ 'a';
-- (A range type's class too.)
CREATE TYPE r_my AS RANGE (subtype = text, subtype_opclass = my_pattern_ops);
SELECT string_agg(d, ' ' ORDER BY d COLLATE "C") FROM p WHERE d <@ r_my('a', 'M');
SELECT string_agg(d, ' ' ORDER BY d COLLATE "C") FROM p WHERE r_my('a', NULL) @> d;
-- (By a class in the order of the bytes, built-in or made, its bounds are in that order.)
CREATE TYPE r_tp AS RANGE (subtype = text, subtype_opclass = text_pattern_ops);
CREATE TYPE r_byt AS RANGE (subtype = text, subtype_opclass = k_byt, collation = "en-US-x-icu");
SELECT r_tp('B', 'b'), r_byt('B', 'b');
SELECT r_tp('b', 'B');
SELECT string_agg(d, ' ' ORDER BY d COLLATE "C") FROM p WHERE d <@ r_tp('a', 'm');
SELECT string_agg(d, ' ' ORDER BY d COLLATE "C") FROM p WHERE d <@ r_byt('a', 'm');
SELECT string_agg(d, ' ' ORDER BY d COLLATE "C") FROM p x WHERE x.d <@ (SELECT r_tp('a', 'm') OFFSET 0);
CREATE TABLE rs AS SELECT r_tp(d, NULL) r FROM p;
CREATE INDEX rs_r ON rs (r);
CREATE INDEX rs_g ON rs USING gist (r);
SELECT string_agg(r::text, ' ') FROM (SELECT r FROM rs ORDER BY r) q;
SET enable_seqscan = off;
SELECT string_agg(r::text, ' ') FROM (SELECT r FROM rs ORDER BY r) q;
SELECT count(*) FROM rs WHERE r > r_tp('a', NULL);
SELECT count(*) FROM rs WHERE r @> 'a'::text;
SELECT count(*) FROM rs WHERE r && r_tp('B', 'a');
RESET enable_seqscan;
SELECT multirange(r_tp('B', 'Z')) + multirange(r_tp('Y', 'b')) FROM p LIMIT 1;
-- Unique indexes.
CREATE TABLE u1(d text COLLATE ci, i int);
CREATE UNIQUE INDEX u1_d ON u1(d my_pattern_ops);
INSERT INTO u1 VALUES ('a', 1), ('b', 2);
INSERT INTO u1 VALUES ('A', 3);
INSERT INTO u1 VALUES ('A', 3), ('c', 4) ON CONFLICT DO NOTHING;
UPDATE u1 SET d = 'B' WHERE i = 1;
SELECT string_agg(d, ' ' ORDER BY i) FROM u1;
SELECT i FROM u1 WHERE d = 'B';
CREATE TABLE u2(d text COLLATE ci);
CREATE UNIQUE INDEX u2_d ON u2(d k_int);
INSERT INTO u2 VALUES ('a');
INSERT INTO u2 VALUES ('A');
CREATE TABLE u3(d text COLLATE ci);
INSERT INTO u3 VALUES ('a'), ('b'), ('A');
CREATE UNIQUE INDEX u3_d ON u3(d my_pattern_ops);
CREATE UNIQUE INDEX u3_e ON u3((d || '') k_int);
CREATE UNIQUE INDEX u3_b ON u3(d k_byt);
CREATE UNIQUE INDEX u3_c ON u3(d COLLATE "C" my_pattern_ops);
INSERT INTO u3 VALUES ('B');
CREATE TABLE u4(d bpchar, n int);
CREATE UNIQUE INDEX u4_d ON u4(d k_bpc);
INSERT INTO u4 VALUES ('a', 1), ('A', 2);
INSERT INTO u4 VALUES ('a  ', 3);
CREATE TABLE u5(d text[] COLLATE ci);
CREATE UNIQUE INDEX u5_d ON u5(d k_arr);
INSERT INTO u5 VALUES (ARRAY['a', 'b']), (ARRAY['a']);
INSERT INTO u5 VALUES (ARRAY['A', 'B']);
-- The larger and the smaller by name.
SELECT text_larger('B' COLLATE ci, 'b'), text_smaller('B' COLLATE ci, 'b'), bpchar_larger('B'::bpchar COLLATE ci, 'b'::bpchar), bpchar_smaller('B'::bpchar COLLATE ci, 'b'::bpchar);
SELECT text_larger('B', 'a'), text_smaller('B', 'a'), bpchar_larger('B'::bpchar, 'a'::bpchar), bpchar_smaller('B'::bpchar, 'a'::bpchar);
SELECT bpchar_larger('B'::bpchar COLLATE "C", 'a'::bpchar), bpchar_smaller('B'::bpchar COLLATE "C", 'a'::bpchar);
SELECT array_larger(ARRAY['B'], ARRAY['a']), array_smaller(ARRAY['B'], ARRAY['a']), btarraycmp(ARRAY['B'], ARRAY['a']), btarraycmp(ARRAY['B'] COLLATE "C", ARRAY['a']);
SELECT array_larger(ARRAY['B'] COLLATE ci, ARRAY['b']), array_smaller(ARRAY['B'] COLLATE ci, ARRAY['b']), btarraycmp(ARRAY['B'] COLLATE ci, ARRAY['b']);
CREATE TABLE two(c text COLLATE "C", x text COLLATE ci);
INSERT INTO two VALUES ('a', 'A');
SELECT bpchar_larger(c::bpchar, x::bpchar) FROM two;
SELECT array_larger(ARRAY[c], ARRAY[x]) FROM two;
SELECT btarraycmp(ARRAY[c], ARRAY[x]) FROM two;
SELECT btarraycmp(ARRAY[c, c], ARRAY[NULL, x]), array_larger(ARRAY[c], ARRAY[NULL, x]), array_smaller(ARRAY[c], ARRAY[NULL, x]) FROM two;
CREATE AGGREGATE last_text(text) (sfunc = text_larger, stype = text);
CREATE AGGREGATE most_bpchar(bpchar) (sfunc = bpchar_larger, stype = bpchar);
CREATE AGGREGATE least_array(text[]) (sfunc = array_smaller, stype = text[]);
SELECT last_text(v COLLATE ci ORDER BY v COLLATE "C"), most_bpchar(v::bpchar ORDER BY v COLLATE "C"), most_bpchar(v::bpchar COLLATE "C"), least_array(ARRAY[v] ORDER BY v COLLATE "C") FROM (VALUES ('B'), ('b'), ('a')) q(v);
\c postgres
DROP DATABASE locale_cbf;
