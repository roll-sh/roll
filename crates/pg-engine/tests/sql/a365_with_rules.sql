-- A statement in a WITH that writes a relation with rules beside one that writes the same relation: its rules are applied to it on their own.
SET client_min_messages = error; CREATE SCHEMA a365wr; SET search_path = a365wr;
create table b(id int, x text); create table lg(t text); create view vi as select * from b; create rule i as on insert to vi do instead insert into lg values ('i ' || new.id); create rule u as on update to vi do instead insert into lg values ('u ' || old.id); create rule d as on delete to vi do instead insert into lg values ('d ' || old.id); create view w as select * from vi; insert into b values (1, 'a'), (2, 'b');
create table t(id int, x text); create rule ti as on insert to t do also insert into lg values ('t ' || new.id); create view tv as select * from t;
begin; with q as (insert into vi values (8, 'x')) insert into vi values (9, 'y'); select * from lg; rollback;
begin; with q as (insert into vi values (8, 'x')) insert into vi select 9, 'y'; select * from lg; rollback;
begin; with q as (insert into w values (8, 'x')) insert into w values (9, 'y'); select * from lg; rollback;
begin; with q as (delete from vi where id = 1) update vi set x = 'z' where id = 2; select * from lg; rollback;
begin; with q as (update w set x = 'z' where id = 1) update w set x = 'z' where id = 2; select * from lg; rollback;
begin; with q as (update vi set x = 'z' where id = 1) insert into w values (9, 'y'); select * from lg; rollback;
begin; with q as (insert into t values (7)) insert into vi values (9, 'y'); select * from lg; rollback;
begin; with q as (insert into t values (7)) select 1; rollback;
begin; with q as (insert into t values (7) returning id) update vi set x = 'z' from q; rollback;
begin; with q as (insert into tv values (7)) delete from w; rollback;
begin; with q as (delete from w where id = 1), r as (delete from vi where id = 2) delete from w; select * from lg; rollback;
create table a(i int); create table c(i int); create view va as select * from a; create rule ra as on insert to va do instead (insert into c values (new.i)); create rule rb as on insert to c do instead with q as (insert into va values (new.i + 1) returning i) insert into a select i from q; insert into va values (1); create rule rc as on delete to va do instead with q as (delete from a returning i) insert into lg select 'gone ' || i from q; insert into a values (1), (2); delete from va; select * from a; select * from lg;
DROP SCHEMA a365wr CASCADE;
-- What comes back to itself through a rule's own action still is refused.
CREATE SCHEMA a365wq; SET search_path = a365wq;
create table a(i int); create table b(i int); create view va as select * from a; create view vb as select * from b;
create rule r1 as on insert to va do instead insert into vb values (new.i + 1); create rule r2 as on insert to vb do instead insert into va values (new.i + 1); insert into va values (1); with q as (insert into va values (1)) insert into vb values (2); with q as (insert into va values (1)) select 1; drop rule r2 on vb;
create rule r3 as on insert to vb do instead with q as (delete from va returning i) insert into a select i from q; create rule r4 as on delete to va do instead insert into va values (old.i); insert into a values (1); insert into va values (5); delete from va; with q as (delete from va) delete from va; select * from a;
DROP SCHEMA a365wq CASCADE;
-- What a WITH writes through a view with a rule for the statement beside it is written: that rule isn't its own.
CREATE SCHEMA a365wv; SET search_path = a365wv; CREATE TABLE b(id int, x text); INSERT INTO b VALUES (1,'a'),(2,'b'),(3,'c'); CREATE TABLE l(n serial, t text); CREATE VIEW v AS SELECT * FROM b; CREATE RULE i AS ON INSERT TO v DO INSTEAD INSERT INTO l(t) VALUES ('i' || new.id || new.x); CREATE VIEW vv AS SELECT * FROM v; CREATE VIEW c AS SELECT * FROM b; CREATE RULE i AS ON INSERT TO c DO INSTEAD WITH w AS (SELECT 1 k) UPDATE b SET x = b.x || new.x WHERE id = 2; CREATE VIEW u AS SELECT * FROM b; CREATE RULE r AS ON UPDATE TO u DO INSTEAD INSERT INTO l(t) VALUES ('u' || old.id || new.x); CREATE VIEW d AS SELECT * FROM b; CREATE RULE r AS ON DELETE TO d DO INSTEAD INSERT INTO l(t) VALUES ('d' || old.id);
BEGIN; WITH q AS (UPDATE v SET x = 'q') INSERT INTO v VALUES (9, 'n'); SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (DELETE FROM v WHERE id = 1) INSERT INTO v SELECT 9, 'n'; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (UPDATE v SET x = 'q' WHERE id = 1 RETURNING id, x) INSERT INTO v SELECT * FROM q; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (UPDATE v SET x = 'q' WHERE id = 1 RETURNING *) INSERT INTO vv SELECT * FROM q; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (UPDATE vv SET x = 'q' WHERE id = 1 RETURNING *) INSERT INTO v SELECT * FROM q; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (UPDATE c SET x = 'q' RETURNING id) INSERT INTO c SELECT id + 20, 'm' FROM q WHERE id = 1; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (UPDATE v SET x = 'q' WHERE id = 1), r AS (DELETE FROM v WHERE id = 2), s AS (INSERT INTO v VALUES (5, 's')) INSERT INTO v VALUES (6, 'z'), (7, 'y'); SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (INSERT INTO u VALUES (7,'q') RETURNING *) UPDATE u SET x = 'z' FROM q WHERE u.id = 1; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (UPDATE d SET x = 'q' WHERE id = 1) DELETE FROM d WHERE id = 1; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
PREPARE p AS WITH q AS (UPDATE v SET x = 'q' || x WHERE id = 1) INSERT INTO v VALUES (6, 'z'); EXECUTE p; EXECUTE p; DEALLOCATE p; DO $x$ BEGIN WITH q AS (UPDATE v SET x = 'q' || x WHERE id = 1) INSERT INTO v VALUES (6, 'z'); END $x$; SELECT id, x FROM b ORDER BY id; SELECT t FROM l ORDER BY n;
EXPLAIN (COSTS OFF) WITH q AS (UPDATE v SET x = 'q') INSERT INTO v VALUES (9, 'n');
-- A write in a WITH that its rule makes a SELECT is one: nothing reads it, so neither it nor what the action's own WITH writes is run.
CREATE VIEW s AS SELECT * FROM b; CREATE RULE u AS ON UPDATE TO s DO INSTEAD WITH w AS (UPDATE b SET x = 'rule' RETURNING id) SELECT id, 'x' AS x FROM w; CREATE RULE d AS ON DELETE TO s DO INSTEAD WITH w AS (DELETE FROM b RETURNING id) UPDATE b SET x = 'up' WHERE id = old.id; CREATE RULE i AS ON INSERT TO s DO INSTEAD SELECT new.id;
BEGIN; UPDATE s SET x = 'q'; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (UPDATE s SET x = 'q') SELECT 1; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (UPDATE s SET x = 'q') INSERT INTO b VALUES (9, 'n'); SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (UPDATE s SET x = 'q' RETURNING id) SELECT * FROM q; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (UPDATE s SET x = 'q'), r AS (UPDATE v SET x = 'r' WHERE id = 1) INSERT INTO s VALUES (9, 'n'); SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (DELETE FROM s WHERE id = 1) SELECT 1; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
BEGIN; WITH q AS (INSERT INTO s VALUES (9, 'n')) SELECT 1; SELECT id, x FROM b ORDER BY id, x; SELECT t FROM l ORDER BY n; ROLLBACK;
EXPLAIN (COSTS OFF) WITH q AS (UPDATE s SET x = 'q') SELECT 1; EXPLAIN (COSTS OFF) WITH q AS (DELETE FROM s) SELECT 1;
SET client_min_messages = error; DROP SCHEMA a365wv CASCADE;
