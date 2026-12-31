-- Bodies with (x).* and x.* in them are shown column by column, and a function made again from what is shown is the same one: a dump keeps it.
create schema a57s; set search_path = a57s, public;
create type ct as (u int, w text); create type two as (c ct, k int); create table tg(u int unique, w text, n int default 5); create table src(id int, c ct, u int, w text); insert into src values (1, row(70, 'seven')::ct, 1, 'a');
create function pc(int) returns ct language plpgsql stable as 'begin return row($1, ''p'')::a57s.ct; end';
create function b01(x ct) returns void begin atomic insert into tg values ((x).*, 1); end;
create function b02(x ct) returns void begin atomic insert into tg values ((x).*, 1), (92, 'b', default), ((pc(93)).*, 3); end;
create function b03(x ct, y two) returns void begin atomic insert into tg values (x.*, default); insert into tg(w, n, u) values ((y.c).w, y.k, ((y).c).u); end;
create function b04(x ct) returns setof tg begin atomic insert into tg values ((x).*, 4) returning *; end;
create function b05(x ct) returns void begin atomic insert into tg values ((x).*, 1) on conflict (u) do update set w = excluded.w || '+' where tg.n > 0; end;
create function b06(x ct) returns bigint begin atomic with q as (insert into tg values ((coalesce(x, row(1, 'a')::ct)).*, 6) returning *) select count(*) from q; end;
create function b07(x ct) returns void begin atomic merge into tg using (select x.*) m(a, b) on tg.u = m.a when matched then update set w = m.b || '!' when not matched then insert values (m.*, 7); end;
create function b08(x ct) returns ct begin atomic select x.*; end;
create function b09(x ct) returns setof ct begin atomic select x.* union all values ((x).*), (3, 'c'); end;
create function b10() returns void begin atomic insert into tg select (s.c).*, 10 from src s; insert into tg(u) select count(*) + 100 from (select a57s.src.* from a57s.src) z; end;
create function b11(x ct) returns void begin atomic update tg set (u, w) = (select x.*) where n = 1; delete from tg using (select (x).*) d(a, b) where tg.u = d.a and tg.n = 4; end;
create function b13(x ct) returns void begin atomic update tg set (u, w) = row(x.*) where u = 11; update tg set (w, n) = ('set', default) where u = 12; end;
create function b12(x ct) returns void begin atomic insert into tg values (((array[x])[1]).*, 1), ((select c from src limit 1).u, (row(1, 'z')::ct).w, 2); end;
select proname, pg_get_functiondef(oid) from pg_proc where pronamespace = 'a57s'::regnamespace and proname ~ '^b' order by 1;
do $$ declare f record; d text; e text; begin
  for f in select oid, proname from pg_proc where pronamespace = 'a57s'::regnamespace and proname ~ '^b' order by proname loop
    d := pg_get_functiondef(f.oid); execute 'drop function ' || f.oid::regprocedure; execute d;
    select pg_get_functiondef(p.oid) into e from pg_proc p where p.pronamespace = 'a57s'::regnamespace and p.proname = f.proname; raise notice '% made again, the same: %', f.proname, e = d;
  end loop; end $$;
select b01(row(11, 'one')::ct); select b02(row(12, 'two')::ct); select b03(row(13, 'three')::ct, row(row(14, 'four')::ct, 9)::two); select * from b04(row(15, 'five')::ct); select b05(row(15, 'again')::ct); select b06(null); select b07(row(15, 'm')::ct), b07(row(16, 'm')::ct); select * from b08(row(1, 'r')::ct); select * from b09(row(2, 'q')::ct) order by 1; select b10(); select b11(row(15, 'gone')::ct); select b12(row(17, 'l')::ct); select b13(row(18, 'row')::ct);
select * from tg order by 1;
-- After a rename, and with another table of the name in front.
alter type ct rename attribute w to ww; alter table tg rename w to t; create schema a57z; create table a57z.tg(z int); set search_path = a57z, a57s, public;
select pg_get_functiondef('b02'::regproc), pg_get_functiondef('b07'::regproc); select b01(row(21, 'x')::ct); select u, t, n from a57s.tg where u = 21;
set client_min_messages = warning; drop schema a57s, a57z cascade;
