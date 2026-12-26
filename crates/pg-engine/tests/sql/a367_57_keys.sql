-- What a key of an index, a partitioned table or statistics is: a column however it is written, and a call of a function that gives its argument is that call.
create function f(int) returns int immutable language sql as 'select $1'; create function f(text) returns text immutable language sql as 'select $1';
create table p1(a int, b text) partition by range (f(a)); create table p2(a int, b text) partition by range ((a));  create table p4(a int, b text) partition by list ((b collate "C")); create table p5(a int, b text) partition by list (f(b) collate "C");
select relname, pg_get_partkeydef(oid) from pg_class where relname ~ '^p[0-9]$' order by 1;
create table t(a int, b text); create index i1 on t (f(a)); create index i2 on t ((t.a)); create index i3 on t ((a)); create index i4 on t ((b collate "C")); create index i5 on t (f(b) collate "C"); create index i6 on t ((public.t.a)); create index i7 on t ((a::int)); create index i8 on t ((b::text));
select pg_get_indexdef(oid) from pg_class where relname ~ '^i[0-9]$' order by relname;
create statistics s1 on f(a), b from t; create statistics s2 on (t.a), b from t; create statistics s3 on (a), (b) from t; create statistics s4 on (a::int), b from t; select stxname, pg_get_statisticsobjdef(oid), stxkeys from pg_statistic_ext order by 1;
create or replace function f(int) returns int immutable language sql as 'select -$1'; select pg_get_indexdef('i1'::regclass); create table p1a partition of p1 for values from (-10) to (0); insert into p1 values (5, 'x'); select tableoid::regclass, * from p1;
