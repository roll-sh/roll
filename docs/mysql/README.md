# roll mysql

Serverless MySQL: an engine of roll's own in Rust that speaks MySQL 8.4's protocol and SQL. A database
is made in a moment, costs what it stores while nobody uses it, and can go back to any moment of its
last days.

It isn't on roll.sh yet: it waits for a security review of its own. A rolld of your own runs it when
`ROLL_PRODUCTS` names `mysql`: no other setting starts it.

```sh
roll mysql create shop            # prints DATABASE_URL
mysql "$DATABASE_URL"             # any MySQL client
roll mysql query shop "SELECT COUNT(*) FROM users" --read-only
roll mysql branch shop try-it     # a copy, now or --at 2h; nothing is copied
roll mysql restore shop --at 15m  # back to what it held then; undelete brings today's back
```

- **Connecting**: any MySQL client or driver, over TLS. [http-api.md](http-api.md) has the examples
  and the whole contract.
- **Agents**: roll's MCP server has it all as `mysql_…` tools (docs/mcp.md).
- **roll apps and roll secrets**: a link gives a service a `DATABASE_URL` with a user of its own,
  which goes with the link.

## How it's put together

[docs/databases/README.md](../databases/README.md) is the design it shares with roll sqlite. Its own
crates:

| Crate | What it does |
| --- | --- |
| `kv-store` | an MVCC store on object storage, with InnoDB's locks |
| `mysql-parser`, `mysql-types` | MySQL's SQL and its values |
| `mysql-engine` | catalog, planner and executor |
| `mysql-proto`, `mysql-server` | the protocol, connections, and sessions asleep |
| `mysql-control` | the catalog, users, `/v1/mysql` |
| `tenant-control` | what it shares with roll sqlite: the trash, branches, restore, usage, leases |

What `mysql-control` decides:

- **Users live in roll's catalog, not in the database**, so that a wrong password is refused without
  waking it. Those made with `CREATE USER` are in the
  same table, with what checks their password and nothing else; what they may do is in the database
  ([mysql-users.md](../databases/mysql-users.md)).
- **Passwords are roll's own**, 170 random bits. Only `SHA256(SHA256(password))` is kept, what
  `caching_sha2_password` checks a login with, so a lost one is replaced, never read.
- **A login that finds the catalog or the database out of reach** gets 1105 with SQLSTATE 08S01 and "try again". Connector/J
  goes on to its next server then (with HY000 its `loadbalance` gave the error to the application in 13 to 18 of 30 connections);
  mysql2, Go's driver and HikariCP do the same with either. A session that can't wake gets HY000 and keeps its connection.
  HikariCP throws that away all the same, as after any 1105, and Go's driver closes one after any class 08 since its version 1.11.0. If
  all of several servers say 08S01, Connector/J goes round for about 30 s before the application hears of it (`retriesAllDown`).
- A branch starts with a user and password of its own and none of its parent's; a restore keeps
  today's users.
- **Error 1030** ("Got error 168 … from storage engine") may end one query on a branch that keeps no history and whose
  parent was deleted more than a day ago: what the branch no longer needs of its parent is deleted at once, and a query
  that ran at that moment was still reading it. Ask again. Nothing that is stored is touched. (roll's own log says
  "the object … is gone".)
- Ids, the trash, restoring and usage are as [roll sqlite's](../sqlite/README.md#how-its-put-together).

- **In a cluster** any node greets a client and checks its password; the connection then goes on at the
  database's owner, the holder of the lease `mysql:db:<id>`. When a database moves, its connections
  follow at their next command, and the client sees one connection.
  - The old node asks nothing for them then: whether the user is still there, and who pays, is the new owner's to look up. One that
    waits for such an answer when the database leaves goes after it at once.
  - A move takes milliseconds when nobody is in the middle of something. Otherwise it waits up to 10 seconds for
    statements and transactions, then ends them.
    - **The database's other clients don't wait for all of that.** New commands wait for the first second. If something is
      still going on then, everybody works on where the database is, new logins too, until 8 seconds are over. From then on new
      commands wait again, for the 2 seconds that are left. So nobody waits much longer than 3 seconds for somebody else's
      transaction. (`mysql_server::Config`, `grace`, of which all of these are parts.)
    - **When a node hands everything over, its databases leave in turns:** eight at a time, and beside them, one after the other, those with
      more than 1 MB that isn't in tables yet and those nobody is connected to. The others go on where they are until it's their turn,
      for 4 of the 10 seconds at most; then they leave too. One that a transaction holds up gives its turn to the next.
    - Once what was in the way in the first second is over, the move is tried again, for a quarter of a second. It succeeds if
      nobody else has a transaction open.
    - What was in the way from the beginning is ended first, and whoever waited for its locks has another second.
    - A client that is silent inside a transaction for 3 seconds of a move loses its connection and the transaction
      (`idle_grace`).
    - **Error 1053 then means: look before you send it again.** "The database moved to another server. A change that wasn't
      acknowledged may be stored or not": the statement was ended while its change was on its way to storage, so it may be there.
      It happens when a move doesn't get through at first, because somebody is in the middle of something, and a statement still
      runs when the 10 seconds are over. New commands begin until 8 of them have passed, so one that begins late and takes more
      than 2 seconds can be hit; small ones take milliseconds. The connection ends with this error, and a new one gets to the
      database at its new place.
  - A command goes to one node or none: the old one lets go of it only once the new one has said it takes it,
    and the new one begins only when told so. If that breaks off in between, the client's connection ends.
  - A node that stops lets connections that only pass through it end like its own: a statement has the same
    10 seconds, and a client that still reads its answer has them too. They end with that node also when the database is on another one
    by then: their way goes through the old one.
  - That meets clients that came by a node that stays, too. After a move a connection follows its database only at its next command,
    and by way of the old node. So when the old node stops, such a connection ends with it: an idle one between two commands, within
    2 seconds of the last database's leaving, and one that is in use like those that pass through. Nothing that was stored is left
    without its answer by that. The client connects again and is served by the next owner. (Drivers' pools do that by themselves,
    if they look at a connection before they use it, or try once more.)
  - Who waits for a database of a node that stops is answered by its next owner, through the old node. Its connection ends once its
    client has been silent for 3 seconds, or after three tenths of the 10 seconds at the next pause between two commands (of 50 ms
    at first, then of 10). After half of them nothing new is passed on: a client that never pauses loses its connection with a
    command that wasn't run, and one that was passed on before has the other 5 seconds for its answer. A transaction that is still
    open then is undone, and its client's next command gets an error.
    Behind the edge too: rolld lets MySQL's clients go like that, beside the queues' clients, and only then the edge closes what is
    left (`Databases::close_clients`). There it is 5 seconds instead of 10 if giving the node's databases away took long.
    So two kinds of commands may lose their answer when a node stops, and their clients have to look whether something was stored:
    one that takes longer than the half that is left then, and one with a long answer that pauses for more than 50 ms on its way,
    such as a large `SELECT`.
  - **A deploy waits up to some 11 seconds for MySQL's clients.** Measured on 2026-12-27 with two nodes on one machine and MySQL's
    own client, busy, idle and in a transaction: the process that hands over ends after 9.4 to 11.5 s where it has the databases,
    after 7.1 to 7.5 s where connections only pass through it, and after 0.2 s with no client. Every answered commit was
    there. The databases themselves had moved at once, and a busy client waited 0.2 to 1.6 s at most for an answer meanwhile.
    With a transaction open on every database the two come one after the other: first the databases move, for which it waits 10
    seconds, then the clients that followed theirs through the old node are at rest. On the fleet test's stack a node's swap took
    1.9 to 17.5 s then (2026-12-30, six of them), and a client waited 2.1 to 2.6 s for its database's move.
  - When a node dies, its clients' connections end, and the database is served elsewhere once the lease has
    run out. If it only stands still, or its network is cut, those who wait for its answer hear of it about then
    (a `LOOK` every 2 seconds at the list of members, only while an answer is awaited). A commit nobody answered may be stored or not, as with any lost connection.
  - Storage decides which commits count; the lease decides who may answer. A node whose lease has run out
    says nothing more, not even what it has just read.
- Behind the edge MySQL's port is 3306 (`ROLL_EDGE_MYSQL`), and only TLS is let in. rolld's own port
  (`ROLL_MYSQL`, 53306) has none. `ROLL_MYSQL_CACHE_MB` is how much of a node's disk it may use.

- **`KILL` and the process list** (`SHOW PROCESSLIST`) cover the database's connections at the node that
  serves it, which is all that are in use. One that fell asleep on another node before the database moved
  isn't listed until its next command brings it over.
- **A database whose connections all sleep has no lease**, and wakes on whichever node its next command
  comes to. So a new password, or a deleted user, ends the connections in use at once, and one that sleeps
  at its next command.
- **A client that closes its connection** while its statement runs ends that, as KILL would: it is rolled back, and what was
  committed before stays. MySQL goes on computing for it, with its locks, until somebody uses KILL. Here the statement's own
  task listens beside it; in a long function call it can't, so then the statement asks the kernel every 20 ms whether the
  other end has closed (`Link::has_closed`), for a client of another node on the connection between the two. It ends at the
  next piece of work, usually within a second. A client that is silent or slow, or has sent its next commands already, isn't
  taken for one that left. One that closes only its sending half is: MySQL would still send it the answer. So a statement right before that may find itself not run at all, if it had to wait for its database. The end of one
  that has sent more ahead than the sockets take waits behind that, and isn't noticed before the statement is over (a reset
  is). With Linux's own settings 96 KB ahead hid nobody's end and 128 KB did (x86-64 and arm64, both ends on one machine).
  (A driver whose own timeout keeps the connection, as mysql2's pool does, hasn't left either: its statement goes on, here
  as there. `max_execution_time` ends a SELECT for good.)
- **A client that vanished** without closing its connection is noticed within about two and a half minutes, and its locks are
  let go. While nothing is on its way to it, TCP keepalive finds that out (after 60 quiet seconds). With an answer on
  its way keepalive is silent, and TCP goes on trying for a quarter of an hour; so a session that holds something (a
  transaction, a lock) looks at what TCP knows, from 10 seconds after its last command and then about once a second: something unacknowledged, and nothing heard for
  over two and a half minutes (`mysql_server::Link`; a client that is there may be silent for 121 seconds). Who only reads slowly answers TCP, and isn't cut. A session that holds
  nothing isn't looked at.
- **When a node dies that only passed connections on**, the owner ends them too: it looks at the list of members every
  2 seconds, once for each node that clients came by. A node that says nothing more is gone from the list after 5
  seconds, and its connections 5 to 7 seconds later, so its clients, back by another node, don't wait long for their
  own old locks. (One whose process dies closes its connections, and they end at once.) And the node that passes a connection on looks after the client, since the owner can't see it.
- **Going to sleep**: a session with nothing open is put away 10 seconds after its last command, and a
  database is let go 5 seconds after its last session was (`mysql_server::Config`, `sleep_after` and
  `unload_after`). There is no process of its own. Usage is written once a minute: a node that crashes
  takes up to a minute of it along, which nobody is billed for.

## Views and stored programs

Views, triggers, procedures and functions are made and run as MySQL does it, and are kept as text beside the
settings they were made with (`sql_mode`, character sets, their own database). They run with those, whoever
uses them.

- **A view** whose rows are its tables' rows becomes part of the query: an index serves a condition on it, and
  rows are changed through it, `WITH CHECK OPTION` checked on each. Any other view is a query of its own.
- **Triggers and functions** are part of the statement that runs them, and can't end its transaction. A
  procedure's statements are the session's own.
- `KILL QUERY` ends a program between any two steps, and no handler catches that. At most 300 programs run
  inside each other.
- **What a user may do doesn't change inside a program**: `SQL SECURITY DEFINER` only decides `CURRENT_USER()`.
  A user who only reads writes nothing through one, and can't `CALL`.

What differs from MySQL:

- **Events are kept and shown, and never run.** `CREATE EVENT` needs `DISABLE`: a schedule would have to wake a
  sleeping database, so an enabled one is an error that says so.
- `?` for an OUT parameter is an error in a prepared
  `CALL`; use `@variables`.

In a release build on the machine below, a trigger that sets a column adds about 10 µs to a row, a function call
takes 17 µs, and a turn of a `WHILE` loop with one `SET` 17 µs.

What is old in a program's body (`FOUND_ROWS()`, `@x := 1`, `BINARY x`, `utf8`) is warned of when it is made, not when it
runs. MySQL's also warns at a connection's first `CALL` when a character set is old, because it reads the text again.

## Moving a database in and out

A dump loads as it is, with the `mysql` client; nothing in it has to be edited:

```sh
mysqldump --single-transaction --routines --events --triggers --databases shop > shop.sql   # where it is now
mysql "$DATABASE_URL" < shop.sql                                                             # here
```

`mysqldump` of 5.7, 8.0 and 8.4, MariaDB's `mariadb-dump`, phpMyAdmin's export and mydumper's files are loaded by
`crates/mysql-engine/tests/dumps.rs`, and what is there then is compared with the real MySQL 8.4.13 after the same
dump. What becomes of the statements in it that aren't about a table's rows:

| In a dump | Here |
| --- | --- |
| `SET sql_log_bin`, `gtid_purged`, `gtid_next` | there is no binary log: they keep their own values |
| `CREATE FUNCTION` without `DETERMINISTIC`, `NO SQL` or `READS SQL DATA` | taken. MySQL refuses it (error 1418) while it writes a binary log, unless `log_bin_trust_function_creators` is on; here is no log that it could spoil |
| `SET terminology_use_previous`, `SET GLOBAL local_infile` | keep their own values |
| `SET unique_checks = 0` | set, and a duplicate is an error all the same |
| `SET NAMES`, `sql_mode`, `time_zone`, `foreign_key_checks`, `autocommit` and what else dumps save and set back | work as MySQL's |
| `ALTER TABLE … DISABLE KEYS` and `ENABLE KEYS`, also inside `/*!40000 … */` | nothing: indexes are written with the rows |
| `LOCK TABLES`, `UNLOCK TABLES`, `LOCK INSTANCE FOR BACKUP`, `FLUSH TABLES` | work: others wait |
| `ENGINE=` InnoDB, MyISAM, MEMORY, HEAP or Aria | every table is the one kind there is, and says InnoDB; another name is error 1286 |
| `ROW_FORMAT`, `KEY_BLOCK_SIZE`, `MAX_ROWS`, `MIN_ROWS`, `AVG_ROW_LENGTH`, `CHECKSUM`, `DELAY_KEY_WRITE`, `PACK_KEYS`, `STATS_PERSISTENT`, `STATS_AUTO_RECALC` | kept and shown again, and change nothing |
| `ENCRYPTION=`, `STATS_SAMPLE_PAGES=` | taken and forgotten |
| `TABLESPACE`, `DATA DIRECTORY`, `CONNECTION`, spatial types and indexes | an error that says so: the table would be another one |

- **`DEFINER=…`** is kept as it is written, with a warning when there is no such user. What runs with a definer's
  rights (views, triggers, routines, unless they say `SQL SECURITY INVOKER`) is error 1449 until that user exists:
  `CREATE USER 'app'@'%'`, with the rights it had, before or after the load.
