-- a stored expression that names a table's or a view's row type finds it whatever the search_path is
create table xw (a int, b int); create type ct as (a int, b int); create view vw as select 1 as a, 2 as b; create materialized view mw as select 1 as a, 2 as b;
create function fw(r xw) returns int language plpgsql immutable as $$ begin return r.a + r.b; end $$;
create function fc(r ct) returns int language plpgsql immutable as $$ begin return r.a + r.b; end $$;
create table w (a int, b int, d int default (row(1, 2)::xw).b, check ((row(a, b)::xw).a < 100));
create index w1 on w (fw(row(a, b)::xw)); create index w2 on w (fc(row(a, b)::ct)); create index w3 on w ((array[row(a, b)::xw])); create index w4 on w (a) where (row(a, b)::xw) is not null;
create index w5 on w (((row(a, b)::vw).a)); create index w6 on w (((row(a, b)::mw).a)); create index w7 on w ((array[]::xw[] is null)); create view v as select row(a, b)::xw as r from w;
set search_path = pg_catalog; insert into public.w values (1, 2), (3, 4); reindex table public.w; select * from public.v; update public.w set a = 5 where a = 3 returning *; insert into public.w values (100, 1); reset search_path;
alter table xw rename to xy; create schema s; alter view vw set schema s; insert into w values (6, 7); select indexrelid::regclass, pg_get_indexdef(indexrelid) from pg_index where indrelid = 'w'::regclass order by 1; select pg_get_viewdef('v'), pg_get_constraintdef(oid) from pg_constraint where conrelid = 'w'::regclass and contype = 'c';
set enable_seqscan = off; select a from w where fw(row(a, b)::xy) = 13; select r from v order by 1;
