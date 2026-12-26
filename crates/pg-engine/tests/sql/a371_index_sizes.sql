-- The pages of GIN and GiST indexes, and the plans' costs that read them, after each kind of
-- write with a plan made in between: the models follow the commits (exec/sizing/amkeep.rs).
create table sz (id int primary key, title text, body text, j jsonb, a int[], p point, r int4range, n int) with (autovacuum_enabled = off, fillfactor = 70);
insert into sz select i, 'title ' || i % 50, 'w' || (i * 7919 % 5000) || ' x' || (i * 104729 % 3000) || ' y' || i % 97, jsonb_build_object('a', i % 500, 'b', i % 7), array[i % 500, i % 301], point(i % 50, i / 50), int4range(i % 500, i % 500 + 5), 0 from generate_series(1, 3000) i;
create index sz_t on sz using gin (to_tsvector('english', title || ' ' || body));
create index sz_j on sz using gin (j);
create index sz_a on sz using gin (a) with (fastupdate = off);
create index sz_p on sz using gist (p);
create index sz_r on sz using gist (r);
vacuum analyze sz;
create view szs as select c.relname, pg_relation_size(c.oid) / 8192 pages from pg_class c where relname like 'sz\__';
select * from szs order by 1;
explain select id from sz where to_tsvector('english', title || ' ' || body) @@ to_tsquery('english', 'w100');
explain select id from sz where j @> '{"a": 3}';
explain select id from sz where p <@ box '((1,1),(3,3))';
-- one row, then many
insert into sz select i, 'title', 'new word' || i, '{"a": 3}', '{3}', '(1,1)', '[1,3)', 0 from generate_series(3001, 3001) i;
select * from szs order by 1;
explain select id from sz where to_tsvector('english', title || ' ' || body) @@ to_tsquery('english', 'w100');
insert into sz select i, 'title ' || i % 50, 'w' || (i * 7919 % 5000) || ' x' || (i * 104729 % 3000) || ' y' || i % 97, jsonb_build_object('a', i % 500, 'b', i % 7), array[i % 500, i % 301], point(i % 50, i / 50), int4range(i % 500, i % 500 + 5), 0 from generate_series(3002, 3400) i;
select * from szs order by 1;
explain select id from sz where to_tsvector('english', title || ' ' || body) @@ to_tsquery('english', 'w100');
explain select id from sz where j @> '{"a": 3}';
explain select id from sz where p <@ box '((1,1),(3,3))';
-- a heap-only update adds nothing; one of an indexed column adds its row's keys to every index
update sz set n = n + 1 where id between 100 and 140;
select * from szs order by 1;
explain select id from sz where j @> '{"a": 3}';
update sz set j = j || '{"c": 1}' where id between 200 and 500;
select * from szs order by 1;
explain select id from sz where j @> '{"a": 3}';
-- deletions take nothing away
delete from sz where id between 1000 and 1500;
select * from szs order by 1;
explain select id from sz where j @> '{"a": 3}';
-- a transaction's own rows, and rolled back ones
begin;
insert into sz select i, 'title', 'mine' || i, jsonb_build_object('a', i), array[i], point(i % 50, 70), int4range(i, i + 2), 0 from generate_series(5001, 5300) i;
select count(*) from sz where j @> '{"a": 5100}';
select count(*) from sz where to_tsvector('english', title || ' ' || body) @@ to_tsquery('english', 'mine5100');
select count(*) from sz where p <@ box '((1,70),(3,70))';
rollback;
select count(*) from sz where j @> '{"a": 5100}';
-- what a search finds, whatever the models hold
select count(*) from sz where j @> '{"a": 3}';
select count(*) from sz where p <@ box '((1,1),(3,3))';
select count(*) from sz where r && int4range(3, 4);
select count(*) from sz where a @> '{3}';
update sz set p = point(2, 2) where id between 600 and 610;
select count(*), sum(id) from sz where p <@ box '((1,1),(3,3))';
delete from sz where id = 605;
select count(*), sum(id) from sz where p <@ box '((1,1),(3,3))';
vacuum sz;
select count(*), sum(id) from sz where p <@ box '((1,1),(3,3))';
select count(*) from sz where j @> '{"a": 3}';