- **An enabled event** of a dump is kept as `DISABLED`, with a warning: see above.
- **MariaDB's own**: its `uca1400` collations become MySQL's `0900` ones, and the values it writes for generated
  columns are compared with what is computed. Its first line, about a sandbox mode, is for its own client: other
  `mysql` clients may stop at it, so leave it out (`tail -n +2`).

**A long `INSERT … VALUES`** of literals, as dumps have them, is checked whole and then goes in about 32 KB of text at a
time, as one statement: a megabyte of `(1,0,0,1,…)` takes a few megabytes of memory. With anything else among its
values, `1 + 1` or `NOW()`, all of its rows are in memory at once, some hundred bytes for each value.

**One large value** is in memory more than once on its way in: in the command, of which the statement's literal is a part,
and as the value it becomes. It isn't copied again to be in its row: from 8 MB on the row goes to the node's disk from there,
and its commit takes one packed value at a time to object storage. To change a row takes it as it was and as it is, so one
of more than about 40 MB can be put in and not be changed any more. With 96 MB for a database a value can have 40 MB, as a string or as a prepared statement's parameter; as hex
(`--hex-blob`), which takes twice the text, 20 MB. A larger one is error 1041.
Large rows take turns, also those of several databases: 40 databases that each changed two rows of 30 MB at the same moment were
through after 3 to 7 s on four processors. With a quarter of one processor many were refused (1041, the node is busy): 26 and 27 of
the 40 with `ALTER … ALGORITHM=COPY` and 32 with an `UPDATE` in a transaction, after 10 s or a little more, and 19 with an `UPDATE` by
itself, after 30. (GitHub's machines, 30 December 2026.)

**A dump with one row in each `INSERT`** (`--skip-extended-insert`) waits for object storage after every row, 50 ms or
more. Load it in one transaction for each table: `(echo "SET autocommit = 0;"; cat dump.sql; echo "COMMIT;") | mysql …`.
A dump of 3,100 rows took 2 s that way, and 143 s as it was (object storage in memory).

**A file of rows** (CSV, `mysqldump --tab`, `mysqlimport --local`) goes in with `LOAD DATA LOCAL INFILE`, in one
transaction: `mysql --local-infile=1`, or the driver's own switch for it. As in MySQL, LOCAL takes a value that
doesn't fit or a duplicate with a warning, as `INSERT IGNORE` does; read `SHOW WARNINGS`. There are no files on the
server: `LOAD DATA` without LOCAL and `SELECT … INTO OUTFILE` are errors.

**When the connection drops**, the client says at which line (`ERROR 2013 … at line 188`). Every statement before
that line is there; the one on it is there whole or not at all. Loading the same file again from its start is always
right, because a dump drops each table before it makes it.

The other way, `mysqldump`, `mariadb-dump` and `mydumper` dump from here as from any server, and
`crates/mysql-engine/tests/dumps/out.sh` loads what they made into the real MySQL and asks both the same questions.

## Partitions

`PARTITION BY` RANGE, LIST, HASH, KEY and their COLUMNS and LINEAR forms, partitions within partitions, and ALTER
TABLE's changes of them work as MySQL's. A partition is the first part of every key of its table, so that:

- a query reads only the partitions its conditions leave, in the table and in every index;
- `DROP`, `TRUNCATE PARTITION` and dropping a table cost the same whatever is in them; `ADD` and `COALESCE PARTITION`
  of a HASH or KEY table write all of its rows again, as does `REORGANIZE` those of its partitions, and `EXCHANGE
  PARTITION` those of both sides;
- a partitioned table has no foreign keys and no FULLTEXT index, as in MySQL.

KEY has a hash of its own: which partition a row is in may be another than in MySQL. Answers
don't depend on it, but `SELECT … PARTITION (p0)` of a KEY table does.

## Better on purpose

Where MySQL's answer is a limit of how it is built, and nobody can rely on it:

- `MATCH … AGAINST` finds the rows a transaction itself wrote. MySQL finds them after `COMMIT`.
- A temporary table can be named twice in a query. MySQL answers 1137, "Can't reopen table".
- An index of an expression changes no answer. With one, MySQL finds other rows for `DATE(created_at) = …` in a
  session of another time zone than the writer's (`created_at` a TIMESTAMP), and misses rows of a `LEFT JOIN`. Here
  such an index serves comparisons and `ORDER BY` of the expression as it is written, and isn't used where the kept
  value could be another one: an expression of a TIMESTAMP, with `/` or with `WEEK(d)`, and tables on the side of an
  outer join that may be missing. It can be made all the same; a DATETIME column, or a generated column that the query
  names, is the way to have those served.
- A generated column, virtual or stored, is worked out when its row is written, with the settings of the session that writes it (`sql_mode`,
  `div_precision_increment`, `lc_time_names`, the time zone), and kept with the row. So its index always has what the table has. MySQL works a virtual one out
  again for each reader, and its index can keep entries that are no row's any more. (An `UPDATE` of any column works all of them out anew here.)
- `REORGANIZE PARTITION` of a LIST table that leaves out a value some row has is an error. MySQL drops those rows and
  says nothing.
- `UPDATE … ORDER BY` and `DELETE … ORDER BY` go through all their rows, also when a trigger deletes some of them
  through a foreign key's cascade. MySQL stops at the first row that is gone, leaves the later ones as they were and
  says nothing. An `UPDATE` whose own row goes that way is error 1452; MySQL writes it all the same, without its parent.
- `DELETE c, p FROM c JOIN p …` deletes every row that the join finds. Where `c` refers to `p` with `ON DELETE SET NULL`,
  MySQL deletes the first child and its parent, the cascade sets the other children's reference to NULL, and they stay
  in the table: of three children of one parent two are left, and it says 2 rows. Here it's 4, and none is left.
- `FIND_IN_SET('á', 'a')` is 1 where the collation says that the two are equal. MySQL answers 0 when the word has more
  bytes than the whole list, and 1 for the same word in `'a,b'`.
- `NULLIF(f(), x)` calls `f` once. MySQL calls it a second time for the answer when the two differ, so that the answer
  can be `x` after all.
- An index of a column's first characters (`KEY (name(5))`) changes no answer. With one, MySQL misses rows where the whole
  texts compare otherwise than what the index has of them: 'Straße' for `name = 'Strasse'`, and in a collation with
  accents 'az' for `name > 'áb'`. (A unique one is as in MySQL for `=`, and serves no range in Unicode's collations.)

## What the keys of a GROUP BY decide

With `ONLY_FULL_GROUP_BY`, as by default, a query may name a column that isn't in its GROUP BY where the keys decide it
(`bind/depends.rs`): by a unique key of columns that aren't NULL, and by columns that are equal to each other or to a constant,
in WHERE or in the condition of a join, also through views, derived tables and common tables. `SELECT o.id, c.name, SUM(o.total) FROM
ord o JOIN cust c ON c.id = o.cust_id GROUP BY o.id` is one. What is refused in MySQL is refused here, with 1055, 1140 or 3065, but for
a few that are right whatever the tables hold: `i + 1 + 1` with `GROUP BY i + 1` is made of the key alone. Asked by IN, ANY, ALL or EXISTS,
a GROUP BY without an aggregate, HAVING, ROLLUP or window function is left out, as there: all rows' values count.

MySQL answers any row's value for these, and here they are refused:

- a text that is compared with a number or a date, or in another collation than its own: `WHERE s = 5` is true of '5' and '05'. (A number
  column beside a text, `id = '5'`, is as good as `id = 5`.)
- what a function other than UPPER and LOWER makes of a text in a view or a derived table: `h` with `GROUP BY s`, where `h` is `HEX(s)`.
  In the same query `SELECT HEX(s) … GROUP BY s` is answered, as there;
- a derived table's `RAND()` or window function beside a GROUP BY that doesn't decide it;
- what a LATERAL derived table or a JSON_TABLE finds, or a query inside it, where that hangs on the row beside it: an aggregate, a subquery
  in its list, whether it finds anything.

These are answered there with the one value there is, and refused here:

- `j BETWEEN 1 AND 1`, and `s = DATABASE()` or `s = VERSION()`, as conditions that make a column a constant;
- a nullable unique column of a derived table that only the query around it takes no NULL of:
  `SELECT d.j FROM (SELECT u, j FROM a) d WHERE d.u > 1 GROUP BY d.u`;
- an outer join that is an inner one because of a condition with OR or with a calculated column (`c.x + 1 = o.y`), where a column of
  the other side is to follow from it; and a column that is equal to a view's calculated one;
- some columns of a LATERAL derived table where the row beside it isn't decided in full;
- a TIMESTAMP that is equal to a date and time, in a time zone whose clock is put back.

`EXISTS (SELECT DISTINCT b … LIMIT 1 OFFSET 1)` counts the different values here. MySQL leaves the DISTINCT out and counts rows.

## Collations

`utf8mb4` and `utf8mb3` have MySQL's collations but for those below, with its names, numbers and padding. A language's own
(`utf8mb4_german2_ci`, `utf8mb4_sv_0900_ai_ci`) are the common table and what the language changes of it: rules in the
syntax of Unicode's CLDR (`mysql-types/tools/languages.txt`), from which `languages.py` makes 22 KB of data. Japanese and
Chinese also have a list of the characters, 6,355 and 41,336 of them, from CLDR 33.1: 12 KB and 99 KB. A language's table
is made when one of its collations is first used, once for the node: a few kilobytes, 0.1 MB for Japanese and 0.3 MB for
Chinese.

`mysql-types/tests/orders.rs` holds each of them against MySQL 8.4.13 over 2,500 words: their order, weights, `=`, `LIKE`,
`LOCATE`, `REPLACE` and both cases. Japanese and Chinese have 2,300 more words of their own, and every character's weight
was compared.

**An order doesn't change once it is out**, as indexes are kept in it: `tests/orders/keys.txt` has a sum of each
collation's keys, and a test fails when one is another. Whoever has to change one gives its keys a version, which an
index has from when it was made (none is the first), and makes the older ones anew.

Where two or three characters are one letter (`ch` in Czech, `dzs` in Hungarian), texts are ordered by the letter, and LIKE
goes by the characters, as in MySQL: `'ch' LIKE 'c%'` holds, and `'あ' LIKE 'ア'` also in `ja_0900_as_cs_ks`, whose `=` tells
them apart. (One thing isn't MySQL's: a Japanese text that begins with ー or ゝ. There MySQL takes the text's last character
for the one before the mark where accents and forms are compared.) A script that comes first (Cyrillic in Russian) is moved in front
of the others.

Not there yet, and refused with 1235: `utf8mb3_general_mysql500_ci` and
`utf8mb3_tolower_ci`; the languages' collations of ucs2, utf16 and utf32; and the character sets big5, cp932, eucjpms, euckr,
gb18030, gb2312, gbk, sjis, swe7, tis620 and ujis.

## SQL_CALC_FOUND_ROWS

`FOUND_ROWS()` after it is the number of rows without the LIMIT, prepared and in stored programs too. It's an option of a
statement's first SELECT; error 1234 anywhere else, as in MySQL. Refused with 1235, where MySQL takes it: in
`INSERT ... SELECT` and `CREATE TABLE ... SELECT`, and in parentheses that have clauses of their own
(`(SELECT SQL_CALC_FOUND_ROWS ... LIMIT 4) LIMIT 1`). All rows are made, as there: a second query with `COUNT(*)` is
often cheaper.

## Transactions nobody uses

An open transaction keeps its database loaded, and keeps others from changing its tables' definitions. MySQL lets
it stay until the connection ends (`wait_timeout`, 8 hours). Here the store ends one that no statement has used for
10 minutes; a statement that runs for longer, sleeps or waits for a lock uses it all the while.

- The next statement gets error 4031 and the connection closes, so that no program goes on in autocommit
  believing that it is still in its transaction. `ROLLBACK` is what it says, and no error.
- **A deliberate difference**: with `autocommit = 0`, a transaction that nobody began by name and that only read
  goes without a word, and the next statement begins another, with a snapshot of its own. Many drivers and pools
  leave such a transaction open all day after a single `SELECT`: they would get an error for nothing they did,
  or keep a database awake that nobody uses. It isn't so for `BEGIN` and `START TRANSACTION`, for `SERIALIZABLE`,
  and where rows, tables or names are locked (`FOR UPDATE`, `FOR SHARE`, `LOCK TABLES`, `GET_LOCK`): whoever asks
  for those counts on what they saw, and gets the error.
- `BEGIN` alone holds nothing: the session sleeps and is still in it when it wakes.
- A prepared statement that names a user variable keeps the database loaded while the variable isn't of the type it had at `PREPARE`, until
  it is deallocated or the connection ends: an idle one does after `wait_timeout`, 8 hours unless it is set, and a day at most.

## What a transaction sees

What MySQL 8.4.13 does as it is by default, with its binary log on. The answers are recorded in
`crates/mysql-engine/tests/compat/sql/txn/` (`snapshots`, `unchanged`, `changed_twice`); what ours doesn't do yet is
in `tests/compat/pending.txt`.

- At `REPEATABLE READ` the snapshot begins at the first plain `SELECT`, not at `BEGIN`; with
  `START TRANSACTION WITH CONSISTENT SNAPSHOT` at once.
- What a statement reads in order to change something isn't a plain read, also inside a function or trigger that it
  calls: `SET @n = (SELECT …)`, `DO`, `INSERT … SELECT`, a subquery in `UPDATE` or `DELETE`. It reads the newest
  committed rows, locks them, and begins no snapshot.
- Locking reads and changes work on the newest committed row. What the transaction changed itself is seen in its
  snapshot, whoever changed the row before. An `UPDATE` that finds the row as it is to be changes nothing: the
  snapshot's row stays.
- `INSERT … SELECT` and `REPLACE … SELECT` read all their rows before the first is written, but evaluate what a trigger
  or a function can change in the select list for each row just before that is written, as MySQL does. **Not the same**: a
  user variable in the select list of a derived table or a common table expression, which MySQL takes into the query
  around it, is evaluated while the rows are read here.
- **A user variable that gets a value in each row** (`SELECT @n := @n + 1 …`), as running sums, row numbers and ranks were written
  before window functions, is worked out in MySQL's order: after `ORDER BY`, `LIMIT` and `HAVING`, from the left to the right, and
  what a condition gives it is for the row that it lets through. It's read as what it was when the statement began: 2.50 in a variable
  that was an integer is 3. `SET @n = NULL` leaves the type it had, and one that never had a value is taken for what a `?` would be
  there (`query/variables_row_by_row`). MySQL calls this deprecated and its order undefined: write window functions in new statements.
  - **Where the answer is stored, only what numbers or adds up the rows of one table is taken.** `INSERT … SELECT`, `REPLACE … SELECT`,
    `CREATE TABLE … SELECT`, `UPDATE` and `DELETE` that give a variable a value and read it may do that in
    - the select list of a query over one table, or over one query in `FROM` (and `(SELECT @n := 0) i` beside it, behind a comma or `JOIN`), without groups, aggregates, windows, `DISTINCT` or
      `HAVING`, and with an `ORDER BY`: `INSERT INTO w SELECT id, @n := @n + 1 FROM t, (SELECT @n := 0) i ORDER BY x`. The query may itself be a
      derived table or a common table of the statement.
    - the `SET` of an `UPDATE` of one table with an `ORDER BY`, or without a `WHERE`
    - the rows of `VALUES`.

    The `ORDER BY` may be missing where the table has no index but its primary key and no partitions. Of rows that are equal in it, which one gets which number
    is open, in MySQL as here, and with `ROW_NUMBER()` too: `ORDER BY score, id` settles it. **Everything else is refused with 1235**, as what MySQL stores
    then hangs on its plan: the variable in a `WHERE`, `ON`, `HAVING`, `GROUP BY`, `ORDER BY` or `LIMIT`, over a join, beside groups, in a subquery, or beside a subquery in the `WHERE` or `ORDER BY`,
    and where a `:=` stands behind a value that may be NULL, as in `n * (@a := x)` or `a AND (@b := y)`: MySQL doesn't always get there. (In `IF`, `CASE`, `IFNULL`,
    `CONCAT`, a comparison, and first in a calculation, `LPAD` or `ROUND` it's taken. In `LEAST` and `GREATEST` it isn't.) What a function that is
    called, a trigger of the table, or a trigger behind that one gives a variable counts as the statement's. So a function that counts, `rownum()`, is taken in the statement's own
    select list, in `SET` and in `VALUES`, but not in a view, a derived table or a common table, and a table whose trigger counts isn't filled from itself. Nor may a statement compare a variable, `IF(@p = g, …)`, that only a function or a
    trigger gives a value: if it's NULL before the first row, it is for all rows in MySQL. To write it instead, number the rows first, in a derived
    table with an `ORDER BY` of its own, and join that: `… FROM t JOIN (SELECT id, @n := @n + 1 n FROM u, (SELECT @n := 0) i ORDER BY x) v USING (id)`,
    in `UPDATE … JOIN` too. Put groups in a query of their own and count around it: `SELECT g, s, @n := @n + 1 FROM (SELECT g, SUM(x) s FROM t
    GROUP BY g) v ORDER BY s`. Or write a window function. A variable that is only read (`WHERE id = @id`) or only given a value is taken
    anywhere, `SELECT … INTO @v` and `SET` are as ever, and a `:=` in an `UPDATE` or `DELETE` through a view is MySQL's error 1288.
  - **A plain `SELECT` shows an answer for all of these**, which may be another one than MySQL's: where a join, a group, a condition or a
    `HAVING` with an alias reads or gives the variable, where there is no `ORDER BY` (the rows come in the order of the plan, and are counted in
    it), and where a function that gives a variable a value stands beside groups: MySQL calls it for each row. Names of variables that differ in an accent, `@é` and `@e`, are two
    here and one in MySQL. What a variable has after a statement that failed, or after `DISTINCT`, isn't the same
    either.
  - **Stored otherwise than in MySQL, on purpose:** functions, procedures and triggers that count in a variable. There, a program keeps the type that a
    variable had when the connection first ran it, so a sum that began as an integer stays one and loses its decimals, until the next
    connection. Here it has the type it has when the program is called, and the sum is the true one.
    And a trigger that counts goes through the rows in the order in which they're written: without an `ORDER BY` that is the plan's, as for an
    `AUTO_INCREMENT` column.
  - The number of a variable that was a DECIMAL has its own digits in a text column, 30 at most, where MySQL writes 30 after a sort or a
    group. A text that is added to a variable that was an integer, in a derived table, is whole here and cut to the integer's width there. A
    date that is given to a variable which was a DECIMAL or an integer, and calculated with, is an error (1292) in a strict change, and the number that it
    begins with there. A prepared statement takes the types that its variables had at `PREPARE` until it is prepared again; MySQL takes them anew
    once its table was altered or truncated. `LOAD DATA … (a, b) SET b = …` for a column that is in the list too is 1110 here.
  - A session with a variable whose `NULL` came from a column or an expression, or with a prepared statement whose variable has another type since,
    keeps its database loaded while it's idle, until `wait_timeout` (8 hours unless it's set, a day at most).
