-- An execution prepares a CHECK with its constant calls' values: what they decide, what fails with them, and where it says so.
create function k1(int) returns int language plpgsql immutable as 'begin raise notice ''k1(%)'', $1; return $1; end';
create function s1(text) returns text language plpgsql immutable strict as 'begin raise notice ''s1(%)'', $1; return nullif($1, ''none''); end';
create function inner1(int) returns boolean language sql immutable as 'select 10 / k1(0) > $1';
create function outer1(int) returns boolean language sql immutable as 'select $1 is null or inner1($1)';
create function bad(int) returns int language plpgsql immutable as 'begin raise ''bad %'', $1; end';
create function inner2(int) returns boolean language sql immutable as 'select $1 > bad(2)';
create function outer2(int) returns boolean language sql immutable as 'select $1 < 0 and inner2($1)';
create function twice(int, int) returns boolean language sql immutable as 'select $1 > $2 and $1 < $2 + 10';
-- What a value decides.
create table a(k int, check (k > 100 or k1(1) = 1));
insert into a values (1), (2);
create table b(k int, check (k > 0 and k1(1) = 2));
insert into b values (1);
create table c(k int, check (k > 0 and k1(1) = 1 and k < k1(5) + k1(2)));
insert into c values (1), (6);
insert into c values (7);
create table d(t text, check (t <> s1('none')), check (t <> s1(null)), check (upper(t) <> upper(s1('x'))));
insert into d values ('a'), ('b');
insert into d values ('X');
-- What fails with one does before the first row is checked, whether the row needs it or not.
create table e(k int, check (k is null or 1 / k1(0) = k));
insert into e values (null);
create table f(k int, check (outer1(k)));
insert into f values (null);
create table g(k int, check (outer2(k)));
insert into g values (1);
create table h(k int, check (k > 0 or k1(1) = 2 or s1('abc')::int = k));
insert into h values (1);
-- As an argument, and in CASE, COALESCE and IN.
create table i(k int, check (twice(k, k1(3))));
insert into i values (4), (5);
insert into i values (3);
create table j(k int, check (case when k1(1) = 1 then k > 0 else bad(1) = k end), check (coalesce(k1(4), bad(3)) > k), check (k in (k1(1), k1(2), 3)), check (k = any (array[k1(1), 2, 3])));
insert into j values (1), (3);
insert into j values (4);
create table l(k int, check (k1(k) > k1(0)));
insert into l values (1), (2);
-- A CHECK that has one beside those that don't, and two that fail.
create table m(k int, constraint z check (k > bad(1)), constraint y check (k > bad(2)), constraint a check (k > 0));
insert into m values (0);
-- What another session's, or this one's, change to the function gives is asked at each execution.
create table n(k int, check (k < k1(9)));
prepare n as insert into n values ($1);
execute n(8);
create or replace function k1(int) returns int language plpgsql immutable as 'begin raise notice ''now %'', $1 - 5; return $1 - 5; end';
execute n(8);
execute n(3);
update n set k = 4;
copy n from stdin;
1
2
\.
insert into n values (1) on conflict do nothing;
merge into n using (values (2)) v(x) on false when not matched then insert values (x);
create function loops() returns void language plpgsql as 'begin for i in 1..2 loop insert into n values (i); end loop; end';
select loops();
-- Where it failed, inside functions that call it and in what the bodies compute from it.
create function div(int, int) returns boolean language sql immutable as 'select 10 / $1 > $2';
create function conv(int) returns boolean language sql immutable as 'select s1(''abc'')::int > $1';
create function outer3(int) returns boolean language sql immutable as 'select conv($1) or div(k1(5) + 1, $1)';
create table o(k int, check (div(k1(5), k)));
insert into o values (1);
create table o2(k int, check (div(10 / k1(5), k)));
insert into o2 values (1);
create table o3(k int, check (outer3(k)));
insert into o3 values (1);
create function ins(text) returns void language plpgsql as 'begin execute ''insert into '' || $1 || '' values (1)''; end';
create function ins3() returns void language plpgsql as 'begin insert into o3 values (1); end';
select ins('o'), ins('f');
select ins('o3');
select ins3();
select ins3();
do 'begin insert into o3 values (1); exception when others then raise notice ''caught %'', sqlerrm; end';
-- An SQL function over constants is computed the same way, once.
create function told(int) returns int language plpgsql immutable as 'begin raise notice ''told %'', $1; return $1; end';
create function sq(int) returns int language sql immutable as 'select told($1) + 1';
create function big(int) returns boolean language sql immutable as 'select $1 < sq(2) * 2';
create table p1(k int, check (k < sq(2)), check (big(k)), check (sq(k) > 0 and sq(4) > 0));
insert into p1 values (1);
insert into p1 values (2);
insert into p1 values (8);
create function sqbad(int) returns int language sql immutable as 'select told($1) / 0';
create table p2(k int, check (k > 0 or k > sqbad(1)));
insert into p2 values (1);
