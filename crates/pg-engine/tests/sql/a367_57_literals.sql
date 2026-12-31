-- A literal in a stored definition keeps the value it had when the definition was made, whatever the settings, the
-- search path and the time are when it is used.
create schema a367lit; set search_path = a367lit;
set timezone = 'Asia/Tokyo'; set datestyle = 'ISO, DMY'; set intervalstyle = 'sql_standard';

create table t(id int, ts timestamptz default '2026-06-01 00:00', n timestamptz default 'now', d date default '03/04/2026', tz timetz default '10:00',
  td date default 'today', i interval default '-1-2', im interval minute default '5', p timestamptz(0) default '2026-06-01 00:00:00.7');
create table c(ts timestamptz check (ts >= '2026-06-01 00:00'), d date check (d >= '03/04/2026'), i interval check (i > '-1 2:00:00'));
create table g(ts timestamptz, b bool generated always as (ts > '2026-06-01 00:00'::timestamptz) stored);
create table ix(ts timestamptz);
insert into ix values ('2026-06-01 00:00+09'), ('2026-06-01 05:00+09');
create index ixp on ix(ts) where ts > '2026-06-01 00:00'::timestamptz;
create view v as select ts from ix where ts > '2026-06-01 00:00'::timestamptz;
create view bare as select ts from ix where ts > '2026-06-01' and ts in ('2026-06-01 05:00', '2026-06-01 06:00') union select '2026-06-01 07:00';
create view steps as select '2026-06-01 00:00'::text::timestamptz a, '03/04/2026'::text::date b, '2026-06-01'::date::timestamptz c, '-1 2:00:00'::text::interval d;
create view many as select '{2026-06-01 00:00,NULL}'::timestamptz[] a, '[2026-06-01 00:00,2026-06-02 00:00)'::tstzrange r, '{[2026-06-01 00:00,2026-06-02 00:00)}'::tstzmultirange m,
  '[03/04/2026,05/04/2026]'::daterange dr, '03/04/2026'::date d, date '03/04/2026' d2, timestamptz '2026-06-01 00:00' z, '2026-06-01 00:00'::timestamptz(0) z0, '1 day -2 hours'::interval i,
  '-1-2'::interval j, '-1 2:03:04'::interval k, interval '5' minute l, '10:00'::timetz o, 'infinity'::timestamptz p, '0044-03-15 12:00 BC'::timestamptz q, '\x6162'::bytea b;
create view abbr as select 1 a; set timezone_abbreviations = 'India'; create or replace view abbr as select 1 a, '2026-01-01 00:00 IST'::timestamptz z; reset timezone_abbreviations;
create type co as (ts timestamptz, r regclass, d date); create table named(); create view comp as select '("2026-06-01 00:00",named,03/04/2026)'::co x, '{"(\"2026-06-01 00:00\",named,)"}'::co[] y;
create domain dm as timestamptz default '2026-06-01 00:00' check (value > '2020-01-01 00:00'::timestamptz); create table dt(x dm, y int);
create view domains as select '2026-06-01 00:00'::dm x;
create function f(x timestamptz default '2026-06-01 00:00') returns timestamptz language sql as 'select x';
create function b(out timestamptz, out date) language sql begin atomic select '2026-06-01 00:00'::timestamptz, '03/04/2026'::date; end;
create function s() returns timestamptz language sql as $$ select '2026-06-01 00:00'::timestamptz $$;
create rule ru as on insert to c do also insert into g values ('2026-06-01 12:00');
create table w(ts timestamptz); create function wf() returns trigger language plpgsql as 'begin raise notice $$fired$$; return new; end';
create trigger wt before insert on w for each row when (new.ts > '2026-06-01 00:00') execute function wf();
create table pt(ts timestamptz) partition by range (ts);
create table p1 partition of pt for values from ('2026-06-01 00:00') to ('2026-07-01 00:00'); create table p2 partition of pt default;
-- A type of one's own whose input function follows the settings.
create type mine; create function mine_in(cstring, oid, int4) returns mine language internal stable strict as 'timestamptz_in'; create function mine_out(mine) returns cstring language internal stable strict as 'timestamptz_out';
create type mine (input = mine_in, output = mine_out, like = timestamptz); create view own as select '2026-06-01 00:00'::mine x, '{2026-06-01 00:00}'::mine[] y;
-- What is checked, and what is said, when the literal is read isn't again.
set xmloption = content; create view doc as select 'no document'::xml x; create view q as select 'the'::tsquery x, ''::tsquery y;
insert into t(id) values (1);