- At `READ COMMITTED` a locking read, an `UPDATE` or a `DELETE` lets go of rows that don't fit its condition, also of
  those it found through an index: a job queue's workers lock only the jobs they take. What the transaction had locked
  or changed before stays locked, and what a subquery of the condition locked. **Two deliberate differences**, both
  with fewer locks: MySQL keeps a row that it had to wait for and that then doesn't fit, and the index entry of a row
  that `SKIP LOCKED` passed over, for which the worker that has the row then waits.
- **A row can be read a moment before it is stored, by a transaction that holds a lock. MySQL doesn't do that by
  default.** A commit gives up its locks before object storage has it, so that nobody waits for storage in line. Who is
  given a lock meanwhile sees that commit, in plain reads after it too, and is answered at its own end, `COMMIT` or
  `ROLLBACK`, once the commit is stored. If the node is lost in those milliseconds, such a row never was: the client gets
  error 1053 or finds its connection gone, whichever way it ends the transaction. So what a transaction with a lock
  read is certain once its end is answered; a client that closes the connection instead is told nothing. Everybody else
  reads only what is stored (but at `READ UNCOMMITTED`, which reads what nobody has committed). A locking read outside a
  transaction is a transaction by itself: none of its rows is sent before. MySQL has its log on disk before it lets go of
  the locks (`sync_binlog` and `innodb_flush_log_at_trx_commit` at 1).
- `ROLLBACK TO` a savepoint gives the snapshot up if the transaction had neither read nor changed anything before the
  savepoint.
- **A deliberate difference**: after another connection's `ALTER TABLE` MySQL answers 1412 for a table that wasn't read
  before. Here a read goes on in its snapshot where the rows and indexes stayed as they were (a column added or
  dropped, `ENGINE=InnoDB`), and answers 1412 where the table was written anew or has a new index.

## Changing a table that is in use

`ALTER TABLE`, `CREATE INDEX` and `DROP INDEX` wait for the transactions that use the table, as MySQL does, and
then do as little as they can alone with it. Any of them is there whole or not at all, also after a crash.

| Change | Meanwhile |
| --- | --- |
| Add a column with a constant default or none, drop one without an index, rename, reorder, change a default; lengthen a `VARCHAR`; add members at the end of an `ENUM` or `SET`; another collation of the same character set for a column without an index; drop or rename an index; table options | **Instant**: only the definition changes, whatever the table's size |
| Add an index or a `UNIQUE` one | Others read and write |
| Add an index of an expression (its values are kept with the rows); change a column's type, character set or `NOT NULL`; add, or drop and add, a primary key; add a generated column or an enforced `CHECK`, or a `DATE` or `DATETIME` that is `NOT NULL` without a default (its zero date may be refused); drop an indexed column | The table is copied; others read and write |
| Drop the primary key; add an `AUTO_INCREMENT` column, one with `DEFAULT (expression)`, or a foreign key while `foreign_key_checks` is on; anything with `ALGORITHM=COPY` or `LOCK=SHARED` | Others read; writers wait |
| Anything with `LOCK=EXCLUSIVE`; a change of the second to fourth rows that also renames the table; `ADD PARTITION PARTITIONS n`, `COALESCE`, `REORGANIZE` and `REBUILD PARTITION`, which move rows | Everybody waits |

A table of up to 10,000 rows and 8 MB is changed at once, alone: that is over sooner than the waits.

`ALGORITHM` and `LOCK` are taken or refused as MySQL 8.4 does, with its errors (1845, 1846, 1221), and never
ignored. MySQL refuses `LOCK=NONE` for some of the changes that go beside writers here, a column's type among
them: without the clause they do. Two are refused that MySQL takes: `ALGORITHM=INSTANT` for a `VIRTUAL` column,
whose values are kept with the rows here, and `LOCK=NONE` or `SHARED` beside `RENAME` (`SHARED` also where rows move
between partitions).

How it goes beside writers (`mysql-engine/src/online.rs`): the entries of a snapshot's rows are written where nobody
looks, while writers note the keys of the rows they change. Those rows are gone through again until few are left, and
the last ones while the table is locked, in the commit that changes the definition. So:

- A transaction that is open when the work is done holds up its end, and new ones wait behind it, as on MySQL.
- The notes may take 128 MB (`innodb_online_alter_log_max_size`) and the database's part of the node's memory. Over it
  the `ALTER` fails with 1799; the writers go on.
- `KILL`, an error or a duplicate leave the table as it was.

What it can leave in storage, and who removes it:

| It ends | Left behind | Gone |
| --- | --- | --- |
| before the note about it is stored | nothing | |
| by an error, a duplicate, `KILL`, a lock it waited too long for | the entries made so far, or the copy | at once: the `ALTER` drops them before it answers |
| with its node, or with its session's task | the same, and the note | when the database is loaded next, beside the first session's work, whoever that is and whatever they do |
| while it uploads what it made | objects that no manifest names | by the log's garbage collection, a day later |
| in its last commit | all of the change is there, or none of it and the note | as above |
| well | the old rows, or the dropped index | with that commit |

The note is stored before anything else is, and goes in the commit that changes the definition; the counter of
`AUTO_INCREMENT` is in that commit too. Files of a large `ALTER` on the node's own disk go when it ends, and those of a
node that crashed when it starts again. A branch or a restore to a moment in the middle of an `ALTER` has the note as
well, and clears up its own. A database that nobody opens again after its node was lost in the middle of an `ALTER`
keeps what was made, and is billed for it, until somebody does or it is deleted.

"Gone" is gone for every reader. The bytes leave storage when the store next writes tables, which a drop makes it do;
until the history's retention is over they stay for restores, as everything that is dropped does.

Measured on a million rows of about 120 bytes with one index more, on four slow virtual processors, while eight
connections updated rows (object storage in memory that answers a write after 30 ms; uploads include the updates'
own commits):

| Statement | Takes | Uploads | Disk at most | Longest an update waited |
| --- | ---: | ---: | ---: | ---: |
| `ADD COLUMN … DEFAULT 3` | 0.07 s | 2 | 0 | 0.1 s |
| `ADD KEY (m)` | 14 s | 303, 21 MB | 9 MB | 0.17 s |
| `ADD UNIQUE (m, id)` | 16 s | 355, 8 MB | 14 MB | 0.24 s |
| `ADD KEY (m), LOCK=EXCLUSIVE` | 13 s | 8, 35 MB | 10 MB | 13 s |
| `MODIFY m BIGINT` (a copy, with four indexes) | 77 s | 1,553, 74 MB | 55 MB | 0.56 s |

MySQL 8.4.13 on the same machine, with nobody else writing and a transaction log on its disk, took 4.5 s for `ADD KEY`,
4.7 s for `ADD UNIQUE` and 45 s for `MODIFY`. The index build is the one to improve: a profile of 300,000 rows has 1.5 s of
processor time in 5 s, 43% of it in the store's sorting of what is loaded, 23% in freeing memory.
`cargo run --release -p mysql-server --example busy -- alter` measures it again.

## What a node gives away

