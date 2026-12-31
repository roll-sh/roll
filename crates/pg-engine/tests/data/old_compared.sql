-- tests/data/old_compared5.tar.gz and old_compared6.tar.gz: made by the builds of b30449cf09 (index key format 5) and fd11ebc021 (6), which compared under another collation: what a merged SQL function gives, a UNION in a UNION, and, format 5, a simple CASE. (`old_defs.rs`)
create collation ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create function cc(text) returns text immutable language sql as 'select $1 collate "C"';
create function kinds(text) returns bigint immutable language sql as 'select count(*) from (select ''x'' collate "C" k union (select unnest(array[$1, upper($1)]) collate public.ci union select unnest(array[$1, ''q'']) collate public.ci)) z';
create table merged(v text collate ci, constraint k check (not (cc(v) = 'A')), constraint fine check (cc(v) <> 'z')); insert into merged values ('a');
create table merged_gen(v text collate ci, g boolean generated always as (cc(v) = 'A') stored, constraint k check (not g)); insert into merged_gen values ('a');
create table merged_key(v text collate ci) partition by list ((cc(v) = 'A')); create table merged_key_f partition of merged_key for values in (false); create table merged_key_t partition of merged_key for values in (true); insert into merged_key values ('a'), ('b');
create domain dmerged as text constraint k check (not (cc(value collate ci) = 'A')); create table merged_dom(v dmerged); insert into merged_dom values ('a');
create table unions(v text, g bigint generated always as (kinds(v)) stored, constraint k check (g = kinds(v))); insert into unions values ('a');
create table cased(v text, constraint k check ((case v collate ci when 'a' then 1 else 2 end) = 2)); insert into cased values ('A');
create table cased_gen(v text collate ci, g int generated always as (case v when 'a' then 1 else 2 end) stored, constraint k check (g = 2)); insert into cased_gen values ('A');
create domain pos as int constraint fine_pos check (value > 0); create domain mail as text constraint fine_mail check (value ~ '^[^@]+@[^@]+$'); create domain few as pos constraint fine_few check (value < 100); create type pair as (p pos, m mail); create type span as range (subtype = pos);
create table held(p pos[], m mail[], f few[], c pair, cs pair[], r span); insert into held values ('{1,2}', '{a@b}', '{3}', row(1, 'a@b'), array[row(2, 'c@d')::pair], '[1,9)'); create table never(m mail[]);
create domain dheld as text constraint k check (not (cc(value collate ci) = 'A')); create type wraps as (a int, h dheld); create table held_broken(v wraps[]); insert into held_broken values (array[row(1, 'b')::wraps, row(2, 'a')::wraps]);
