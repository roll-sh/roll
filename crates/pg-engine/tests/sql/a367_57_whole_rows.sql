-- A definition over a whole row (t.*, new.*, old.*) goes on reading every column it read, whatever they are called later.
create schema a57w; set search_path = a57w, public; create role a57w_reader; grant usage on schema a57w to a57w_reader;
create type ct as (u int, w text); create table lg(r text); create function say() returns trigger language plpgsql as 'begin insert into lg values (tg_name || '' '' || new::text); return new; end'; create function flat(ct) returns text language sql immutable as 'select $1::text';
create table t(u int, w text, constraint c check (flat(row(t.*)::ct) <> '(1,no)'));
create table p(u int, w text); insert into p values (1, 'mine'), (2, 'other'); alter table p enable row level security; grant select, insert on p to a57w_reader; create policy only_mine on p using (row(p.*)::ct = row(p.u, 'mine')::ct) with check (row(p.*)::ct = row(p.u, 'mine')::ct);
create table k(u int, w text); create unique index k_i on k ((flat(row(k.*)::ct))) where flat(row(k.*)::ct) <> '(0,x)'; create statistics k_s on (flat(row(k.*)::ct)), u from k;
create table tr(u int, w text); create trigger differs after update on tr for each row when (row(old.*) is distinct from row(new.*)) execute function say(); insert into tr values (1, 'a');
create table ru(u int, w text); create rule keeps as on insert to ru do also insert into lg values ('rule ' || row(new.*)::text); create rule cond as on update to ru where row(old.*)::ct is distinct from row(new.*)::ct do also insert into lg values ('changed ' || row(old.*)::text || row(new.*)::text);
create table base(id int, c ct); create view v as select (c).* from base; create rule vi as on insert to v do instead insert into base values (1, row(new.*)::ct); create rule vu as on update to v do instead update base set c = row(new.*)::ct where (c).u = old.u;
create table pt(u int, w text) partition by list ((flat(row(pt.*)::ct))); create table pt1 partition of pt for values in ('(1,a)', '(1,b)'); create table pt2 partition of pt default;
create table par(u int, w text, constraint pc check (flat(row(par.*)::ct) <> '(9,no)') no inherit); create table chi(extra int) inherits (par);
create table ty of ct (constraint tc check (flat(row(ty.*)::ct) <> '(3,no)'));
alter table t rename w to ww; alter table p rename w to ww; alter table k rename w to ww; alter table tr rename w to ww; alter table ru rename w to ww; alter view v rename w to ww; alter table par rename w to ww; alter table pt rename w to ww;
insert into t values (1, 'yes'), (2, 'no') returning *;
insert into t values (1, 'no');
set role a57w_reader; select * from p;
insert into p values (3, 'mine');
insert into p values (4, 'other');
reset role; insert into k values (1, 'a'), (1, 'b');
insert into k values (1, 'a');
insert into k values (0, 'x'), (0, 'x'); analyze k;
update tr set ww = 'b'; update tr set ww = 'b';
insert into ru values (1, 'r'); update ru set ww = 's'; update ru set ww = 's';
insert into v values (5, 'five'); update v set ww = 'cinq'; select * from v; select * from lg order by 1;
insert into pt values (1, 'b'), (2, 'b'); select tableoid::regclass, * from pt order by u;
insert into par values (9, 'yes'); insert into chi values (9, 'yes', 0);
insert into par values (9, 'no');
alter type ct rename attribute w to ww cascade; insert into ty values (3, 'yes');
insert into ty values (3, 'no');
-- As they are shown.
select conrelid::regclass, pg_get_constraintdef(oid) from pg_constraint where connamespace = 'a57w'::regnamespace and contype = 'c' order by 1, 2;
select pg_get_indexdef('k_i'::regclass), pg_get_statisticsobjdef_expressions(oid) from pg_statistic_ext where stxname = 'k_s'; select pg_get_expr(polqual, polrelid) from pg_policy where polrelid = 'p'::regclass; select pg_get_triggerdef(oid) from pg_trigger where tgname = 'differs'; select pg_get_ruledef(oid) from pg_rewrite where rulename in ('vi', 'vu') order by rulename; select pg_get_partkeydef('pt'::regclass);
-- Two columns that change names; one that goes, and another with its name.
alter table t rename u to x; alter table t rename ww to u; alter table t rename x to ww; insert into t values (7, 'seven') returning *;
alter table tr add extra int; alter table tr rename extra to more; update tr set more = 1; update tr set u = 2; select * from lg where r like 'differs%' order by 1;
create table dr(u int, w text, z int); create policy dp on dr using (u > 0); alter table dr enable row level security; insert into dr values (1, 'a', 1), (-1, 'b', 2); grant select on dr to a57w_reader; alter table dr drop w; alter table dr add w int; alter table dr rename w to z2; set role a57w_reader; select * from dr; reset role;
set client_min_messages = warning; drop schema a57w cascade; drop role a57w_reader;
