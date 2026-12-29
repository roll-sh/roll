-- A collation renamed or moved under the keys that name it, in the key or inside its expression, and the DROP they are in the way of.
set client_min_messages = warning;
create schema a57n_1; create schema a57n_2; create collation a57n_1.bc (provider = icu, locale = 'und-u-ks-level2', deterministic = false); 
create table a57n_k(c text) partition by list (((c || '')) collate a57n_1.bc); create table a57n_k1 partition of a57n_k for values in ('a'); insert into a57n_k values ('A');
create table a57n_d(d text) partition by list (replace(d, 'x' collate a57n_1.bc, '')); create table a57n_d1 partition of a57n_d for values in ('a'); insert into a57n_d values ('ax');
create table a57n_r(d text) partition by range (replace(d, 'x' collate a57n_1.bc, '')); create table a57n_r1 partition of a57n_r for values from ('a') to ('z'); create table a57n_h(d text) partition by hash ((d || '') collate a57n_1.bc); create table a57n_h1 partition of a57n_h for values with (modulus 1, remainder 0);
create index on a57n_d1 (replace(d, 'y' collate a57n_1.bc, '')); create table a57n_g(d text, e text generated always as (replace(d, 'x' collate a57n_1.bc, '')) stored, check (d <> 'BAD' collate a57n_1.bc));
-- renamed
alter collation a57n_1.bc rename to bd; insert into a57n_k values ('a'); insert into a57n_d values ('axX'); insert into a57n_r values ('bx'); insert into a57n_h values ('q'); insert into a57n_g values ('axX'); insert into a57n_g values ('bad'); drop collation a57n_1.bd;
-- moved
alter collation a57n_1.bd set schema a57n_2; insert into a57n_k values ('A'); insert into a57n_d values ('ax'); insert into a57n_r values ('bX'); insert into a57n_h values ('Q'); insert into a57n_g values ('ax'); drop collation a57n_2.bd;
drop table a57n_d, a57n_r, a57n_h, a57n_g;
-- k alone
drop collation a57n_2.bd; select * from a57n_k where (c || '') collate a57n_2.bd = 'a' order by c collate "C"; select pg_get_partkeydef('a57n_k'::regclass);
drop schema a57n_1, a57n_2 cascade; 
drop table if exists a57n_k;
