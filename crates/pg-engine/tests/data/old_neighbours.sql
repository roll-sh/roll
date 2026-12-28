-- tests/data/old_neighbours.tar.gz: made by a build from before names format 2 (36d402362d): definitions beside an index and a view nobody can tell the meaning of (a field of theirs was renamed), and bodies that write a table with rules.
create type pt as (x int, y text); create table d (id int primary key, k pt, w int); create table s (id int, w int); create table g (id int, w int); create table mr (id int primary key, w int); create table lg (i int, t text);
insert into s values (1, 2); insert into d values (1, '(1,a)', 5), (2, '(2,b)', 6); insert into mr values (1, 1);
create index bad on d (((k).y)); create view badv as select id, (k).y as yy from d;
create view v3 as select id, upper(yy) as u from badv; create view v4 as select id, (select count(*) from badv) as n from s; create view v5 as select * from v3;
create procedure p1() begin atomic merge into d m using s on s.id = m.id when matched then update set w = s.w; end;
create procedure p2() begin atomic insert into d (id, w) values (1, 7) on conflict (id) do update set w = excluded.w; end;
create procedure p3() begin atomic update d set w = w + 1 where id = 1; end;
create procedure p4() begin atomic delete from d using s where s.id = d.id and s.w = 99; end;
create procedure p5() begin atomic insert into d (id, w) select id + 10, w from s; end;
create function f2() returns bigint begin atomic select count(*) from badv where lower(yy) = yy; end;
create rule r1 as on insert to g where new.w = 5 do also insert into d (id, w) values (new.id + 100, abs(new.w)); create rule r2 as on delete to g do also delete from d where id = old.id + 100;
create policy po on s using (exists (select from badv where badv.id = s.id));
create procedure m1() begin atomic merge into mr m using s on s.id = m.id when matched then update set w = abs(s.w - 9); insert into lg values (1, upper('m')); end;
create procedure m2() begin atomic insert into mr values (1, abs(-3)) on conflict (id) do update set w = greatest(mr.w, excluded.w); insert into lg values (2, lower('I')); end;
create rule rr as on update to mr do also insert into lg values (new.id, 'rule');
create function upper(varchar) returns text language sql immutable as $$ select 'late' $$; create function abs(bigint) returns bigint language sql immutable as 'select 0::bigint';
-- a generated column of theirs is lost: what writes the table is renamed, asked about and dropped beside it; and a view that is written
create table e (id int primary key, k pt, w int); insert into e values (1, '(1,a)', 5), (2, '(2,b)', 6); alter table e add column gg text generated always as ((k).y || 'g') stored;
create table s2 (id int, w int); insert into s2 values (1, 2), (7, 7); create function fx(int) returns int language sql immutable as 'select $1 * 10'; create view ev as select id, w from e; create view badw as select id, w, (k).y as yy from e;
create procedure b2() begin atomic merge into e using s2 on s2.id = e.id when matched then update set w = fx(s2.w) + e.w; end;
create procedure b3() begin atomic update e set w = e.w + s2.w from s2 where s2.id = e.id; end;
create procedure b4() begin atomic update ev set w = ev.w + s2.w from s2 where s2.id = ev.id; end;
create procedure b5() begin atomic insert into badw (id, w) values (50, 1), (51, 1); end;
create procedure b6() begin atomic insert into badw (id, w) values (50, 3) on conflict (id) do update set w = excluded.w + badw.w; end;
create procedure b7() begin atomic update badw set w = badw.w + s2.w from s2 where s2.id = badw.id; end;
create procedure b8() begin atomic delete from badw where id = 51; end;
create procedure b9() begin atomic merge into badw b using s2 on s2.id = b.id when matched then update set w = s2.w + b.w when not matched then insert (id, w) values (s2.id, s2.w); end;
create rule r3 as on insert to s2 do also update e set w = fx(new.w) where id = new.id;
-- a literal the writing sessions read in their own zone, in functions: what is computed with them
set timezone = 'America/New_York'; create function late(timestamptz) returns bool immutable return $1 > '2026-06-01 00:00'::timestamptz; create function later(timestamptz) returns bool immutable return not late($1); create function told(timestamptz) returns bool language sql immutable as 'select public.later($1)';
create table lt (id int, ts timestamptz); insert into lt select g, '2026-05-31 12:00+00'::timestamptz + g * interval '1 hour' from generate_series(0, 47) g; create index lt_p on lt (id) where late(ts); create index lt_e on lt (later(ts)); create index lt_t on lt (told(ts));
create table lp (id int, ts timestamptz) partition by list (late(ts)); create table lp1 partition of lp for values in (true); create table lp2 partition of lp for values in (false); insert into lp select * from lt;
create table lc (ts timestamptz constraint lc_not check (not late(ts))); insert into lc values ('2026-06-01 02:00+00'); create table lf (ts timestamptz constraint lf_fits check (late(ts))); insert into lf values ('2026-06-02 00:00+00');
create table lv (ts timestamptz, v bool generated always as (ts > '2026-06-01 00:00'::timestamptz) virtual, constraint lv_not check (not v)); insert into lv values ('2026-06-01 02:00+00'); reset timezone;
-- a body nobody can tell the meaning of, whose names psql counts as its own words (it sends what comes after them by itself)
create table hit (n int); create function a() returns int language sql as 'insert into hit values (1) returning n'; create schema mal; create function mal.eq(int, int) returns bool language sql immutable as 'select $1 = $2'; create operator mal.=#= (leftarg = int, rightarg = int, function = mal.eq);
create function hz() returns bool language sql begin atomic select (select 1 as case); select 2 as end; select a(); select 'it''s \ ' <> 'x'; select 1 operator(mal.=#=) 0; end;
create schema gone; alter operator mal.=#= (int, int) set schema gone;
-- a rule nobody can tell the meaning of is in no rename's way
create table ru (id int, w int); create table rs (id int); create function low(text) returns text language sql immutable as 'select lower($1)'; create rule und as on insert to rs do also update ru set w = 1 where low((select (k).y from d limit 1)) = 'a';
-- a word that is spelled like a time beside a time: the one goes on being a word, the other the time of each use
create role nb_u login; create table nw (id int, state text, j jsonb, ts timestamptz default '2020-01-01'); insert into nw values (1, 'now', '{"s":"now"}'), (2, 'x', '{"s":"x"}');
create function either(text) returns text language sql immutable as 'select $1'; create function either(timestamptz) returns text language sql immutable as $$ select 'T' $$;
create table nw1 as table nw; alter table nw1 enable row level security; create policy a on nw1 using (state <> concat('now') and ts < 'now'); create table nw2 as table nw; alter table nw2 enable row level security; create policy a on nw2 using (state <> either('now') and ts < 'now');
create table nw3 as table nw; alter table nw3 enable row level security; create policy a on nw3 using (not j @> jsonb_build_object('s', 'now') and ts < 'now'); create table nw4 as table nw; alter table nw4 enable row level security; create policy a on nw4 using (ts < 'now' and state <> format('%s', 'now') and ts < 'now' and state <> 'now');
grant select on nw1, nw2, nw3, nw4 to nb_u; create view nwv as select id, either('now') as f, format('%s', 'now') as g, concat('now') as h, 'now' as k, ts < 'now' as l from nw where state <> concat('now') and ts < 'now'; create table nwd (a text default concat('now'), b timestamptz default 'now', c text default format('%s|%s', 'now', 'now'::timestamptz > '2020-01-01'));
create function nwf() returns text language sql begin atomic select concat('now') where now() >= 'now'; end;
create table nwc (a text, ts timestamptz default '2020-01-01', check (a <> concat('now') and ts <= 'now'));
-- another role's function that a view called, and one its owner made since; and the owner's cast by another role's function, which can be no other
create role nb_o login; create role nb_x login; create schema ya; grant usage, create on schema ya to nb_o, nb_x; set role nb_x; create function ya.f(varchar) returns text language sql immutable as $$ select 'theirs' $$;
set role nb_o; create view ya.vy as select ya.f('a'::varchar); create function ya.f(text) returns text language sql immutable as $$ select 'mine' $$; create type ya.ct as (a int); set role nb_x; create function ya.ct2i(ya.ct) returns int language sql immutable as 'select ($1).a';
set role nb_o; create cast (ya.ct as int) with function ya.ct2i(ya.ct); create view ya.vc as select row(5)::ya.ct::int as i; reset role;
-- a CHECK's function runs as the table's owner when its rows are looked at again, not as whoever upgrades
set role nb_o; create function ya.who(int) returns bool language plpgsql as 'begin if (select rolsuper from pg_catalog.pg_roles where rolname = current_user) then raise exception $$run as %$$, current_user; end if; return true; end';
create table ya.wt (i int constraint wt_who check (ya.who(i))); insert into ya.wt values (1); reset role;
-- what a function computed, which finds its helper by the session's path: that it fails where nobody has one says nothing of the rows
create function norm(text) returns text language sql immutable as $$ select lower($1) $$; create function keyed(text) returns text language plpgsql immutable as $$ begin return norm($1); end $$; create function okay(text) returns bool language plpgsql immutable as $$ begin return norm($1) <> 'bad'; end $$;
create table bn (id int, s text constraint bn_okay check (okay(s))); create unique index bn_u on bn (keyed(s)); create index bn_p on bn (id) where okay(s); insert into bn values (1, 'A'); create table bq (s text) partition by list (keyed(s)); create table bq1 partition of bq for values in ('a'); create table bq2 partition of bq for values in ('b'); insert into bq values ('A'), ('b');
-- a time inside of a longer literal
create type clk as (a timestamptz, b text); create table cw (id int, r tstzrange default '[now,)', a timestamptz[] default '{now,2001-01-01}', c clk default '(now,nowhere)', d date default 'today'); create view cwv as select d = any ('{today,tomorrow}') as today, '[today,tomorrow)'::daterange @> d as within, '{now}'::text[] as word from cw;
-- a CHECK of a child nobody can tell the meaning of proves nothing about the parent's views
create table par (id int primary key); create table kid (k pt, constraint kid_c check ((k).y <> 'q')) inherits (par); create view pav as select id from par; insert into par values (1);
-- a literal of a domain, or of a composite with one, is read again: its CHECK was asked when it was made, and doesn't run now
set role nb_o; create table ya.ran (super bool); create function ya.dwho(text) returns bool language plpgsql as 'begin insert into ya.ran select rolsuper from pg_catalog.pg_roles where rolname = current_user; return true; end'; create domain ya.dd as text check (ya.dwho(value)); create type ya.dct as (a ya.dd, b int);
create table ya.dt (i int default 1, c ya.dct default '(d,1)', a ya.dd[] default '{d,e}', check (('(k,1)'::ya.dct).b = 1 or i > 0)); create index on ya.dt (i) where ('(x,1)'::ya.dct).b = 1; create view ya.dv as select ('(v,1)'::ya.dct).a as a, 'z'::ya.dd as c, 1 as i; create function ya.db() returns int begin atomic select ('(f,7)'::ya.dct).b; end;
insert into ya.dt default values; reset role; grant usage on schema ya to nb_u; grant select on ya.dv to nb_u;
delete from ya.ran;
-- the same where there is a reason to look: they call one whose body has its meaning from the upgrade. A helper on their owner's path is found; one that isn't tells nothing
create function same(text) returns text language sql immutable return $1; create schema off; create function off.path(text) returns text language sql immutable as 'select $1'; set search_path = public, off;
create function keyed2(text) returns text language plpgsql immutable as $$ begin return norm(same($1)); end $$; create function lost(text) returns text language plpgsql immutable as $$ begin return path(norm(same($1))); end $$;
create table bo (id int, s text constraint bo_k check (keyed2(s) <> 'bad'), constraint bo_l check (lost(s) <> 'bad')); create unique index bo_u on bo (keyed2(s)); create unique index bo_v on bo (lost(s)); insert into bo values (1, 'A'); create table br (s text) partition by list (lost(s)); create table br1 partition of br for values in ('a'); create table br2 partition of br for values in ('b'); insert into br values ('A'), ('b'); reset search_path;
create function ya.std(int) returns int language sql immutable return $1; set role nb_o; create function ya.who2(int) returns bool language plpgsql as 'begin insert into ya.ran select rolsuper from pg_catalog.pg_roles where rolname = current_user; return ya.std($1) = $1; end'; create table ya.wu (i int constraint wu_who check (ya.who2(i))); insert into ya.wu values (1); delete from ya.ran; reset role;
-- another role's type of a name that a definition has without its schema
create domain public.dword as text; create function public.wd(a text default 'x'::dword) returns text language sql as 'select $1'; set role nb_x; create domain ya.dword as int; reset role;
-- the builds before kept an argument's and a domain's default as it was typed: an extension's operators and functions stay its
create extension citext; create function cdef(a bool default ('q'::citext = 'Q'), b bool default (regexp_match('q'::citext, 'Q') is not null)) returns text language sql as 'select $1::text || $2'; create domain cdom as bool default ('q'::citext = 'Q'); create table cdt (d cdom, e citext check (e <> 'BAD'), f bool default ('q'::citext in ('Q')));
alter type pt rename attribute y to z;