The rule and the budgets' three bounds are [the shared design's](../databases/README.md#what-a-node-gives-away). Here
one budget holds everything that clients make the node keep in memory:

| What | Counted |
| --- | --- |
| A command | from its first byte until its statement is over. One over 64 KB waits for its turn before it's read on: those of a database together have a quarter of its part, a larger one goes alone, and after 10 s it's read without a turn if there is room. Only what has arrived counts, a client that is slow keeps no place for the rest, and one that sends nothing for 2 s keeps none |
| A query over HTTP (`mysql-control/src/held.rs`) | its body as it arrives, and three times its length while it's read, five with escapes in it: refused at once (503 `busy`) where there's no room. Then its statements and the values of one of them, as each statement's are made when its turn comes; its rows as they come, by what they take here and not in JSON (1041, and a statement that did something answers without the rest); its answer until the client has it |
| The statement's tree and plan | while it is parsed, by what each token becomes: it is refused before it is there. Two thirds of that are for the plan; if binding holds more, that is counted when it is there (`bounds.rs`) |
| What it sorts, groups, joins and keeps | in steps of 256 KB; with a sixth of the database's part, 32 MB at most, or when a quarter of the database's part is left, it goes to disk |
| A large value (from 256 KB) that is read | before it is read, until its row is counted |
| Rows on their way to a client that reads slowly, cursors' buffers | until they are sent |
| Variables, prepared statements, names of locks, savepoints | before they are kept |
| A transaction's changes in memory | with each row, in steps of 64 KB, until they are committed and stored; with 8 MB they go to disk; with 256 KB when a quarter of the database's part is left, and with 64 KB when nothing is |
| Row locks | before each is given, for the whole database, 64 MB at most (1206) |
| Temporary tables' definitions, warnings | after each statement |
| What names stand for: views, those in them, and the columns of every table | while the statement is planned |
| Definitions that were read (tables, views, routines), and what functions, procedures and triggers were compiled to | as long as they are kept, by what the allocator says they take. They are kept for the next use and go when anybody finds no room: first those not used for longest, never one in use. Before that nobody is refused or waits |
| Compiling one | as a part of the statement that needs it. One statement compiles it, and the others that need it wait as long as that computes |
| The words of a row in a `FULLTEXT` index | while they are written: 32 MB at a time, a longer row in several rounds |
| What `MATCH` looks for and finds | until the statement is over; it can't go to disk |
| `information_schema`'s rows | as other rows |

Not counted, but bounded: the rows of one step of a scan, 256 at most. Read through a secondary index each may lie in a
block of its own, which is 8 MB. A value's bytes know what they are a part of (`mysql_types::Text`), and whoever keeps a
row counts that; if its texts are together less than half of it they are copied out first (`Charge::keep`). A sort copies
them only where it keeps few rows of a block (`exec/near.rs`), and counts the blocks it keeps, each once. Until it has
looked, the rows of the last 32 blocks aren't counted for them, 1 to 2 MB for each sort. Whoever forgets to copy counts the
blocks, so it goes to disk early or is refused, and never holds what nobody counted. `mysql-engine/tests/kept.rs`
compares what is kept with what is counted, for every way to keep a row.

| Budget | Node | Owner | Database | Where |
| --- | ---: | ---: | ---: | --- |
| Memory | 2 GiB | 256 MiB | 192 MiB | `mysql_server::Config::memory` |
| Sleeping sessions, about 1 KB each | 512 MiB | 64 MiB | 32 MiB | `asleep` |
| Connections, awake or asleep, and those that only pass through to the node that has their database | 50,000 | 5,000 | 5,000 | `connections`; on a smaller node fewer (`budget::counts::connections`): about 10,000 with 4 GB and 2,500 of them for an owner, 20,800 with 8 |
| Disk for cursors | 8 GiB | 1 GiB | 1 GiB | `cursors` |
| Disk for statements | 64 GiB | 24 GiB | 24 GiB | `mysql_engine::WorkOptions::disk` |

rolld sizes them by the node (`Room` in `rolld/src/databases.rs`): with 4 GB the memory is 237 MB for the node and 96 MB for an account, which one of its
databases may have alone; with 8 GB 500, 125 and 96 MB. A plan's part (`free` a quarter, `pro` half)
counts for both, down to 32 MB, which any database has. And there's never more than others leave free of the node
([docs/databases](../databases/README.md#what-a-node-gives-away)).

- **A connection counts at two nodes** when it comes in by one and its database is on another. So three nodes of 4 GB have room for about
  18,000 clients together, and for 13,500 while one of the three is gone. Past that a client hears 1040.
- **A small statement has room beside large ones of the same owner.** Whoever holds much can fill half of the node; what takes at most half a
  megabyte goes on up to seven eighths of it, 7.8 MB for all such of an owner together. The last eighth is for owners who hold next to nothing.
- **`SHOW PROCESSLIST` and `KILL` get in always**, whoever's memory is full, on a connection that is there. Of lists that is so for 16 at a time of a
  database; one more is asked whether there is room. While memory is short, `FULL` shows 4,096
  characters of each statement. A list is read as it's sent. `information_schema.processlist` waits for room like any query, and so
  may the login of a user made in SQL: the owner's own users, and the dashboard, have a little kept for them.

**Before a password is checked** a client is a stranger, and has this (`mysql_server::Config`, `logins.rs`):

| | |
| --- | --- |
| Places for logins | 1,024, and 64 of them for one network (an IPv4 address, an IPv6 /64); its others wait, no longer than a login may take. When all places are taken and one more comes, the oldest login ends |
| How long | 10 s in all, waiting for a place included |
| What it says | up to 80 KB, as clients may send 64 KB of attributes. What is over 4 KB counts for all logins together: 16 MB, and who finds no room is refused (1040) |
| What is kept of that | names up to 300 bytes (longer ones are cut, and are nobody's), 512 bytes of attributes and 128 of them |
| Once it's refused | a second to read why. It has its place until it's gone; who found none is told if it takes that at once |
| A look at the users | one at a time for all strangers together, and whoever waits is in the next one with the others: up to 256 of them, 16 of one network and 16 of one database. So a pool behind one address that connects again all at once is in after a few looks. Sessions that wake, and logged in clients that change their user, have looks of their own, so they never stand behind strangers. Who waits there for 10 s is told to try again (1105) |
| A TLS handshake | up to 70 KB while it goes on, which nothing counts: 70 MB for all places |

**Wrong passwords** are braked (`brake.rs`), on each node by itself. A login takes one from each of these for the moment in which its password is
compared, and only a wrong one costs it:

| Store of | Full | Comes back |
| --- | ---: | --- |
| a network (an IPv4 address, an IPv6 /48) and a user of a database | 20 | 1 a second |
| the same for the day, but for those who logged in rightly within the last one | 1,000 | 1 in 10 s |
| a network and a database, all its users | 200 | 2 a second |

- **Whoever finds one empty waits in line, with a right password too.** If that were let in at once, whoever guesses would take "no answer yet"
  for "wrong". 8 wait for a user and 16 for a database. One more hears 1040, "too many wrong passwords for this user from this address", with the
  advice to look for an application there that still uses a wrong or an old one. Not 1045: an application would take its right password for a wrong one. Who still waits when the time of a login is over is cut off.
- **A worker with a wrong password hurts the good ones behind its address once it tries more than once a second.** One with ten connections, each trying
  again after 0.1 s, beside a pool of 50 that connects again every second: 4 in 100 of the good logins got in, after 3 s, and the rest heard 1040
  (`brake.rs`, `a_good_pool_beside_a_worker_with_a_wrong_password`). That's two connections a second, so a pool of 50 that lost all of its own would have them
  back after about half a minute (reckoned, not measured). Connections that are open notice nothing.
- **Who guesses elsewhere is in nobody's way**, and a user or a database that doesn't exist counts like any other. Who waits or is refused costs the
  catalog nothing, and no wrong password wakes a database.
- **An old worker that goes on with the password from before a change** hears 1045 like everybody, and it costs the good ones beside it nothing. The
  catalog keeps for that what checks the last password before this one, until nobody has tried it for a week (docs/databases/mysql-users.md, "Passwords"). A user that is
  locked has none: who tries to log in as one counts as somebody who guesses.
- **65,536 users and databases are counted at most, 1,024 of one network**, by a hash and without their names, and apart from them as many right
  logins. When there are too many, those counts go that have used least, and the oldest right logins. Right ones never push out wrong ones, nor the other
  way round. What was used within a day is kept, also of a database that sleeps: some 200 bytes, without a timer.
- **What it doesn't stop:** somebody with many addresses, who has as many stores, about 9,500 tries a day for a user with each of them on each node.
  That's why a password set in SQL has to be a good one. And who shares an outgoing address with a customer, and knows the database's id and the
  user, can make that user wait from there. Apps of several customers on roll apps may leave by one address too; they aren't told apart yet.

**What this doesn't hold:** strangers from about a thousand networks at once, all logging in. A login then waits for a round of all of them and may be the oldest before it's looked
up, so it ends without a word, whoever it is. And a customer in the same network as many strangers stands in line with them. Sessions that are logged in notice neither.

- The views a statement names expand to 1,000 views at most, those inside of them counted each time: more is error
  1116.
- A statement that would fit by itself isn't refused because others have the memory. The whole rule, and why, is in
  `crates/budget/src/line.rs`; in short:
  - **As long as it has sent nothing and changed nothing that shows** it goes back to its text and gives back all it holds,
    the parsed text too: who waits with a part keeps from the others what they wait for. It waits in the budget's queue
    for a larger place, and is parsed and runs again in that. What has no text of its own keeps its tree meanwhile: SET,
    DO, SELECT INTO, and what a procedure runs.
  - **One that can't begin again** (it has sent rows, given a variable a value, taken a named lock, called a stored
    function, or fires triggers) waits in the middle of its work, for its rows and for what its triggers bind, and keeps
    what it has. It comes before the queue, except while it waits for a lock on a name. When those who wait like that hold together what one of them lacks, whoever is
    refused goes at once, so that the others get on.
  - **How long:** 10 s for each wait in the middle, not for each statement, and 40 s for all of these together; 30 s for one
    place in the queue, and 40 s for all places a statement needs, however often it is parsed again. In a transaction that
    has changed or locked rows it's 0.7 s for each wait in the middle and 2 s for all of them, and for places 10 s in all of its
    statements. When others wait for a row that it has locked, or for a table that it has used (`ALTER TABLE`), it is refused after
    about 1 s in the queue: whoever has the memory may be waiting for just that. A transaction that has only read is refused after
    about 5 s when somebody waits for a table that it has used, as everybody who comes to that table then waits behind them. Who has
    LOCK TABLES' locks or one of GET_LOCK isn't refused sooner because others want those. `KILL` ends that, and
    `max_execution_time` for a query that had begun. `SHOW PROCESSLIST` says `Waiting for memory`.
  - **What isn't seen:** row locks, and what sessions and open transactions keep in other databases. Somebody in the middle
    keeps their row locks while they wait, so whoever wants such a row waits longer, by up to 10 s each time; and if who has the memory
    waits for such a row, only the time ends it. When it's the row of one in the queue, that takes a little over 1 s.
  - **Who is starved:** when small statements whose triggers need much come again and again, they use up what comes free, and
    a large one in the queue may never find its place. Measured with 12 connections that insert without a pause, with a
    trigger of 20,000 numbers, beside 12 that ask with lists of 100,000: about half of the large ones were refused, after 30
    to 40 s.
  - **Who waits for the largest:** while a database's largest statements keep waiting in the middle without a pause, its
    middle-sized ones (100 KB to 1 MB of text) can wait two to three seconds, and a few are refused. Measured beside four
    connections that insert with a list of 20,000 numbers and a trigger of 80,000: half of the SELECTs with a list of 100 KB
    took no longer than 94 ms, but one of a hundred 2.2 s, and of the INSERTs of 4,000 rows about 3 of 100 were refused. Its small
    statements and other databases don't wait for that.
  - **A crowd on a database that has just woken up:** many connections at one moment, whose trigger has a list of some 60,000 numbers or
    more that nobody has compiled yet. One compiles it for all; then all of them are in the middle at once and keep the room from each
    other. Those who find none hear 1041: that the database has too much in progress at once, mostly after 10 to 20 s; or, when
    others hold much of the node, that the node is busy, and that within half a second. Measured with 40 connections that insert two
    rows each, four times, on a node that is empty otherwise (29 December 2026): 126 of 160 were answered with 60,000 numbers and 64
    of 160 with 100,000. When those who were refused asked again, all 34 were answered with 60,000 and 73 of 96 with 100,000. With
    triggers of up to 20,000 numbers nobody was refused. Functions with such lists that call one another do the same: of 20
    connections with ten in one another 15 were answered. Measured again on 31 December, 40 connections at once, six rounds, so 240 in
    all: with 100,000 numbers 91 were answered on a node that is empty otherwise, and 117 while others held 30 % of the node; with 60,000
    numbers 122 while others held 40 %. With 5,000 and 20,000 numbers all were answered, also with 40 % held, and so were 40 connections
    that each sent an IN list of 20,000 numbers.
  - **With 96 MB for the database,** in the model that is tested (`crates/budget/tests/waiting.rs`): twenty lists of
    150,000 numbers at once are all answered, and three of 185,000 (about 89 MB each), but of eight of these about six, as
    what waits keeps its text (1.2 MB there). With others holding 40 % of the node, 18 of 20 small statements at once are
    answered whose trigger has a list of 60,000 numbers, and 23 of 40.
- Error 1041 (1114 for disk) is for what doesn't fit alone, at once, or after such a wait. The connection goes on. A
  command that finds no room while it is still coming in ends its connection after the same error.
- **What a query keeps in memory and can't put on disk**, a difference from MySQL. Where there is no room for it the answer is 1041:
  - the rows of a frame whose start moves, for MIN, MAX, a sum of DOUBLEs and the like: with `ROWS 6 PRECEDING` seven, from the current row to the partition's
    end all of them. They are gone through anew for each row, so a long frame takes long; `max_execution_time` and KILL end it. COUNT, SUM and AVG of exact numbers take
    off what leaves the frame, and keep no rows.
  - for each group or frame, the rows of a `GROUP_CONCAT(… ORDER BY …)` that its text may need, up to `group_concat_max_len`, that text, and the elements of a JSON array
    or object
  - the groups of a GROUP BY … WITH ROLLUP, and what `MATCH` finds

  All else of a window goes to disk when memory is short, and so do other groups and the values of a DISTINCT in an aggregate. A window's partition is
  there three times then, sorted, while it is gone through and with its answers: one that takes more than a third of the disk that a statement may have is
  refused with 1114. Ranks, `ROW_NUMBER`, `LAG` by a constant up to 1,000, `FIRST_VALUE` and aggregates from the partition's start to the current row don't need the second,
  but for rows that are equal in the order and so share an aggregate's value.
- **How long one expression may be** is a difference from MySQL. With 96 MB a list `n IN (…)` can have about 200,000
  numbers (8.4.13 took 7,000,000 with its defaults), a list of pairs `(a, b) IN (…)` about 59,000, and a SELECT about
  102,000 operators such as `+` in all. A number takes 158 bytes as it was parsed and 338 in the plan, for which parsing
  sets 315 aside; a pair of numbers takes about 1,100 in the plan and an operator with a constant about 700. The rows of
  an `INSERT` aren't bound by this: they are read some at a time.
  While such a long statement is planned, others of the same database can be refused with 1041. Nothing of them is stored, and they can be
  sent again. With 192 MB for the database, which only a node of 24 GB or more gives, that began between 90,000 and 100,000 conditions
  (`n <> 1 AND n <> 2 …`; 31 December 2026). With less memory, 96 MB
  on smaller nodes and down to 32 MB on small plans, it takes fewer; that wasn't measured.
  Values that are sent take more than those in the text. These went through three times (31 December 2026):

  | Memory of the database | Numbers in an IN list, as text | … prepared | Strings of 36 characters, as text | … prepared | Rows of ten columns, a prepared INSERT |
  | --- | --- | --- | --- | --- | --- |
  | 32 MB, a small plan's, with a user made by CREATE USER | 60,000 | 50,000 | 40,000 | 30,000 | 4,000 |
  | 96 MB, with the database's own user, who may have 8 MB more | 160,000 | 65,000 | 80,000 | 65,000 | not measured |

  With 32 MB, 60,000 prepared numbers, 50,000 strings as text, 40,000 prepared ones and 5,000 rows were refused with 1041.
- **What a free account can do with its 32 MB** (31 December 2026, one client, 500 MB in one table with rows of about 160 bytes, 4 processors): it was filled
  with INSERTs of 1 MB, and an index on 80 characters and one on a number were built on it, without a refusal. One INSERT may have 15 MB; **one
  of 30 MB was refused and ended its connection**, and with the whole of an account's share one of 60 MB. A sort of all its rows by columns
  without an index, and a join of the table with itself on such a column, were refused with 1114: they need more than the 1 GB of disk
  that one statement has (a quarter of `ROLL_MYSQL_SCRATCH_MB`), whatever the plan. An UPDATE of all rows in one statement wasn't done after 150 s.
- What plans hold is counted in the database's part for as long as their statements run, however many there are. Beyond it
  goes only what is made between two counts while a statement is being bound, a list that is there twice for a moment:
  37 MB was the most in our measurements, for one statement of the lengths above. Work that has taken 20 ms goes on in
  turns, for a database half as many at once as there are processors and for a node as many: so often that can be there.
- A part of a long text is copied before it is kept, and a small command that came with a large one too: what is counted
  is what is held.
- Without a directory for its files an engine doesn't start (`WorkOptions::dir`).

### How deep a statement may go

A thread's stack that ends would end the whole of rolld, so depth is bounded where a tree is made, and every walk through
one asks for more stack as it goes (`walk.rs`, `deeper` in mysql-parser):

- Queries in one another, by subquery, derived or common table or view, are 64 at most with the outermost one. More is
  error 1473, as in MySQL.
- Anything else nests 256 levels, in a view, a program or a table's definition too: error 1436 beyond. Conditions with
  `AND` and `OR`, `UNION`s and lists aren't deep, however long they are; a chain of `+` or of `CONCAT(CONCAT(…` is.
- A view's columns take the place of their names in what reads it, so that conditions on them find an index. Where views
  build on each other that can double with each. One whose columns would be over 512 levels high, or of over 4,000 parts
  that other views brought, is read as a table of its own instead, whole: a condition finds no index there, as MySQL's
  would. Every copy is counted first: error 1041 without room.
- No text makes work that doubles with each level by how it is bound, planned or run: what a statement names several times
  or compares with several things is made once (`BETWEEN`, `(a, b) IN (…)`, an item of the select list in GROUP BY, HAVING
  and ORDER BY, a common table). `crates/mysql-engine/tests/doubling.rs` goes through every way to nest and says which
  grow; `nothing_doubles_with_each_level` holds some of them in the gate. What still grows is what the text asks for: every
  row of sixty tables with every other, and texts in texts (`QUOTE(QUOTE(…`, JSON as text), up to `max_allowed_packet`.
- Should another form of a text double all the same, it ends within its limits: whatever a statement builds while it is
  bound and planned is measured by the allocator (`thread-heap`) and counts against its memory (1041), and every step
  into a tree asks for its time and for KILL (`bounds.rs`). No statement works at that for more than five minutes, waits
  not counted, PREPARE and EXPLAIN neither, which `max_execution_time` isn't for (3024; `WorkOptions::binding`).
  `tests/bounds.rs` makes the repaired forms double again.
- A statement ends about a second after KILL or `max_execution_time` at the latest, and lets other connections have the
  thread meanwhile. A function goes through one long text in one piece: whether to end is asked before each, and from a
  megabyte on it leaves its thread to others first. (16 MB took `QUOTE` 0.3 s, `CONVERT` 0.5 s and `WEIGHT_STRING` 1 s on GitHub's
  machines, 29 December 2026.) Meanwhile it keeps its place on the cores.
- Stored programs call one another 300 levels deep (1436), cascades are 15 (3008). A JSON document has at most 100
  arrays and objects in one another (3157), whatever makes it. MySQL has the same limit, but looks when one is stored,
  sent or kept: `JSON_DEPTH(JSON_ARRAY(j))` of the deepest `j` is 102 there and 3157 here.

**Left for later: longer sums.** A flat `a + b + c …` of over 250 columns is refused, where MySQL 8.4.13 took 3,000. (It took
at least 4,096 levels of nearly every expression, and its process ended on 8,000.) There are two ways. The limit of the
parser (`Mode::max_depth`) goes from 256 to 1,000: one number, and what a level that fails has to drop grows with it, so the
parser's `deeper` has to ask for more, and every test of depth has to hold anew. Or a chain of one operator becomes one flat
node, as `AND` and `OR` are, for `+`, `-`, `*` and `||`: no more depth, but a new kind of node for the binder, the types
(each step has its own scale and rounding, `1 - 2 - 3` its order), the evaluation and what is printed.

Whoever writes a walk through a tree gives it such a call on each level. What a call asks for is twice what is used until
the next one: with `ROLL_STACK=tight` in a debug build each gets a stack of half of that, and one that needs more ends there.

## What a statement costs

A statement gives its thread back every 5 ms of work, and sorts of more than 2,000 rows run beside the threads that
serve connections. One call of a function isn't divided. `max_execution_time` and its hint end a `SELECT` (3024).

**Many at once** (`budget::cores`). A statement that has run for 5 ms needs a place to go on, and a node has as many as
processors. It has it until it gives its thread back; then the next goes in: of the owner whose databases had the least
(for their plan) since anybody waits, of that owner's database that had the least, and there who began first, though a command stands behind
those that began while it computed, and four times as long: so many small ones are over one after the other, and a long one doesn't keep them waiting. So
a thousand statements of one customer have the time of one customer, and one customer alone has all of it. An account's own statements
share its turns: twelve that wait don't have twelve shares, or whoever opens the most connections would have the most of a node.

The first 5 ms of a command need no place, unless its owner had more than a quarter of a processor lately and somebody
else has asked for anything in the last ten seconds: then many short statements count as one long one. A place that was
in use for 2 ms stays empty until its thread has done whatever else was ready, so a point read waits for the statements
that compute, not for those that want to. Where the node is full, all that was ready takes long, and then the places have as long
in a row, up to 50 ms, one slice of 5 ms after the other: what needs a place has up to about half of a full node's
time, and less the longer everything else takes (about a quarter where that is 40 ms), but not only what is left of it. If that thread is in a long call meanwhile, another one that sleeps is asked after
20 ms, and after 200 ms the next has the place whatever the threads do. (A thread of its own sees to that. It begins with the
first place that somebody waits for, stays, and sleeps without a timer while none is on its way.) (That is for a place on its way. Whoever has one keeps it for as
long as they compute, and also while their own task waits behind something else on a thread that is busy.) Every command counts, not
only statements.

All of this goes by what a command's thread computed, not by what passed meanwhile (`budget::computed`): where the processors are short others are
on them in between, or a container's limit stops everybody, and a command of one millisecond would count as thirty.

These first 5 ms count for that quarter, and not for where the owner stands in the line: everybody has them, and with them counted
somebody whose other connections do small commands all the time would wait for a place without end. A command that waits though it computed less
is let go within 50 ms once its owner had less than that quarter again, or those that come then would pass it.

**Nobody waits without end** (`budget::cores::PATIENCE`). However much an owner had, they have a turn once six rounds have passed them
by, a round being as many turns as owners wait, and so has each of an owner's databases among these. With 100 owners who all want to
compute that's 590 turns at most: reckoned with 7 ms for each, 2.1 s on two processors and 3.4 s on 1.2. That's for one turn, and for who
comes first in their owner's line: who has nine others of their own account before them waits for those too, and a statement that
computes for 50 ms needs several turns. For one database of an owner the two multiply where both had far more than the others: with ten
databases that want to compute it may then be minutes (reckoned, not seen). Whose single pieces are longer than six turns have more than their share by it: beside nine
others 15 % and not 10 with pieces of 50 ms, and 35 % with 150 ms.

Those who wait are kept in order, so that who is next is found in the same time however many they are: 0.7 µs with 50,000
waiting on arm64 and 0.8 on x86-64, where a look at each of them took 13 and 8 ms under the node's one lock (optimised, GitHub's
machines, 30 December 2026). Where an owner stands goes back while they wait if their other connections work, and comes forward when a
piece turns out to be less than it looked: whoever would be next is looked at anew before they are. It's the same for turns in long
calls (1 µs instead of 1 ms).

What no place covers: reading what clients send and sending them answers, which grows with their connections, of which an
owner has a bounded number; logging in, and opening a database; and what a node does by itself with what was written,
writing it out and merging its tables.

What a point read of one customer takes beside another's connections, with two processors for the node and two for the
clients (`--example shares`, GitHub's arm64 runner, kernel 7.0, 28 December 2026; medians of three rounds of 8 s):

| Beside | Half under, before | 99% under, before | Half under | 99% under |
| --- | ---: | ---: | ---: | ---: |
| 1,000 statements without an end | 2.2 s | 2.2 s | 0.4 ms | 5.6 ms |
| 1,000 connections with statements of about 16 ms | 1.7 s | 1.9 s | 1.3 ms | 5.8 ms |
| 1,000 connections with point reads | 9 ms | 71 ms | 0.7 ms | 2.0 ms |
| 60 connections that ask for the 600 columns of a table (COM_FIELD_LIST), measured later | 36 ms | 54 ms | 2.3 ms | 4.6 ms |

A new connection to the node that asks whether it is well had its answer in 3.5 to 6.4 ms (99%), and in 0.1 to 4 s before.
The customer with the 1,000 point reads gets 10 to 16% fewer of them done while somebody else is there. Alone, a customer
who fills the node gets fewer point reads done than without all this: on arm64 1.4 to 3.4% with 64 connections and 2.7 to
3.6% with 1,000, on x86-64 1.0 and 1.4% (medians of 40 pairs of runs on five machines each, three measurements on arm64 and
one on x86-64, most of them with working time counted too). A single client who asks one thing after another gets 1 to 2% fewer
point reads and joins of 20 ms done, on arm64 and x86-64, and as many updates by key (29 December 2026; the places themselves are a
bit less than half of that, the rest differs from build to build). Measurements of the same code differ by 1 to 2% on arm64. Of long
statements it's about as many; four at once were 3 to 4% fewer in one measurement, whose runs differed by more than that. Of four
customers' joins of 25 to 60 ms, on eight connections each, it's 9% fewer on arm64 and 3% on x86-64, and of their long calls of
functions as many as before. One customer alone gets nearly twice as many of those done, which had half of the processors at most
before. 99% of the calls take less than 0.5 s with eight at once and 2 s with thirty-two, where it was 2.4 to 7.7 s (two processors,
29 December 2026, medians of eight runs).

**Where a machine has far too much to do, answers take longer than without all this**: by a fifth on arm64 and a quarter on x86-64, for
clients in long calls of functions with three such nodes on one machine of four processors (a debug build, 29 December 2026; half
under 13.9 s where it was 11.6 on arm64, and 19 where it was 15.6 on x86-64). Nobody stands still there: while somebody waited, the
next was let in after 3 s at most, when all places were in long calls.

Beside customers whose statements are long calls of functions, with pieces of 60 to 300 ms (`QUOTE` 18 times in one another), a
customer's join takes 1.09 and 1.12 times as long as its fair share of two processors would let it, beside six such customers
and beside thirty (arm64; on x86-64 1.21 and 1.23 in one measurement and 1.61 and 1.76 in another, on other machines; medians of
six and eight runs; the node held to two processors, as the fleet's nodes have, and its clients on two others).

Whoever asks again after a short pause goes before others by what they were kept from, and no more: at most three of the longest
pieces that somebody waited for lately, each counted as 150 ms at most. Who uses less than their share saves nothing up. The price
is paid beside pieces near a second, which large sorts have and functions on many megabytes of text: there a customer with short pieces on one connection has about
0.8 of their share, and beside customers of a smaller plan less, as a piece counts for more there: 0.5 beside pro, 0.3 beside
free. Up to 150 ms nobody loses anything, with any plan (measured with places held by sleeping, two of them).

**What a node full of long calls gets done depends on the processor.** 24 connections of three customers in long calls of
functions for 18 s, an ordinary client of a fourth beside them, two processors for the node: on arm64, which the fleet has, 14
to 22% more calls than without places, and each is through sooner (99% within 1.7 to 1.9 s instead of 5 s). On x86-64 it was
between 8% more and 2% fewer on an EPYC 9V74 and 9V45 and a Xeon 6975P, but 13% fewer on a Xeon 8370C and 24 to 27% fewer on an
EPYC 7763, where the ordinary client got more done than before; without that client 15% fewer on a Xeon 8573C. Why isn't known:
the processors are busy all the time, and on the EPYC 7763 one client alone is as quick in these calls as before. To be looked
into before a node runs on x86-64 (29 December 2026).

**Before larger nodes** this is to be measured again. With four places the same join had 0.32 of a processor beside six such
customers, where 0.57 is fair, and 0.08 beside thirty, where 0.13 is; but there the clients had the same four processors as
the node. Where everybody only sleeps in their places, so that processors play no part, a statement has about 0.8 of its share
with two, four and eight places.

Under load (`busy -- mixed`): 64 connections for a minute on 200,000 rows, half of what they ask point reads, the rest
sorted reads of 100 rows, joins, aggregates of 5,000 rows, and 28% writes, each its own commit:

| | Half take less than | 99% less than | Longest |
| --- | ---: | ---: | ---: |
| Point read | 24 ms | 184 ms | 528 ms |
| 100 rows by an index, sorted; a join of 100 rows | 25 ms, 26 ms | 220 ms, 264 ms | 674 ms |
| Aggregate of 5,000 rows | 120 ms | 692 ms | 1,289 ms |
| Insert, update by key, delete | 107 ms | 400 ms | 708 ms |

That is 980 statements a second, which says more of the test machine than of the engine: clients and server share four
processors there, of which a busy loop gets 65 to 87%, and one `send` with its `recv` takes 50 to 100 µs. In a profile of the same
load (2,117 samples) 64% is `send` and `recv`, the clients' among them, and 27% the engine, about 50 µs of processor
time a statement. Reads alone are no faster, so writes don't hold them up. On hardware of its own it wasn't measured.

The longest that one statement kept a thread there (`busy -- holds`) was 0.05 to 0.25 s for sorts, joins, groups,
windows, changes of all rows and ALTER TABLE, with the machine's own pauses in it; a `MATCH` that finds every one of
200,000 rows kept it 1.0 s, and `MD5(REPEAT('a', 50000000))` 0.24 s.

`cargo run --release -p mysql-server --example bench`, on a shared 4 vCPU cloud machine with the client in the same
process and object storage in memory (26 December 2026). The machine is noisy: the same point read had a median of 207 µs
in one run and 450 µs in the next, so compare within a run, not between them.

| Medians of one run | Through the socket | In the engine alone |
| --- | --- | --- |
| `COM_PING` | 73 µs | |
| `SELECT 1 + 1` | 162 µs | 13 µs |
| a row by its primary key, of 100,000 | 207 µs (3,200/s) | 33 µs, 3 of them the parser |
| the same prepared | 267 µs | 40 µs: it is parsed and planned again each time |
| the same, 16 connections or sessions at once | 1.3 to 2.2 ms (5,600 to 8,900/s) | 46 µs (51,000/s) |
| an insert, one connection, the first 60 | 0.5 ms | 0.2 ms |
| inserts, 64 connections, 60 each | 5 ms (10,400/s) | |

A point read's time goes mostly to the network: the server makes one read and one write per statement. Timed inside the
server in a slower run (430 to 590 µs a read), the statement took 65 to 70 µs, more than alone because the task has just
been woken, and the write of its answer 80 to 90 µs; the rest was the kernel and the client. With 16 connections the
clients take part of the same four processors.

An insert's time is the log's: a node that was quiet has uploads to spare, which these few used. Afterwards there is
one upload every 50 ms on average, which all connections of the node share: 52 ms for an insert, measured before the
log could save uploads up. Real object storage adds its own time to write an object, which isn't in these numbers.

Counting memory, the lease and the account's part of the node costs a point read nothing that shows here: 38 µs in the
engine before, 33 to 38 after.

### Subqueries over large tables

A subquery that MySQL would run as a join of its own kind is asked for each row here, or gone through for each row, in these forms. On small tables nobody
notices; over 120,000 rows beside 80,000 each of them ran into a limit of 20 s where the other way took one to three (one processor, an optimised build):

| Slow | Write instead | Measured |
| --- | --- | --- |
| `EXISTS (SELECT 1 FROM r WHERE r.d = t.d AND r.n > t.n)`: an equality and another condition, without an index | the same with an index on the column of the equality, better on both | 2.6 s with `(d)`, 1.3 s with `(d, n)` |
| `(g, n) NOT IN (SELECT g, n FROM r)`; no index helps | `LEFT JOIN r ON r.g = t.g AND r.n = t.n WHERE r.id IS NULL` with `r`'s primary key `id` | 1.4 s without an index |
| the same | `NOT EXISTS (SELECT 1 FROM r WHERE r.g = t.g AND r.n = t.n)` and an index on `r (g, n)` | 1.4 s |
| `(g, n) IN (SELECT …)` under OR or in the select list; no index helps | `EXISTS (SELECT 1 FROM r WHERE r.g = t.g AND r.n = t.n)` and an index on `r (g, n)` | 1.9 s under OR |

The two for NOT IN find the same rows only if none of the four columns can be NULL: with a NULL in the subquery NOT IN takes no row that might be equal to it.
In the select list EXISTS says 0 where IN says NULL.
`(g, n) IN (SELECT g, n FROM r)` that is a condition of WHERE by itself, or joined with AND, is a join and needs none of this (1.3 s).

### Why a prepared statement is planned each time

It is parsed, bound and planned again with every run's values, which are constants to the planner. Of a prepared
read by primary key about 36% of the engine's 38 µs is running it, 26% binding and planning, 12% parsing (a sampling
profile of a release build, 465 samples, so roughly). Keeping the plan would save a third of the engine's time at most,
and about 7% of what a client waited in the same run (190 µs).

A kept plan has to be right for other values too, and a constant means something in many places here: a date in a
string, `LIKE`, a list of `IN`, `LIMIT`, a JSON path. Each would be a way to a wrong answer. It would also be memory
that a sleeping session keeps, or loses. So it isn't done.

Wide statements don't change that. `EXPLAIN` of the 665 SELECTs that fourteen applications' recordings have (Django,
Laravel, Metabase, WordPress, phpMyAdmin, Connector/J and others, on small tables, the best of five runs each) takes
0.04 to 0.11 ms in the median of each application, and 1.4 ms at most: 5,900 characters of Connector/J's about
`information_schema.COLUMNS`. (It was 9.3 ms before the rows of tables nobody asked about were left out.) What would
reopen it: real statements whose planning alone takes over about 5 ms.

**Joins beside MySQL's** (30 December 2026, medians of three, release build; tables of 1,000, 20,000 and 40,000 rows): SELECT and UPDATE with joins take
0.6 to 1.3 times as long as 8.4.13, a DELETE with joins 0.8 to 3.6 times, most over three tables. A join of a dozen tables or more without any condition
is about 20 times slower, for each row outside opens the next table anew: a DELETE over 18 tables of two rows took 17 s here and 1 s there. Neither
gets through 60 of them (MySQL's time about doubles with every table). KILL ends that here within 0.1 s, `max_execution_time` ends a SELECT.

**What is wrong with a change** whatever is sent for it is said when it's prepared: an unknown name, a missing right, too few columns, a view that
can't be changed. What may be right by the time it runs is said then: a lock, a value, or what a variable has. MySQL says it of a wrong *written*
value at PREPARE as well (`i IN ('x', 'y')`, `WHERE 1/0 = 0`), and of a table's definition (`DEFAULT NULL` of a NOT NULL column).

### What a parameter is

As in MySQL a `?` has the type of what stands beside it, and the value that arrives is made one of that type, whatever a
driver sends it as. PHP sends every number as a text, and Node large ones and decimals. (`bind/params.rs`; each rule was
asked of 8.4.13, over the protocol and with `EXECUTE … USING`, which do the same.)

- Beside an integer a text of digits is an integer, and any other number a `DECIMAL(65,30)`; beside a `DECIMAL` every
  number is one. So amounts and large ids are calculated with exactly. A double that was sent as one stays one.
- What is made of parameters alone (`? + ?`, `-?`, `ABS(?)`, `FLOOR(?)`, `COALESCE(?, ?)`) takes its type from what stands around that, up to
  the column it is assigned to, in `INSERT … SELECT` too. Where nothing does, arithmetic is of doubles and anything else a text. In a text (`CONCAT(? / ?)`) it is
  calculated with what was sent: a decimal is a DECIMAL(65,30) and shows its thirty places, a text is a double.
- `SET column = ?` stores what was sent, as a literal would be stored.
- A quotient has the digits that the sent values give it, as with literals: `c = ? / ?` with 1 and 3 is `c = 0.333333333` beside a DECIMAL.
  By themselves two sent values are doubles: `SET d = ? / ?` stores 0.3333333333333333 in a DOUBLE.
- Beside a subquery it depends on what is done with it, as in MySQL. `? / ? IN (SELECT …)` as a condition is a join and goes by the column; `NOT IN`,
  a UNION in the subquery, an UPDATE or DELETE with ORDER BY or LIMIT and a select list calculate with what was sent. Two texts are doubles
  then, and 0.3333333333333333 isn't among 0.333333333: a driver that sends numbers as texts deletes other rows there.
- What a statement calculates goes into a column as it is, and not as a query would show it: `INSERT INTO stats SELECT id, hits / total`
  stores 0.333333333 in a DOUBLE, though the query shows 0.3333. An INTEGER is rounded once.
- So a DECIMAL that goes straight into a text column keeps the digits its value has, written or sent: `v = COALESCE(n, 0)` stores `0` and
  `1.00`, though the query shows `0.00`. What is made a text on the way (CONCAT) has those of the type, and so has what is kept
  in a table on the way (see "The digits of a quotient").
- A text that is no number is 0 and warning 1292; in a change in strict mode it is an error, but in `COALESCE`, `IFNULL`,
  `IF` and `CASE` only where a row gets to it.
- Beside a DATE a value that is no date is NULL to a query: `d BETWEEN '' AND '2024-02-29'` finds nothing. Where another value of
  the statement that is compared with a DATE has a time too, or is the number 0, it comes before all days: `d BETWEEN '' AND
  '2024-02-29 12:00'` and `d >= '' AND d <= '2024-02-29 12:00'` find what is up to then. (MySQL prepares the statement anew for
  such a value. After that `d = ''` is an error there; here it finds nothing. And '2024-02-30' as the beginning is before all days
  there without an index on `d` and finds nothing with one; here it is always before all days.)
- `PREPARE` tells the client these types. mysql2 for Node sends whole numbers as integers where it is told of one.

**Not the same**: a statement that ran once with a double is one of doubles from then on in MySQL, also for the texts and
integers of later runs. Here each run is by itself. And a number written as a text in the statement (`b + '1'`) is a double
in both.

- **A sent quotient times a whole number**, `? / ? * 3`: MySQL cuts the quotient to a whole number where whole numbers were sent, 1 and 3 give 0 and 5
  and 2 give 6. Written in the statement it stores 0.999999999 and 7.5. Here it is always the latter. (The same with `? / ? + 0`,
  `COALESCE(? / ?, 0)`, `IF(…, ? / ?, 0)` and GREATEST. `tests/compat/sql/query/sent_quotients.sql` has it as a difference that is meant.)
- **A number that is sent to a text column**, `SET v = ?, d = ? / ?`, makes MySQL prepare the statement anew by what was sent, and `d` is then
  calculated exactly, 0.333333333. Here it is the double that it is without `v`.
- **A number of a `FLOAT(M,D)` or `DOUBLE(M,D)` column that goes straight into a text column**, calculated with or not, has the D digits it shows here, 0.3333. MySQL
  stores all of its digits, 0.3333333333333333, but for a `DOUBLE(M,D)` column that goes into a `TEXT` as it is. In CONCAT and the like it has the D digits in both. (MySQL calls
  these types deprecated: a DECIMAL has none of this.)
- **Zeros at the end of a number that goes into a text column**: `IF(g > 1, ? / ?, w)` beside a text `w` stores a sent quotient's thirty places there and those it has here; and `n + ?` through a
  UNION stores thirty places here and those of `n` there. The number is the same.
- **IF or CASE beside a DECIMAL column, with a text sent**, `IF(price IS NULL, ?, price)` with 'n/a': as in MySQL a text that is no number is shown as it is where the IF itself is
  a column of the answer, and is a DECIMAL wherever something is made of it (0 for 'n/a'), also to sort by. With DISTINCT, GROUP BY or a UNION, in a derived
  table, a WITH or a subquery, and with ORDER BY over a join it is always the DECIMAL here; MySQL shows the text there too as long as it keeps no table on
  the way, and thirty places of the DECIMAL where it does (0.3333000…, the same number). To avoid it, write `CAST(price AS CHAR)`. And beside a date, `IF(d IS NULL, ?, d)`, MySQL gives NULL where the text is no date; here it's the text.
  `IF(b = 0, ?, a / b)` with a number that is sent as a text, '0', shows the quotient as 0.4286 in MySQL and as 0.428571428 here, also in CONCAT:
  `ROUND(a / b, 4)` is the same in both.
- **MAX over a CASE that hands on a sent text**, `INSERT INTO s (i) SELECT MAX(CASE WHEN t.id > ? THEN ? / ? ELSE ? END) FROM t GROUP BY t.g` with '0.5' for
  the last and `i` an INT: MySQL refuses it with 1292. Here it stores what the same statement stores with its values written out.
- **A constant quotient that IF, CASE, COALESCE or GREATEST hands on, looked for with IN or NOT IN**, `IF(t.g > 3, 1 / 3, 5.5) NOT IN (SELECT …)`: which digits count
  follows one rule here ("The digits of a quotient", its last point). MySQL can find other rows where its plan decides: over a column with an index, beside a
  join or a second subquery, in HAVING with a LIMIT; and where a text is handed on beside the quotient. So it can over tables of one to four rows,
  and beside a list of constants for the row, `t.id IN (4, 5) AND IF(t.g > 3, 1 / 3, t.q4) NOT IN (SELECT ROUND(c / d, 4) …)`. The answers differ only if the quotient has more digits
  than it shows, as 1 / 3 has. To avoid it, round both sides, `ROUND(IF(…), 4) NOT IN (SELECT ROUND(c / d, 4) …)`, or compare the columns.
- **A quotient in a pair that isn't the same for every row**, `(g, i / 3) IN (SELECT g, i / 3 FROM r)`, also `(g, IF(id > 0, 1 / 3, 5.5))`: with IN and `= ANY` in a condition,
  also beside OR, in HAVING, ON and before IS TRUE, MySQL's plan decides whether all digits count or the ones that show, and so do its statistics: after a DELETE that was
  rolled back it finds 666 rows where it found 222 before. Here the shown ones count. A DELETE takes no more rows for it than MySQL's, except before IS NOT TRUE and
  with a LEFT JOIN whose rows without a partner are deleted: there fewer that are found are more that are taken. To avoid it, `(g, ROUND(i / 3, 4)) IN (SELECT g, ROUND(i / 3, 4) …)`. With NOT IN, `NOT (… IN …)`, `<> ALL`, in CASE and in the select list all digits
  count, in both and under every plan. (`NOT (… NOT IN …)` is IN again.) So they do with a constant, `(g, 1 / 3) IN (…)`, but for these: inside an IF of the select list MySQL finds
  none; in the ON of a LEFT JOIN it finds 0.3333; a text, `(g, '0.3333')`, is found here and not there; and over a derived table with DISTINCT 1 / 3 is found there and not here.
- **A text looked for by its bytes in a UNION, EXCEPT or INTERSECT of a column without case**, `b IN (SELECT s FROM r EXCEPT SELECT 'b')`: MySQL looks for `b` in each branch, here the
  set is made first, by the collation of its column, and of 'a' and 'A' one is left. With EXCEPT and INTERSECT one such column in both branches is enough; a UNION differs only if its branches
  have two collations. A SELECT can show other rows for it. **INSERT, UPDATE, DELETE and CREATE TABLE … SELECT refuse it** (1235), as they would change or store other rows than MySQL's.
  Give the column the other's collation, `SELECT s COLLATE utf8mb4_bin …`, in each branch. DISTINCT in the subquery itself makes no such difference. (With one collation, and with
  numbers, MySQL can still answer otherwise: with EXCEPT ALL it doesn't count how often a value comes, and with NULLs it takes other rows under NOT IN over EXCEPT and INTERSECT.
  There the answers here are the right ones.)
- **A UNION that reads the row around it, with a text sent for a branch**, `0.3333 IN (SELECT a / b FROM r WHERE r.g = t.g UNION SELECT ?)`: MySQL compares the digits
  that `a / b` shows, and here all of them count. (With DISTINCT or GROUP BY in that branch all of them count there too.)
- **An UPDATE that looks for a text among cut quotients**, `UPDATE t SET z = 1 WHERE v IN (SELECT a / b FROM r UNION SELECT 'none')` with 100000067 / 7 in `r`: if `t`
  holds the text with all digits, '14285723.857142857', MySQL refuses the UPDATE with 1406, "Data too long for column 'a / b'". Here it's done, and takes the
  rows that a DELETE or an INSERT … SELECT with the same condition takes in both.
- **Texts looked for among numbers and a text or NULL**, `SELECT … WHERE v IN (SELECT price FROM r UNION SELECT 'none')`, and a DELETE the same: where a price is
  0.00 MySQL also finds a `v` that is '' or 'n/a', which are 0 as numbers. Here they are compared as texts and not found. And with `UNION SELECT NULL` a DELETE
  over such a `v` is refused with 1292 here, where MySQL does it; the SELECT has the same rows and a warning more. To avoid both, `CAST(price AS CHAR)` in the
  subquery.
- **What the last comparison before the switch didn't cover** (`tests/compat/last_round.py`: 5,292 changes with quotients, written and with their
  constants sent as whole numbers, texts and doubles; a LIMIT
  not as a double, which MySQL refuses). A decimal that a driver sends as a DECIMAL was only asked with `EXECUTE … USING`: beside a text
  or a whole number in IF or COALESCE, MySQL's answer hangs on how it was sent. Not in it either: tables of a few rows, several such conditions in
  one statement, row values, window functions and HAVING in the subquery, stored programs, and a prepared statement that runs again with values of
  another type.

**The digits of a quotient.** `1 / 3` shows 0.3333 and is 0.333333333. What MySQL writes into a table of its own on the way has the
digits its column shows, and everything else has all of them; so has it here (`digits.rs`; the table of 8.4.13's answers is
`tests/compat/sql/query/calculated_digits.sql`, and `calculated_digits_by_plan.sql` for larger tables):

- A derived table, a view and a WITH are a part of the query around them and have all digits. They have the shown ones with DISTINCT,
  GROUP BY, an aggregate, HAVING, LIMIT, UNION, a window function, no FROM, a subquery or `@v :=` in the select list, LATERAL,
  `ALGORITHM = TEMPTABLE` and `NO_MERGE`; and in a subquery of an INSERT, UPDATE or DELETE. A condition on such a table alone still compares all digits.
- INSERT … SELECT stores all digits, but the shown ones with DISTINCT, UNION, a window function, or out of the table itself. (One row that is
  found by a whole key, `WHERE id = 3`, has all of them there too.)
- What a generated column or a `DEFAULT (…)` calculates is stored with all digits (`ddl/digits_of_generated`). An index of an expression, `KEY ((a / b))`, has the shown ones in
  both; but MySQL finds rows by them where it uses that index, `a / b = 0.3333`, and here a query finds the same rows with the index and without.
- GROUP BY adds up and compares the shown digits where no index has the order of the groups. (Without an aggregate, a whole key of the only
  table and whatever else, `GROUP BY id, name`, is no grouping: all digits.)
- ORDER BY and window functions sort by the shown digits, also in `DELETE … ORDER BY a / b LIMIT 1`: of 1/3 and 333333/1000000, which both
  show 0.333333, the next key of the order decides which goes. (A DOUBLE sorts by all its digits.)
- What a subquery finds is such a table too: `x IN (SELECT a / b …)`, `= ANY`, NOT IN, `<> ALL` and EXISTS compare the digits it shows,
  and those with all the digits of `x` (`tests/compat/sql/query/found_by_subqueries.sql`). Eleven things differ from that:
  - A SELECT with IN or EXISTS as a condition of WHERE by itself compares the shown digits of both: `WHERE a / b IN (SELECT c / d …)` finds
    1/3 among 1/3, and 333333/1000000 too. (Not where the subquery has them from a derived table with a LIMIT, DISTINCT or UNION.)
  - UPDATE and DELETE with an ORDER BY or a LIMIT compare all digits of both, but those of a derived table in the subquery as they show.
  - So does every statement where the subquery is a UNION (one inside a derived table counts as it shows), and where it reads the row
    around it and stands in NOT IN, beside OR or in the select list.
  - Where the subquery reads the row around it by something else than `its = around` or a condition on that row alone (`r.g <> t.id`, BETWEEN, OR), an UPDATE or DELETE
    compares all digits of both, and a SELECT as many as the wider of the two shows. (IN, EXISTS and NOT EXISTS by themselves in WHERE.)
  - A value that reads no row, written, sent or `@v`: `DELETE … WHERE ? IN (SELECT a / b …)` compares all digits of both. So 0.3333 isn't
    found where 1/3 is, and 0.333333333 is. (In the select list, and out of a derived table with a LIMIT, the subquery's are as they show.)
  - Where the subquery's WHERE gives a whole unique key of a table in it, by constants or the row around it, it is joined: `WHERE a / b IN
    (SELECT c / d FROM r WHERE r.id = t.r)` compares all digits of both, in every statement. (Not with NOT IN and NOT EXISTS.)
  - `= ALL`, `<> ANY` and the orderings (`<= ALL`, `> ANY`) compare all digits of both, DISTINCT or GROUP BY without an aggregate in the subquery
    or not. An ordering as a condition over a UNION goes by the digits that show.
  - A constant with IN or `= ANY` beside a derived table: `1 / 3 IN (SELECT x FROM (SELECT DISTINCT a / b x …) y)` compares all digits, also of one
    with GROUP BY or a UNION of DECIMALs. Not of one with a LIMIT, a window function or an aggregate of groups, and not in an UPDATE or DELETE
    with an ORDER BY or a LIMIT.
  - `SET z = IF(id > ?, ? / ?, ?) IN (SELECT …)`, sent 1, 3 and '5.5': a quotient that has more digits than it shows is nowhere among numbers, where IF or
    CASE hands it on beside a text, as a value and over a subquery that doesn't read the row around it. 1/2 is found, and 1/3 isn't.
    The text may stand further out, `IF(id > ?, IF(id > ?, ? / ?, ? / ?), ?)`.
  - A UNION with a branch that was itself sent, `? / ? <= ALL (SELECT DISTINCT a / b FROM r UNION SELECT ?)`: with a text, a decimal or a double for it an
    ordering compares all digits too, and with a whole number the shown ones, as if it were written (where the UNION reads no
    row around it: see above).
  - `IF(id > 0, 1 / 3, 5.5) IN (SELECT …)` in a condition, NOT IN too: a constant that IF, CASE, COALESCE or GREATEST hands on has the digits the choice shows,
    0.3333, where the condition is asked for each row. It has all of them where nothing is: IN is made a join if it stands in WHERE or ON by itself, and NOT IN
    if neither side can be NULL; and where the columns that the choice reads are known before, by `id = 4` or a whole key. (All of them in the select list too,
    and in an UPDATE or DELETE with an ORDER BY or a LIMIT.)

**Two quotients that show the same digits but aren't equal**, 1/3 and 333333/1000000: which one matches can differ from MySQL, in a SELECT and
in what an UPDATE or DELETE changes. MySQL's plan decides there, and ours always does the above:

- On very small tables, of fewer than about 20 rows, MySQL compares all digits of both: `DELETE FROM t WHERE c IN (SELECT a / b FROM r)` with
  0.3333 and 0.333333333 in `c` deletes the second there, and the first here and in larger tables.
- In a SELECT it compares all digits of the left side once the subquery has as many rows as the table, and then finds fewer.
- A row that shows the same digits as the row just before it gets that row's answer there (NOT IN, OR, the select list, groups in the subquery).
  So its number depends on its plan and on the order in which it reads the rows, and with them on ids, statistics and other conditions. Of the same 1,000
  rows, some with 1/3, 333333/1000000 and 3333/10000, `DELETE FROM t WHERE a / b NOT IN (SELECT c / d FROM r WHERE id < 7)` deletes 880 there, or 830 if the
  rows have other ids; here always 880. With `AND g IN (SELECT g FROM r WHERE id < 5 GROUP BY g)` 8.4.13 deletes 521 after ANALYZE, 453 after five DELETEs that
  were rolled back, 620 or 587 with other ids, 587 with `semijoin=off` and 453 with `materialization=off`; here always 587.
- Whether `a / b IN (SELECT c / d …)` beside a join or a second subquery compares the shown digits or all of them is decided there by what the plan costs:
  the same SELECT over a join finds 7 rows or 20 with other table statistics, and here always 20.
- **What to do about both**, with the same answer in MySQL for every order of the rows and all statistics we tried: round both sides explicitly,
  `ROUND(a / b, 4) NOT IN (SELECT ROUND(c / d, 4) …)`, or compare the columns, `NOT EXISTS (SELECT 1 FROM r WHERE a * d = b * c)`. (NOT EXISTS also takes
  the rows in which `a` or `b` is NULL.)
- A window function in the subquery of an UPDATE or DELETE with an ORDER BY or a LIMIT is refused there (1235). Here it is done.
- A frame that ends before it begins, `ROWS BETWEEN 5 FOLLOWING AND 1 PRECEDING`, is refused there (3586). Here it's empty.
- BIT_AND, BIT_OR and BIT_XOR of a DECIMAL beyond BIGINT take the nearest end of BIGINT there, 9223372036854775807 for 1e61, and that of BIGINT UNSIGNED here.
- The ORDER BY within GROUP_CONCAT takes a NULL for 0 there. Here NULLs come first, as in any other ORDER BY.
- AVG over a window of a DECIMAL with 30 digits after the point has its last digit rounded there, and cut here.
- `RANGE INTERVAL … PRECEDING` over a TIMESTAMP goes by local times. In the hour that comes twice when clocks go back other rows can be in the frame than there, where
  a row's own can be missing in it.
- `optimizer_switch` and hints such as `NO_MERGE` in a DELETE with a join change it there, and nothing here.
- MySQL contradicts itself, and that isn't copied: `1 / 3 = ALL (SELECT a / b FROM r GROUP BY a / b HAVING COUNT(*) > 0)` and the same with `<> ANY` are
  both false there, and so over `SELECT DISTINCT MAX(a / b) OVER ()`. Of `DELETE FROM t WHERE IF(t.id > 0, 1 / 3, 5.5) IN (SELECT a / b FROM r)` and the
  same with NOT IN neither deletes a row where 1/3 is in r and `a` and `b` are whole numbers; so it is here too.
- `EXISTS (SELECT 1 FROM (SELECT a / b x FROM r GROUP BY a / b) q WHERE q.x = 1 / 3)` holds there where 1/3 is in r. Here `x` has the digits that show.

**An ENUM or a SET beside the numbers of a subquery**, `e IN (SELECT i …)`, is the number of its member, as in `e + 0`. Where the list above has
all digits of both, it is the number that its text says ('7' is 7, 'x' is 0), and in EXISTS and beside what is found by a whole key always the member's. (With an index on a DECIMAL
column of the subquery MySQL refuses a change of the second kind, with 1366. Here it's done.)

**A DATE beside the whole numbers of another table**, `d IN (SELECT i FROM p)` with 20240102 in `i`: here the day is the number it is written as, in
every statement. MySQL gives no answer one can count on: from some 30 rows on `IN` mostly finds nothing, or is refused where `d` has an index, and
`DELETE FROM c WHERE d NOT IN (SELECT i FROM p)` deletes every row, those too that are in the list. Here it deletes those that aren't.

**A number beside the texts of a subquery**, `n > ALL (SELECT v FROM s)` with '9', '10', '5e1' and '70' in `v`: MySQL contradicts itself. As a condition
of WHERE it compares with the greatest text, '9', and finds 91 of the numbers 1 to 100. In the select list the same is true for 30 of them, as `n` is
greater than every one of the texts as a number. Here it is the 30 in both places, and so with the other orderings: `< ANY` finds 8 there and 69 here,
`> ANY` 90 and 91, `< ALL` 9 and 8. A DELETE or an UPDATE with such a condition therefore takes other rows than in MySQL, with `> ALL` 30, not 91. So does
`a / b > ALL (SELECT c / d … UNION SELECT ?)` with a text sent, '5e-1' say.

**Where a change does something else than in MySQL.** Of 3,866 UPDATEs and DELETEs that were written to find such places
(`tests/compat/sql/{query,types}`), these are not copied, because MySQL itself does what is done here once the tables have more rows, or with its
own settings. They compare quotients, texts with numbers, and dates with numbers:

| Statement | MySQL | Here | Why |
|---|---|---|---|
| `DELETE FROM c WHERE v IN (SELECT i / 3 FROM k)`, `… (SELECT n / 3 FROM k)`, `v` a DECIMAL, DOUBLE or VARCHAR, some with an index (10) | takes 0.333333333 | takes 0.3333 | 4 and 3 rows. From about 20 rows on MySQL takes 0.3333 |
| `DELETE FROM c WHERE v IN (SELECT s.x FROM view s)`, the view's `x` is `i / 3` (1) | the same | the same | 5 and 4 rows |
| The same with `optimizer_switch = 'materialization=off'` and `'derived_condition_pushdown=off'` (2) | the same | the same | A switch, which isn't followed here |
| `DELETE FROM c WHERE id IN (SELECT s.id FROM (SELECT id, i / 3 x FROM k) s WHERE s.x = 0.3333)`, also with DISTINCT, GROUP BY, HAVING or UNION ALL in it (5) | deletes a row | deletes none | `derived_condition_pushdown=off`. Without it MySQL deletes none |
| `DELETE /*+ NO_MERGE(s) */ c FROM c JOIN (SELECT id, i / 3 x FROM k) s ON c.v = s.x` (1) | takes 0.3333 | takes 0.333333333 | A hint, on 5 and 4 rows |
| `DELETE FROM c WHERE v IN (SELECT k FROM p)` and `EXISTS`, `v` a VARCHAR with a word in some row, `k` a number with an index (4) | refused, 1292 | done | 2 rows in `p`. With 30 MySQL does it |
| `UPDATE c LEFT JOIN p ON p.k = c.v AND p.x > 0 SET …`, the same columns (2) | refused, 1292 | done | The same |
| `UPDATE o JOIN c ON o.i = c.d SET …`, `i` a whole number that is no date, `d` a DATE with an index (26) | changes nothing | refused, 1292 | 2 rows each. With 30 MySQL refuses it |
| `UPDATE a SET … WHERE d IN (SELECT i FROM b)`, `… IN (SELECT MAX(i) FROM b …)`, `d` a DATE (3) | changes nothing | changes the days that are in it | See above |
| `DELETE FROM t WHERE i BETWEEN t.i AND (? + ?)`, sent a DATE and a TIME (1) | finds no row | refused, 1292 | Two values that aren't numbers |
| `INSERT INTO w WITH z AS (SELECT 0.0 * 5 x FROM a) SELECT COALESCE(x, 0) FROM z`, into a text column (1) | stores `0` | stores `0.0` | The number is the same |

A query that joins on a quotient, `t JOIN r ON t.c = r.a / r.b`, depends on MySQL's plan too, and here mostly compares all digits. So does
`SELECT id FROM m WHERE n / k IN (SELECT n / k FROM a)`, plain, with GROUP BY or out of a derived table: over tables of a few rows MySQL compares all
digits, and here the digits that show are compared, as MySQL does it once the tables have more rows (51 queries found so far).

**A DOUBLE or FLOAT that becomes a text** is written plainly while there is room and with an exponent else, as in MySQL: 24 characters for a DOUBLE column, 22 for
a calculated or sent one, 12 for a FLOAT (`tests/compat/sql/types/small_numbers_as_texts.sql`). `CAST(d AS CHAR(22))` of a DOUBLE column has all 24
characters it needs, where MySQL cuts the exponent's last digit off and warns, or says nothing (`CONCAT(MAX(d) OVER ())`). What is stored into a CHAR or VARCHAR, or is in a UNION with such, has as much room as the
column has characters: 0.12345678901234567 is 0.12345679 in a VARCHAR(10). (In columns of up to five characters some are refused with 1406 that MySQL stores as 0.)

One that lies in the middle of its two shortest texts has the one with the even last digit, as there: 4208670871.23828125 is
4208670871.2382812 (`types/doubles_between_two_texts.sql`). **A number in a JSON text** is the nearest DOUBLE here. MySQL can take the one beside it where a number has
17 digits or more: `CAST('[4208670871.23828125]' AS JSON)` is [4208670871.2382817] there.

What a function hands on has the digits that it has there (`types/floats_handed_on.sql`; `f` a DOUBLE column, `g` a FLOAT one): IFNULL, COALESCE, GREATEST, LEAST,
ANY_VALUE, MAX and MIN give a calculated number, 19.989999771118164 for a FLOAT of 19.99, in 22 characters; IF, CASE and NULLIF give what they were given, 19.99, and a DOUBLE has
the 24 characters of its column. Two differ:

| What becomes a text | In MySQL | Here |
|---|---|---|
| `IF(id > 0, g, f)` and CASE with a FLOAT and a DOUBLE or DECIMAL | the digits of whichever was taken | a DOUBLE's |
| `IF(1, f, 0)` out of a derived table with DISTINCT | 24 characters | 22 |

Of the older forms, FLOAT(8,2) and ZEROFILL, a function keeps less than there: IF, CASE and NULLIF of a number with ZEROFILL are written without the zeros, and a FLOAT(8,2) or
DOUBLE(12,3) that goes through a function into a VARCHAR is stored as 19.99, where MySQL stores 19.989999771118164.

**A date or a time in a YEAR or a whole number** is stored by where it comes from, as in MySQL (`types/dates_into_numbers`, `types/dates_of_groups`):

| It is | into a YEAR | into a whole number |
| --- | --- | --- |
| written, or a function's: `CURDATE()`, `DATE(d)` | its year | 20240228 |
| a column or a program's variable as it is, or out of a table that MySQL makes on the way: DISTINCT, UNION, most GROUP BY | its number: 1264 for a date, 2020 for 00:00:20 | 20240228000000 for a DATE |
| handed on by IF, COALESCE, a subquery, a stored function, and MAX without such a table | 1265 | 1265 |

`YEAR(d)` and `DATE(d)` say what is meant, and `d + 0`. One row that MySQL reads before it makes its plan stands in no such table
(`types/dates_of_one_row`): of a table whose whole key is given, `WHERE id = (SELECT MAX(id) …)` too, and of a derived table that has one.
What differs there, for a date or a time of that row that goes through groups, DISTINCT or a window into a whole number or a YEAR: with STRAIGHT_JOIN MySQL does write a table for DISTINCT. Where
the row is given by `id IN (SELECT …)` or EXISTS, or by `VALUES ROW(3)` in a join, it doesn't, and here 20240228000000 is stored where it has 20240228 or 1265. And `id >= 3 AND id <= 3` is no
given key there, and one here, as `BETWEEN 3 AND 3` is in both. Where it is MySQL's plan that decides, it's the first line here: MAX and what groups are made of where an index of one of the tables has their order (MySQL
mostly refuses it, or stores the six zeros), `DATE(d)` of a DATE in GROUP BY, and a choice of constants, `COALESCE(NULL, DATE'2024-02-28')`. ALTER makes 20240228 of a DATE column in both.

**Not copied**, of what is stored as another type (`tests/compat/sql/types/stored_*`): CAST of a
FLOAT past BIGINT's ends to a whole number is -9223372036854775808 there, whatever its sign; here it is the end on its side. And a day before the
year 1 that DATE_SUB makes of a text is '0000-00-00' there, and here NULL and refused in a change.

**A DOUBLE that is too long for a text column** isn't shortened to fit, as MySQL does it in every mode (1e10 in a VARCHAR(8) is `1e10` there,
12345.678 is `12345.68`). In strict mode it is refused here, with 1406. Without strict mode it is cut like any other text, with warning 1265,
and what is left is another number: 1e10 becomes `10000000`.

**A change is refused** (1292, in strict mode) where MySQL refuses it because a value doesn't fit what it's compared with.
Each rule was taken from a table of 8.4.13's answers, 20,000 changes in all (`tests/compat/sql/{session,types,query,review}`):

- **A text read as a number.** Of a TEXT or BLOB column anything goes, and is the number it begins with, or 0: in a comparison, a list, a
  calculation. (Not yet where it stands among numbers in GREATEST, in an IF beside a BIT column, with `|` and `<<`, or as a length, a position or an interval,
  `LEFT(s, x)`: what is no number is refused there. And a DECIMAL column that is looked up by a TEXT finds its rows here, where MySQL says 1366.) Of any other column,
  and of a text that was computed, what is no number from beginning to end is refused. (8.4.13 takes some words of a VARCHAR for 0, by
  their length: of four bytes in a column of more than 255 bytes, `'blue'` for one, and of two in a VARCHAR(63). That isn't copied.)
  What COALESCE chose, and a query that stands beside a number by itself, are never refused.
- **A number column with an index is asked for the number that the text says**, and only the rows that have it are compared with it.
  So `DELETE m FROM m LEFT JOIN p ON p.id = m.v WHERE p.id IS NULL`, `NOT EXISTS` and `NOT IN (SELECT id …)` clean up whatever
  is in `v`. (Of the first two a word is refused where p has a row 0.)
- **A constant that is no date, time or number** beside a column of those, also in NULLIF, GREATEST, LEAST and lists, and what
  COALESCE, IF and CASE chose when it's compared with a date, also in a list with dates and texts. A list of several is read where the
  column beside it is NULL too (`d IN (v, '1999-12-31')`). Among several rows,
  `(y, 1) IN (('x', 1), (2, 2))`, before a row is read; in `NOT IN` where a row gets there. A text read as a time has to be one from beginning to end.
- **A number that is written beside a TIMESTAMP** and is outside of 1970 to 2038, or a day that isn't there (`ts > 20240230`). A text there
  isn't refused: `ts <= '9999-12-31'` works.
- **An integer or a YEAR of another table that is no date**, where it is looked up in an index of the dates. Without one the two are
  compared as numbers, and nothing is refused; nor where the dates are read first, `dates LEFT JOIN numbers`.
- **The parts of a condition that are constant all through** before a row is read, whether one gets there or not. Not what stands
  in an IF, CASE or COALESCE that asks a column.

Some more are refused here than there: `id IN (1, LOG(0))`, where a row is found before the constant that fails; a JSON column in a BETWEEN with texts, a text in `(h, 1) IN (('x', 1))` beside a TIME, beside a BIT column in rows that aren't
reached, and in rows in an IF that isn't asked, `HAVING MAX(i) = MAX(s)`. Where a time or a year is written beside something odd, MySQL finds rows that the condition doesn't
mean, or none: `t IN (1, '10:00:00')` misses 10:00:00, and `t NOT IN ('', '10:00:00')` with sent values finds it. That isn't copied.

**`ALTER TABLE … AUTO_INCREMENT = n`** goes back as in MySQL, to right behind the largest number that a row has (`ddl/numbers_go_back`). Two cases differ. With a key that has
the column as `DESC` MySQL looks at the wrong end, and gives a number a second time; here it's the next free one. And `auto_increment_increment` counts for new
rows only: the rows that a table has are numbered 1, 2, 3 when the column is added.

**`DEFAULT (expression)`** is worked out from the row wherever a column gets its default (`basic/calculated_defaults`). MySQL forgets it in two places: `UPDATE t JOIN o … SET t.c = DEFAULT`
stores 0 or NULL there, and an INSERT through a view that leaves the column out stores NULL. Here both store what the expression gives. And `ALTER TABLE … ADD c … DEFAULT (UUID())`,
which MySQL refuses for its binary log (1674), gives each row a value of its own here. A `BEFORE INSERT` trigger sees in NEW what the expression gives, and 0 or '' there. And a default
that reads a generated column which itself reads a column with such a default is NULL in both.

**An `AUTO_INCREMENT` column whose numbers run out** gives the last one again, or 1467 where a statement needs two, as in MySQL (`basic/last_numbers`). With
`auto_increment_increment` MySQL gives the last one again also where the next step goes past the end; here that is 1467. `REPLACE` without a number replaces the row that has the
last one here, and is 1062 there.

**`INSERT … SELECT FROM (… ORDER BY x DESC) q LIMIT 3`** takes the first three in that order, as the SELECT alone does in both. In an INSERT MySQL forgets the order inside the
brackets. Write the ORDER BY beside the LIMIT: then both take the same rows.

**A `BEFORE` trigger that sets an `ENUM NOT NULL` to NULL**, `SET NEW.e = NULL`, where it has no default: the row gets the first member here, and is refused there (1048).

**`LOAD DATA` gives a column its default** where a line has no field for it, or `\N` for one that takes no NULL. MySQL gives the zero of the type: 0 for an
`INT NOT NULL DEFAULT 5`. The warnings are the same (1261, 1263). A column that isn't in the list gets its default in both.

**A literal in parentheses** is a plain default in `ALTER TABLE … ALTER COLUMN c SET DEFAULT ('ab')`, as in MySQL, but for a `BINARY(n)`, where it stays an expression here. It stores the same.

**A zero date is refused** in strict mode (1292, NO_ZERO_DATE) also when it's copied from another table or comes from a function, as in MySQL. A
table that has some keeps them, and what mysqldump writes of it loads, as a dump sets a mode of its own (`types/zero_dates_loaded`).

**A new table's columns from a query**, `CREATE TABLE … SELECT`, are those that MySQL makes, of sent values too, which make a column of the
parameter's type (`tests/compat/sql/ddl/columns_of_a_query.sql`). These differ, and hold the same values: a subquery's or a window's INT is
an INT (`(SELECT MAX(n) FROM t)`, BIGINT there), `COALESCE(NULL, ?)` with a text is a TEXT (BLOB there), 
`CAST(d AS CHAR)` of a DOUBLE column has 24 characters (22 there, where a number whose text is longer is refused), with several
sent values the number types may be wider or narrower (MySQL prepares anew with all of them when one doesn't fit), and what a function
makes of constants takes NULL where it could be NULL for others (`REPEAT('a', 5)`, `UUID()`, `CHAR(65)`; NOT NULL there).

Some text columns are smaller here. The query's own values always fit, but a text of more than 65,535 bytes that is written later is refused with 1406
(without strict mode it is cut and warned of), where MySQL's column takes it: `COALESCE(tinytext, 'a')` and `NULLIF(text, 'a')` are a TEXT here and a LONGTEXT there,
`(SELECT text FROM …)` and `LAG(text) OVER ()` a TEXT here and a MEDIUMTEXT there. `ANY_VALUE(mediumtext)` is a MEDIUMTEXT here and a LONGTEXT there. To have
the larger one, name the column's type: `CREATE TABLE c (x LONGTEXT) SELECT NULLIF(t, 'a') x FROM a`.

**What is left of it**: these change rows here, by what the condition says of each, where MySQL answers 1292 or 1690 and
changes none. All of them compare columns of different types with each other, or mix types in one list. A plain `column
operator value` isn't among them, whether the value is written, a variable or sent. Of 4,955 changes at random over such
columns 8 were of these kinds.

| Condition | MySQL refuses because |
| --- | --- |
| `ti IN (1e0, 0x32, da, f)`, `vb NOT IN (en, ts)`, `COALESCE(w, TIME '10:00') IN (w, 'abc', ti, da)`, `v IN (v, '25:61:00')` with a date's type on the left, `CONCAT(da) IN (da, v)` where da is NULL: a list that mixes columns or constants of several types | one of the list, or the left side itself, is no date or time |
| `TIME '10:00' NOT IN (o.i, @s, …)` in a row where `o.i` is NULL | a text in the list is no time |
| `ti NOT BETWEEN i AND (i + u)` | the sum is out of range in a row that the first bound has already decided |
| `(SELECT MAX(ti) …) > ts` | the time isn't taken for one of today |
| `t.y BETWEEN o.v AND 2024` between a YEAR and another table's text | the text is no number |
| `ti BETWEEN CURDATE() - INTERVAL 1000 DAY AND ?` with a day that isn't there | the value is no date |
| `(d, 1) IN ((v, 1), …)` in a row where `d` is NULL | `v` is no date |
| a list inside a `CASE` that is itself a bound: `u BETWEEN CASE WHEN u NOT IN (…) THEN …` | a value of the list's column is no date |
| `id > 0 OR ti < ?` with a text that is no time | it looks at the value although no row gets there |

Queries over the same mixtures answer with other rows in 51 of 2,400 at random: a text or an ENUM column beside a date
column or in a list with one, a TIME beside a date's text (`ti < '2024-02-30'`), `i IN (SELECT da …)`, and LEAST of a date and what is none where a
number is asked for: `LEAST(da, 'x') + 0` is 0 there. Compare columns of one type, or `CAST` one of them. The questions that differ are kept with MySQL's answers in
`tests/compat/sql/review`, and listed in `pending.txt`.

**CONCAT and GROUP_CONCAT of a utf8mb4 and a utf16 column** are refused here with 1267, "Illegal mix of collations"; MySQL answers. `CONVERT(c USING utf8mb4)`
makes one of the other.

**An UPDATE that reads its own table in a derived table's sub-select** is done here, with the values the table had before it:
`UPDATE k JOIN (SELECT id j, (SELECT AVG(n) FROM k o) x FROM k) s ON s.j = k.id SET k.v = s.x`. MySQL answers 1093, as it can't open
the table a second time there. Without the inner sub-select both do it.

**A change that looks for a DECIMAL among texts** (`UPDATE k ... WHERE EXISTS (SELECT 1 FROM r WHERE r.n = k.x)`, `k.x` a TEXT that holds
a word in some row) is done here. MySQL's answer depends on its plan: it refuses with 1366 where it keeps the sub-select in a temporary
table, and changes the same rows as here where it doesn't.

### What a function may take

A few words of SQL make a call that needs gigabytes or minutes. Two things hold for every built-in
function (`mysql-types`, `work.rs`):

**Memory is asked for first.** Whatever builds a value of 256 bytes or more takes that much from its statement
before it does. A result and a document hold their part until the last copy is dropped, and give it back
then. When there is no more the statement ends with 1041. The bounds are the statement's (256 MB for what
its functions hold, and as much for what its operators do), and with all others those of its database,
its owner and the node. A result over `max_allowed_packet` is NULL with 1301, as MySQL has it. A document
is counted as it is in memory, which is up to thirty times its text.

Not counted: what is less than 256 bytes (whoever keeps many values counts its rows), a text read as a number or a date, the error message that quotes a
value, and a document's text on its way to the client, one value at a time.

**Time is counted in steps**, and every so many of them (a millisecond at most in a release build, by estimate) the statement is asked
whether it goes on: `KILL`, and a time limit, end a call in the middle.

**Others go on meanwhile.** A call that has had its worker thread for 20 ms hands the thread's other work to
another one. After that it asks every few milliseconds whether it is somebody else's turn (`exec/turns.rs`, "Many at
once"), and waits for its next one on its thread: up to 32 of a database and 128 of the node do. The statement of one more
begins again if it can, as one that finds no memory does, and waits for one of 16 places (64 on the node) without a thread;
1041 if it can't, or after 30 s. A function on 1 to 16 MB of text takes milliseconds, and isn't worth an error: its statement
begins again once, and then up to 64 of those wait on a thread, counted by themselves so that they take none from other
databases' long calls. One more goes on without a turn. Whoever had a long call once
takes such a place before functions are computed, and gives it back whenever it doesn't compute: while it waits for a lock,
`SLEEP`, storage, memory or its client, and between two long calls. The next one goes to the owner who has the fewest, and
of theirs to the database that has the fewest. A call of minutes keeps its place for as long, so the last 16 of the node's are
for owners who have fewer than two, and a quarter of the threads for calls without one for those who have fewer than eight there.
Who has had a place and waits for the next in vain goes on without one while there is much room for that, and waits on otherwise,
rather than hear 1041 for having given it back, in the same place in the line; a transaction keeps its locks meanwhile. (Before that, sixteen statements that slept with a place each kept the other long calls of
their database waiting for 30 s, and those of four databases everybody's.) Beside 160 statements of one owner who only compute,
another owner's with five calls of 60 ms takes 0.4 to 0.9 s on arm64 and 0.5 to 1.2 s on x86-64 (four processors, optimised,
29 December 2026). One with three such calls beside eight owners with four databases each, 16 statements in every one: at most
0.3 s on arm64 and 0.8 s on x86-64, where it takes 0.1 s alone, and in a debug build 3.9 and 6.3 s, where it takes up to 0.9 and 1 s
(two processors for the node and its clients, sixteen runs on four machines of each kind; the fair share of nine owners there is four and a half times as long as alone). A time limit is looked up by the call itself, and needs no free thread. A statement whose text is longer than 32 KB hands its
thread's other work on before it is parsed and bound, which have nowhere to wait.

| | Grows with | |
| --- | --- | --- |
| `LOCATE`, `INSTR`, `POSITION` | text + needle | in every collation |
| `LIKE`, `JSON_SEARCH` | text × the longest part between two `%` that has a `_` in it; without `_`, text + pattern | |
| `REPLACE`, `SUBSTRING_INDEX`, `FIND_IN_SET`, `TRIM` | text + pattern | |
| `JSON_CONTAINS`, `JSON_OVERLAPS` | (a + b) × log b for numbers and strings; a × b for objects and arrays in arrays, in steps | |
| `JSON_SET` and its like | the paths, and what moves behind an element that comes or goes | |
| `JSON_EXTRACT` | what it finds, once for each path | |
| `REGEXP` and its functions, a JSON schema's patterns | text × places in the pattern. Up to 8 million of these the `regex` crate searches, which can't be ended: under about 100 ms at its worst. A pattern whose whole automaton fits in 64 KB (`error`, `timeout after [0-9]+ ms`; with `\b` only in a text that is all ASCII, 14 ms for `\berror\b` and half a second otherwise), asked where it matches and not what its groups are, it searches in up to 32 MB: 10 MB took 13 to 50 ms. Beyond, the same automaton is followed in steps, about 50 ms for each MB for short ones | a pattern has 64 KB at most and takes 8 MB compiled, counted as memory |
| those that look around or refer back | 10 million tries and 32 for each byte of the text, then 3699 | |
| `JSON_SCHEMA_VALID` | a million schemas applied to values, 200 in one another | |
| `AES_ENCRYPT`, `AES_DECRYPT`, `COMPRESS`, `UNCOMPRESS` | the text, in steps; `cfb1` enciphers eight blocks for each byte | |
| `AES_*` with `pbkdf2_hmac` | 65,535 rounds at most | |

## Tests

`pnpm test:mysql`. The control plane's are in `mysql-control/tests/`: `api.rs` (`/v1/mysql`),
`sql.rs` (clients and the console on the real engine), `cluster.rs` (two nodes), `nodes.rs` (three nodes that
freeze, leave and die under many clients, whose every answer is checked afterwards), `going.rs` (what clients hear of
a node that stops) and `idle.rs` (what an unused database costs).

The engine's are in `mysql-engine/tests/`:

- `damage.rs`: every index agrees with its table, through cascades, triggers, one table by two names, and random
  writes (`ROLL_SEEDS=1..500` for more of them than the twelve a run has).
- `answers.rs`: an answer is the same by an index and without, in one snapshot, and while others write and alter.
- `online.rs`: ALTER TABLE beside writers, what its clauses may ask for, and an ALTER that never ended.
- `kept.rs`: every way to keep rows, and that what is there of them is what is counted.
- `node.rs`: what one statement takes of the node's memory and threads. In a release build, one test at a time.
- `large_rows.rs`: rows of many megabytes, by every way a statement writes them, and what they take beside themselves.
- `deep.rs`: everything that nests, as deep as it goes and beyond, in every statement that computes, keeps or explains it.
  The gate runs it and others a second time with `ROLL_STACK=tight`. Never give the tests larger stacks
  (`RUST_MIN_STACK`): that hides what they look for.
- `compat.rs`: the answers recorded from the real server. `engine.rs`, `programs.rs`, `partitions.rs`, `load.rs`: the rest.