set search_path = pg_catalog; set timezone = 'America/New_York'; set datestyle = 'SQL, MDY'; set intervalstyle = 'postgres'; set xmloption = document; set bytea_output = 'escape';
select pg_sleep(0.02);
insert into a367lit.t(id) values (2);
select ts, d, tz, i, im, p, count(*), count(distinct n) as ns, count(distinct td) as tds from a367lit.t group by 1, 2, 3, 4, 5, 6;
insert into a367lit.c values ('2026-06-01 00:30+09', '2026-04-03', '-1 day');
insert into a367lit.c values ('2026-05-31 23:30+09', '2026-04-03', '-1 day');
insert into a367lit.c values ('2026-06-01 00:30+09', '2026-04-02', '-1 day');
insert into a367lit.c values ('2026-06-01 00:30+09', '2026-04-03', '-1 day -2 hours');
insert into a367lit.g values ('2026-06-01 02:00+09') returning b;
select * from a367lit.g order by 1;
select * from a367lit.v;
select * from a367lit.bare order by 1;
select * from a367lit.steps;
\x on
select * from a367lit.many;
\x off
select * from a367lit.abbr;
select * from a367lit.comp;
insert into a367lit.ix values ('2026-06-01 08:00+09');
set enable_seqscan = off; set enable_bitmapscan = off; explain (costs off) select ts from a367lit.ix where ts > '2026-06-01 00:00+09'::timestamptz; select ts from a367lit.ix where ts > '2026-06-01 00:00+09'::timestamptz order by 1; reset enable_seqscan; reset enable_bitmapscan;
insert into a367lit.dt(y) values (1) returning x; select * from a367lit.domains;
select a367lit.f(), a367lit.b(), a367lit.s();
insert into a367lit.w values ('2026-06-01 00:30+09'), ('2026-05-31 23:30+09');
insert into a367lit.pt values ('2026-06-01 02:00+09'), ('2026-05-31 23:00+09') returning tableoid::regclass, ts;
select * from a367lit.own;
select * from a367lit.doc; select * from a367lit.q;

-- As it prints here.
select pg_get_viewdef('a367lit.many', true);
select viewname, definition from pg_views where schemaname = 'a367lit' and viewname <> 'many' order by 1;
select attname, pg_get_expr(adbin, adrelid) from pg_attrdef join pg_attribute on attrelid = adrelid and attnum = adnum where adrelid = 'a367lit.t'::regclass and attname not in ('n', 'td') order by adnum;
select pg_get_constraintdef(oid) from pg_constraint where conrelid = 'a367lit.c'::regclass order by conname;
select pg_get_indexdef('a367lit.ixp'::regclass), pg_get_function_arguments('a367lit.f'::regproc), pg_get_triggerdef(oid) from pg_trigger where tgname = 'wt';
select definition from pg_rules where rulename = 'ru'; select prosrc = '' as no_source, pg_get_functiondef(oid) from pg_proc where oid = 'a367lit.b'::regproc;
select pg_get_expr(relpartbound, oid) from pg_class where relname = 'p1' and relnamespace = 'a367lit'::regnamespace;

-- Made again here: read by these settings. What isn't keeps its value, also through a rename and a new column type.
create or replace view a367lit.v as select ts from a367lit.ix where ts > '2026-06-01 00:00'::timestamptz;
alter table a367lit.t alter ts set default '2026-06-01 00:00', alter d set default '03/04/2026';
alter table a367lit.c rename ts to stamp; alter table a367lit.c alter d type timestamp; alter table a367lit.t alter tz type timetz(0), alter p type timestamptz(3), alter i type interval(0);
alter type a367lit.co rename attribute d to e; alter table a367lit.named rename to renamed;
set timezone = 'UTC'; set datestyle = 'ISO, YMD'; set search_path = a367lit;
table v; insert into t(id) values (3) returning ts, d, tz, p, i;
select conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'c'::regclass order by 1; table comp;
set client_min_messages = warning; drop schema a367lit cascade;
