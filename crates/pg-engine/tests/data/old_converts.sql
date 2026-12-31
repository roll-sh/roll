-- tests/data/old_converts.tar.gz: made by the build of b30449cf09 (catalog format 6), which took a constant that is converted by a setting for immutable: no restore makes these tables. (`old_defs.rs`)
create table conv_stored(a int, v text generated always as (('2024-01-06'::date)::text || a) stored); insert into conv_stored values (1);
create table conv_virtual(a int, v text generated always as (('2024-01-06'::date)::text || a) virtual); insert into conv_virtual values (1);
create table conv_key(a text) partition by list ((('2024-01-06'::date)::text || a)); create table conv_key1 partition of conv_key default; insert into conv_key values ('x');
create table conv_index(a text); create index conv_ix on conv_index ((('2024-01-06'::date)::text || a)); create index conv_pred on conv_index (a) where a <> ('2024-01-06'::date)::text; create index conv_ok on conv_index ((a || '2024-01-06')); insert into conv_index values ('x');
create table conv_fine(a int check (a::text <> ('2024-01-06'::date)::text), d text default ('2024-01-06'::date)::text, v date generated always as ('2024-01-06'::date + a) stored); insert into conv_fine(a) values (1);
