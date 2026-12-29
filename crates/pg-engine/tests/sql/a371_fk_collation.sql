-- a foreign key's columns must go together after ALTER COLUMN TYPE as when the key is made: one collation where one isn't deterministic
create collation fkc_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); create collation fkc_ci2 (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create table fkc_p(a text collate fkc_ci primary key, b text collate "C" unique); create table fkc_c(a text collate fkc_ci references fkc_p, b text collate "C" references fkc_p(b));
insert into fkc_p values ('a', 'x'); insert into fkc_c values ('A', 'x');
-- 1 child
alter table fkc_c alter a type text collate "C"; alter table fkc_c alter a type text collate fkc_ci2; alter table fkc_c alter a type varchar(9) collate fkc_ci; alter table fkc_c alter a type text;
-- 2 parent
alter table fkc_p alter a type text collate "C"; alter table fkc_p alter a type varchar(5) collate fkc_ci; alter table fkc_p alter a type text;
-- 3 deterministic
alter table fkc_c alter b type text collate "en-x-icu"; alter table fkc_p alter b type text collate "de-x-icu"; alter table fkc_p alter b type text collate fkc_ci; alter table fkc_c alter b type text collate fkc_ci;
-- 4 self and two columns
create table fkc_s(a text collate fkc_ci primary key, r text collate fkc_ci references fkc_s); alter table fkc_s alter r type text collate "C"; alter table fkc_s alter r type text collate "C", alter a type text collate "C"; alter table fkc_s alter r type text collate fkc_ci, alter a type text collate fkc_ci;
create table fkc_p2(x text collate fkc_ci, y int, primary key (x, y)); create table fkc_c2(x text collate fkc_ci, y int, constraint c2fk foreign key (y, x) references fkc_p2 (y, x)); alter table fkc_c2 alter x type text collate "C"; alter table fkc_c2 alter y type bigint; alter table fkc_p2 alter x type text collate fkc_ci2;
-- 5 partitioned
create table fkc_pp(k int, a text collate fkc_ci references fkc_p) partition by list (k); create table fkc_pp1 partition of fkc_pp for values in (1); alter table fkc_pp alter a type text collate "C"; alter table fkc_pp1 alter a type text collate "C";
-- 6 not enforced, not valid, add
create table fkc_n1(a text collate fkc_ci); alter table fkc_n1 add constraint nv foreign key (a) references fkc_p not valid; alter table fkc_n1 alter a type text collate "C"; create table fkc_n2(a text collate fkc_ci constraint ne references fkc_p not enforced); alter table fkc_n2 alter a type text collate "C"; create table fkc_n3(a text collate "C" references fkc_p); create domain fkc_dci as text collate fkc_ci; create table fkc_n4(a fkc_dci references fkc_p); alter table fkc_n4 alter a type text; alter table fkc_n4 alter a type text collate "C";
select conrelid::regclass, conname, convalidated, pg_get_constraintdef(oid) from pg_constraint where contype = 'f' and conrelid::regclass::text like 'fkc%' order by conrelid::regclass::text, conname; select attrelid::regclass, attname, attcollation::regcollation from pg_attribute where attrelid in ('fkc_p'::regclass, 'fkc_c'::regclass, 'fkc_s'::regclass, 'fkc_p2'::regclass, 'fkc_c2'::regclass, 'fkc_pp'::regclass, 'fkc_n1'::regclass, 'fkc_n2'::regclass, 'fkc_n4'::regclass) and attnum > 0 and attcollation <> 0 order by attrelid::regclass::text, attname;
drop table fkc_n4, fkc_n2, fkc_n1, fkc_pp, fkc_c2, fkc_p2, fkc_s, fkc_c, fkc_p; drop table if exists fkc_n3; drop domain fkc_dci; drop collation fkc_ci, fkc_ci2;
