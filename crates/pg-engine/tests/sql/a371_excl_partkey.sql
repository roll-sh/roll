-- an exclusion constraint or a key WITHOUT OVERLAPS on a partitioned table compares the partition key's columns as the partition key does: by the same operator and collation
create extension btree_gist; create collation ci(provider=icu,locale='und-u-ks-level2',deterministic=false); create schema o;
create function o.lt(int,int) returns bool language sql immutable as 'select abs($1)<abs($2)'; create function o.le(int,int) returns bool language sql immutable as 'select abs($1)<=abs($2)'; create function o.eq(int,int) returns bool language sql immutable as 'select abs($1)=abs($2)'; create function o.ge(int,int) returns bool language sql immutable as 'select abs($1)>=abs($2)'; create function o.gt(int,int) returns bool language sql immutable as 'select abs($1)>abs($2)'; create function o.cmp(int,int) returns int language sql immutable as 'select btint4cmp(abs($1),abs($2))';
create operator o.< (leftarg=int,rightarg=int,function=o.lt); create operator o.<= (leftarg=int,rightarg=int,function=o.le); create operator o.= (leftarg=int,rightarg=int,function=o.eq,commutator=operator(o.=)); create operator o.>= (leftarg=int,rightarg=int,function=o.ge); create operator o.> (leftarg=int,rightarg=int,function=o.gt);
create operator class ab_ops for type int using btree as operator 1 o.<, operator 2 o.<=, operator 3 o.=, operator 4 o.>=, operator 5 o.>, function 1 o.cmp(int,int);
-- a made = isn't the partition key's, and pg_catalog's isn't a made key's
create table a(k int, n int) partition by list(k);
alter table a add exclude using btree(k ab_ops with operator(o.=));
alter table a add exclude using btree(k with =);
alter table a add exclude using gist(k with operator(pg_catalog.=), n with =);
alter table a add exclude using gist(k with <>);
alter table a add exclude using gist(n with =);
create table b(k int, n int) partition by range(k ab_ops);
alter table b add exclude using btree(k with =);
alter table b add exclude using btree(k ab_ops with operator(o.=));
create table h(k int, n int) partition by hash(k);
alter table h add exclude using gist(k with =, n with <>);
create table x(k int, n int) partition by list((k + 1));
alter table x add exclude using gist(k with =);
-- the collation
create table c(k text, v varchar(9), n int) partition by list(k);
alter table c add exclude using gist(k collate ci with =);
alter table c add exclude using btree(k collate ci with =, k with =);
alter table c add exclude using gist(n with =, k with =);
create table d(k text collate ci, v varchar(9), n int) partition by list(k);
alter table d add exclude using gist(k collate "C" with =);
alter table d add exclude using gist(k with =);
create table e(k text, v varchar(9)) partition by range(v);
alter table e add exclude using gist(v with =);
-- WITHOUT OVERLAPS
create table w(k int, r int4range, x text) partition by list(k);
alter table w add unique(x, r without overlaps);
alter table w add primary key(x, r without overlaps);
alter table w add primary key(k, r without overlaps);
create table wr(k int, r int4range) partition by range(r);
alter table wr add unique(k, r without overlaps);
create table wa(k int, r int4range, unique(k, r without overlaps)) partition by range(k ab_ops);
create table wx(k int, r int4range, primary key(k, r without overlaps)) partition by list((k + 0));
create table wc(x text collate ci, r int4range, unique(x, r without overlaps)) partition by list(x collate "C");
create table wh(k int, r int4range, primary key(k, r without overlaps)) partition by hash(k);
create table wh0 partition of wh for values with (modulus 2, remainder 0); create table wh1 partition of wh for values with (modulus 2, remainder 1);
insert into wh select g, '[1,5)' from generate_series(1, 20) g;
insert into wh values (7, '[4,6)');
-- one from a parent, on ATTACH or by LIKE
create table p(a int, k int, r int4range, primary key(a, r without overlaps)) partition by list(a);
create table p1 partition of p for values in (1) partition by list(k);
create table p2 partition of p for values in (2) partition by range(r);
create table p3 partition of p for values in (3) partition by hash(a);
create table p4(a int not null, k int, r int4range not null) partition by list(k);
alter table p attach partition p4 for values in (4);
create table l(like p including all) partition by list(k);
create table m(like p including all) partition by list(a);
create table q(a int, k int, exclude using btree(a with =, k ab_ops with operator(o.=))) partition by list(a);
create table q1 partition of q for values in (1) partition by list(k);
create table q2 partition of q for values in (2) partition by list(k ab_ops);
select conrelid::regclass, conname, contype, pg_get_constraintdef(oid) from pg_constraint where contype in ('p', 'u', 'x') and conrelid >= 16384 order by conrelid::regclass::text collate "C", conname collate "C";
