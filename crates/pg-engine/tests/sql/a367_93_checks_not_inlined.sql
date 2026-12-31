-- A CHECK meets the error of a constant in an SQL function's body only where the function is inlined: not one that is strict and calls what isn't, or that is stable and calls what is volatile. Those run when the row comes to them.
create function boom() returns int language plpgsql immutable as 'begin return 0; end';
create function boomv() returns int language plpgsql volatile as 'begin return 0; end';
create function div0() returns int language sql immutable as 'select 1/1';
create function vol(int) returns int language plpgsql volatile as 'begin return $1; end';
create function s1(i int) returns bool language sql immutable strict as 'select i > boom()';
create function s2(i int) returns bool language sql strict as 'select i > boomv()';
create function s3(i int) returns bool language sql immutable strict as 'select i > div0()';
create function s4(i int, j int default 1) returns bool language sql immutable strict as 'select i > j + boom()';
create function s5(i int) returns bool language sql immutable strict as 'select case when i > 0 then true else boom() > 0 end';
create function s6(i int) returns bool language sql stable as 'select i > boom() + vol(i)';
create function s7(i int) returns bool language sql immutable strict begin atomic select i > boom(); end;
create function s8(i int) returns bool language sql immutable as 'select s1(i)';
create function plain(i int) returns bool language sql immutable as 'select i > boom()';
create function s9(i int) returns bool language sql immutable strict as 'select plain(i)';
create function fine(int) returns int language plpgsql immutable as 'begin return $1; end';
create domain d1 as int check (s1(value)); create table t1(a d1, b int); create table c1(a int check (s1(a))); create table e1(a int check (s1(a)), check (a is null or a >= fine(-9)));
create domain d2 as int check (s2(value)); create table t2(a d2, b int); create table c2(a int check (s2(a))); create table e2(a int check (s2(a)), check (a is null or a >= fine(-9)));
create domain d3 as int check (s3(value)); create table t3(a d3, b int); create table c3(a int check (s3(a))); create table e3(a int check (s3(a)), check (a is null or a >= fine(-9)));
create domain d4 as int check (s4(value)); create table t4(a d4, b int); create table c4(a int check (s4(a))); create table e4(a int check (s4(a)), check (a is null or a >= fine(-9)));
create domain d5 as int check (s5(value)); create table t5(a d5, b int); create table c5(a int check (s5(a))); create table e5(a int check (s5(a)), check (a is null or a >= fine(-9)));
create domain d6 as int check (value is null or s1(value)); create table t6(a d6, b int); create table c6(a int check (a is null or s1(a))); create table e6(a int check (a is null or s1(a)), check (a is null or a >= fine(-9)));
create domain d7 as int check (value > 0 or s1(value)); create table t7(a d7, b int); create table c7(a int check (a > 0 or s1(a))); create table e7(a int check (a > 0 or s1(a)), check (a is null or a >= fine(-9)));
create domain d8 as int check (coalesce(s1(value), true)); create table t8(a d8, b int); create table c8(a int check (coalesce(s1(a), true))); create table e8(a int check (coalesce(s1(a), true)), check (a is null or a >= fine(-9)));
create domain d9 as int check (value > 0 or s6(value)); create table t9(a d9, b int); create table c9(a int check (a > 0 or s6(a))); create table e9(a int check (a > 0 or s6(a)), check (a is null or a >= fine(-9)));
create domain d10 as int check (s7(value)); create table t10(a d10, b int); create table c10(a int check (s7(a))); create table e10(a int check (s7(a)), check (a is null or a >= fine(-9)));
create domain d11 as int check (value > 0 or s8(value)); create table t11(a d11, b int); create table c11(a int check (a > 0 or s8(a))); create table e11(a int check (a > 0 or s8(a)), check (a is null or a >= fine(-9)));
create domain d12 as int check (s9(value)); create table t12(a d12, b int); create table c12(a int check (s9(a))); create table e12(a int check (s9(a)), check (a is null or a >= fine(-9)));
create domain d13 as int check (value > 0 or plain(value)); create table t13(a d13, b int); create table e13(a int check (a > 0 or plain(a)), check (a is null or a >= fine(-9)));
create table src(n int, p int); insert into src values (null, 5);
create function in_v(i int) returns bool language sql as 'select i > boom()'; create function in_s(i int) returns bool language sql stable as 'select i > boom()'; create function in_vs(i int) returns bool language sql strict as 'select i > boom()';
create function w1(i int) returns bool language sql immutable as 'select in_v(i)'; create function w2(i int) returns bool language sql immutable as 'select in_s(i) and i < 99'; create function w3(i int) returns bool language sql stable as 'select not in_v(i)'; create function w4(i int) returns bool language sql immutable strict as 'select in_vs(i)';
create domain dw1 as int check (value > 0 or w1(value)); create domain dw2 as int check (value > 0 or w2(value)); create domain dw3 as int check (value > 0 or w3(value)); create domain dw4 as int check (value > 0 or w4(value)); create table tw(a dw1, b dw2, c dw3, d dw4);
create table cw(a int check (a > 0 or w1(a)), b int check (b > 0 or w2(b)), c int check (c > 0 or w3(c)), d int check (d > 0 or w4(d)));
create or replace function boom() returns int language plpgsql immutable as 'begin raise ''boom''; end';
create or replace function boomv() returns int language plpgsql volatile as 'begin raise ''boom''; end';
create or replace function div0() returns int language sql immutable as 'select 1/(length('''')::int)';
-- a domain's: NULL, NULL from a table, a value, a value from a table.
insert into t1(a) values (null); insert into t1(a) select n from src; insert into t1(a) values (5); insert into t1(a) select p from src;
insert into t2(a) values (null); insert into t2(a) select n from src; insert into t2(a) values (5); insert into t2(a) select p from src;
insert into t3(a) values (null); insert into t3(a) select n from src; insert into t3(a) values (5); insert into t3(a) select p from src;
insert into t4(a) values (null); insert into t4(a) select n from src; insert into t4(a) values (5); insert into t4(a) select p from src;
insert into t5(a) values (null); insert into t5(a) select n from src; insert into t5(a) values (5); insert into t5(a) select p from src;
insert into t6(a) values (null); insert into t6(a) select n from src; insert into t6(a) values (5); insert into t6(a) select p from src;
insert into t7(a) values (null); insert into t7(a) select n from src; insert into t7(a) values (5); insert into t7(a) select p from src;
insert into t8(a) values (null); insert into t8(a) select n from src; insert into t8(a) values (5); insert into t8(a) select p from src;
insert into t9(a) values (null); insert into t9(a) select n from src; insert into t9(a) values (5); insert into t9(a) select p from src;
insert into t10(a) values (null); insert into t10(a) select n from src; insert into t10(a) values (5); insert into t10(a) select p from src;
insert into t11(a) values (null); insert into t11(a) select n from src; insert into t11(a) values (5); insert into t11(a) select p from src;
insert into t12(a) values (null); insert into t12(a) select n from src; insert into t12(a) values (5); insert into t12(a) select p from src;
insert into t13(a) values (null); insert into t13(a) select n from src; insert into t13(a) values (5); insert into t13(a) select p from src;
-- a table's: NULL, NULL from a table, a value, a value from a table.
insert into c1(a) values (null); insert into c1(a) select n from src; insert into c1(a) values (5); insert into c1(a) select p from src;
insert into c2(a) values (null); insert into c2(a) select n from src; insert into c2(a) values (5); insert into c2(a) select p from src;
insert into c3(a) values (null); insert into c3(a) select n from src; insert into c3(a) values (5); insert into c3(a) select p from src;
insert into c4(a) values (null); insert into c4(a) select n from src; insert into c4(a) values (5); insert into c4(a) select p from src;
insert into c5(a) values (null); insert into c5(a) select n from src; insert into c5(a) values (5); insert into c5(a) select p from src;
insert into c6(a) values (null); insert into c6(a) select n from src; insert into c6(a) values (5); insert into c6(a) select p from src;
insert into c7(a) values (null); insert into c7(a) select n from src; insert into c7(a) values (5); insert into c7(a) select p from src;
insert into c8(a) values (null); insert into c8(a) select n from src; insert into c8(a) values (5); insert into c8(a) select p from src;
insert into c9(a) values (null); insert into c9(a) select n from src; insert into c9(a) values (5); insert into c9(a) select p from src;
insert into c10(a) values (null); insert into c10(a) select n from src; insert into c10(a) values (5); insert into c10(a) select p from src;
insert into c11(a) values (null); insert into c11(a) select n from src; insert into c11(a) values (5); insert into c11(a) select p from src;
insert into c12(a) values (null); insert into c12(a) select n from src; insert into c12(a) values (5); insert into c12(a) select p from src;
-- a table's, beside one that asks for a constant: NULL, NULL from a table, a value, a value from a table.
insert into e1(a) values (null); insert into e1(a) select n from src; insert into e1(a) values (5); insert into e1(a) select p from src;
insert into e2(a) values (null); insert into e2(a) select n from src; insert into e2(a) values (5); insert into e2(a) select p from src;
insert into e3(a) values (null); insert into e3(a) select n from src; insert into e3(a) values (5); insert into e3(a) select p from src;
insert into e4(a) values (null); insert into e4(a) select n from src; insert into e4(a) values (5); insert into e4(a) select p from src;
insert into e5(a) values (null); insert into e5(a) select n from src; insert into e5(a) values (5);
insert into e6(a) values (null); insert into e6(a) select n from src; insert into e6(a) values (5); insert into e6(a) select p from src;
insert into e7(a) values (null); insert into e7(a) select n from src; insert into e7(a) values (5); insert into e7(a) select p from src;
insert into e8(a) values (null); insert into e8(a) select n from src; insert into e8(a) values (5); insert into e8(a) select p from src;
insert into e9(a) values (null); insert into e9(a) select n from src; insert into e9(a) values (5); insert into e9(a) select p from src;
insert into e10(a) values (null); insert into e10(a) select n from src; insert into e10(a) values (5); insert into e10(a) select p from src;
insert into e11(a) values (null); insert into e11(a) select n from src; insert into e11(a) values (5); insert into e11(a) select p from src;
insert into e12(a) values (null); insert into e12(a) select n from src; insert into e12(a) values (5); insert into e12(a) select p from src;
insert into e13(a) values (null); insert into e13(a) select n from src; insert into e13(a) values (5); insert into e13(a) select p from src;
-- An immutable function over one that is declared more volatile, whatever its body is.
insert into tw values (1, 2, 3, 4); insert into tw values (0, 2, 3, 4); insert into tw values (1, 0, 3, 4); insert into tw values (1, 2, 0, 4); insert into tw values (1, 2, 3, null);
insert into cw values (1, 2, 3, 4); insert into cw values (0, 2, 3, 4); insert into cw values (1, 0, 3, 4); insert into cw values (1, 2, 0, 4); insert into cw values (1, 2, 3, null);
-- COPY, UPDATE, a cast.
copy t1(a) from stdin;
\N
\.
copy e1(a) from stdin;
\N
\.
copy t3(a) from stdin;
\N
\.
copy e3(a) from stdin;
\N
\.
copy t6(a) from stdin;
\N
\.
copy e6(a) from stdin;
\N
\.
copy t7(a) from stdin;
5
\.
copy e7(a) from stdin;
5
\.
copy t9(a) from stdin;
5
\.
copy e9(a) from stdin;
5
\.
copy t10(a) from stdin;
\N
\.
copy e10(a) from stdin;
\N
\.
update t1 set b = 1; update t1 set a = null; update t7 set b = 1; update e7 set a = 6;
select null::d1 is null; select n::d1 is null from src; select n::d3 is null from src; select p::d7 from src;
select (select count(*) from t1) t1, (select count(*) from t2) t2, (select count(*) from t3) t3, (select count(*) from t4) t4, (select count(*) from t5) t5, (select count(*) from t6) t6, (select count(*) from t7) t7, (select count(*) from t8) t8, (select count(*) from t9) t9, (select count(*) from t10) t10, (select count(*) from t11) t11, (select count(*) from t12) t12, (select count(*) from t13) t13, (select count(*) from c1) c1, (select count(*) from c2) c2, (select count(*) from c3) c3, (select count(*) from c4) c4, (select count(*) from c5) c5, (select count(*) from c6) c6, (select count(*) from c7) c7, (select count(*) from c8) c8, (select count(*) from c9) c9, (select count(*) from c10) c10, (select count(*) from c11) c11, (select count(*) from c12) c12, (select count(*) from e1) e1, (select count(*) from e2) e2, (select count(*) from e3) e3, (select count(*) from e4) e4, (select count(*) from e5) e5, (select count(*) from e6) e6, (select count(*) from e7) e7, (select count(*) from e8) e8, (select count(*) from e9) e9, (select count(*) from e10) e10, (select count(*) from e11) e11, (select count(*) from e12) e12, (select count(*) from e13) e13;
