-- a partition key's comparison function that fails stops what asked for it, with its error
-- (Not here: a query that only reads the partitions there are. 18.6 compares their bounds when its session hasn't them at hand; roll never.)
create function cf(int, int) returns int language plpgsql immutable as $$ begin return btint4cmp($1, $2); end $$;
create operator class cf_ops for type int4 using btree as operator 1 <, operator 2 <=, operator 3 =, operator 4 >=, operator 5 >, function 1 cf(int, int);
create table pt (a int, b text) partition by range (a cf_ops); create table p1 partition of pt for values from (0) to (10); create table p2 partition of pt for values from (10) to (20); create table pd partition of pt default; create table loose (a int, b text);
create table lt (a int) partition by list (a cf_ops); create table l1 partition of lt for values in (1, 2); create table l2 partition of lt for values in (3); create table src (a int); insert into src values (5), (12);
insert into pt values (1, 'a'), (12, 'b'), (30, 'c'); insert into lt values (1), (3); create table w (i int, a int);
create function tries(q text) returns text language plpgsql as $$ begin execute q; return 'went through'; exception when others then return sqlstate || ' ' || sqlerrm; end $$;
create function put(n int) returns text language plpgsql as $$ begin insert into pt values (n, 'f'); return 'put'; exception when others then insert into w values (n, 0); return sqlerrm; end $$;
create function wrong(how text) returns setof text language plpgsql as $$ declare q text; begin
  execute format('create or replace function cf(int, int) returns int language plpgsql immutable as %L', 'begin ' || how || ' end');
  foreach q in array array['insert into pt values (5)', 'insert into pt select a from src', 'insert into lt values (2)', 'select from pt where a = 5', 'select from pt where a > 5', 'select from lt where a in (1, 3)', 'update pt set a = 15 where b = ''a''', 'delete from pt where a = 1', 'create table p3 partition of pt for values from (20) to (30)', 'create table p4 partition of pt for values from (30) to (20)', 'create table l3 partition of lt for values in (4)', 'alter table pt attach partition loose for values from (20) to (30)', 'explain select from pt where a = 5',
    'select 1', 'select from p1', 'insert into src values (7)', 'delete from src where a = 7', 'truncate loose', 'alter table pt add column c int', 'alter table pt drop column c', 'alter table pt rename to pt_', 'alter table pt_ rename to pt'] loop
    return next q || ': ' || tries(q); end loop; end $$;
select * from wrong('return no_such_helper($1, $2);'); select * from wrong('raise exception ''no order'' using errcode = ''22023'';');
insert into pt values (5, 'x'); select 1; select a from pt where a = 5; select put(4); select * from w;
prepare q(int) as select a from pt where a = $1; execute q(5); set plan_cache_mode = force_generic_plan; execute q(5); reset plan_cache_mode; begin; declare c cursor for select a from pt where a = 5; rollback;
select tries('select from pt where a = 5'), tries('select 1');
-- raised by the statement that compares, not by one that a function it calls runs; prepared, it is planned when it is executed
create function calm() returns text stable language plpgsql as $$ begin perform count(*) from src; return 'x'; exception when others then return 'swallowed ' || sqlerrm; end $$; select calm();
select a from pt where a = 5 and b = calm(); select count(*) from pt where a > 5 and b < calm(); prepare r as select a from pt where a = 5; execute r; execute r;
create or replace function cf(int, int) returns int language plpgsql immutable as $$ begin return btint4cmp($1, $2); end $$;
execute q(12); execute r; select tableoid::regclass, * from pt order by a; insert into pt values (5, 'x') returning tableoid::regclass; select a from pt where a = 5;
create or replace function cf(int, int) returns int language plpgsql immutable as $$ begin return no_such_helper($1, $2); end $$; drop table p1; drop table pt; drop table lt;
-- a class whose function is in C, and orders otherwise than the type
create extension citext; create table cp (k citext, n int) partition by range (k citext_pattern_ops); create table cp1 partition of cp for values from ('a') to ('a-c'); create table cp2 partition of cp for values from ('a-c') to ('ac'); create table cp3 partition of cp for values from ('ac') to ('z');
insert into cp values ('A-b', 1), ('a-D', 2), ('AB', 3), ('ad', 4), ('B', 5), ('a', 6) returning tableoid::regclass, *; select n from cp where k = 'a-d'; select tableoid::regclass, n from cp where k ~<~ 'ac' order by n; select n from cp where k ~<~ 'A-C'; create table cp4 partition of cp for values from ('AB') to ('AE');
create table co (k citext, n int) partition by range (k citext_ops); create table co1 partition of co for values from ('A') to ('c'); create table co2 partition of co for values from ('C') to ('z'); insert into co values ('b', 1), ('C', 2), ('D', 3) returning tableoid::regclass; select n from co where k = 'c';
