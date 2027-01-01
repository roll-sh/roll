# roll mysql's users and privileges

MySQL's own model, as 8.4 has it: users and roles, GRANT and REVOKE at every level, partial revokes,
definers. The code is `crates/mysql-engine/src/access/`. What a real 8.4.13 answers is recorded in
`crates/mysql-engine/tests/access/*.txt` and played against roll by the tests there.
`differs.txt` lists each line that roll answers otherwise.

## Two kinds of users

| | Made by | Its name and password | What it may do |
| --- | --- | --- | --- |
| **A user of the API** (managed) | `/v1/mysql`, the dashboard, `roll mysql` | only changed there | what `full` or `read_only` gives, and what GRANT and REVOKE change of it since |
| **A user made in SQL** | `CREATE USER` | `ALTER USER`, `RENAME USER`, `DROP USER` | what it was granted |

- A user of the API is `name@%`. `ALTER USER … IDENTIFIED BY`, `SET PASSWORD`, `DROP USER`, `RENAME USER`
  and a change of its login options answer 1396 and say where to do it.
- `roll@%` is in every database: requests over the HTTP API run as it, and so does what they make.
  Nobody logs in as it, and nobody can make a user called `roll`.
- Roles are accounts, as in MySQL. A role has no password.

Who may make a user with full access over the API has full rights in the database: [who may do what](../mysql/http-api.md#who-may-do-what).

## Where what is

| What | Where | Why there |
| --- | --- | --- |
| Accounts, grants, roles, `partial_revokes`, `mandatory_roles`, `activate_all_roles_on_login` | the database's own store, one entry an account | views and routines run as their definers in a branch and after a restore too |
| What checks a password, by the account's id | the control plane's catalog, **and nowhere else** | a wrong password is refused without waking the database, and no copy, branch or old state of the data has a password in it |
| Users of the API | the control plane's catalog | they are made without waking the database |

The engine asks for the second and third through `mysql_engine::Directory`.

**Branches** have the accounts and privileges of their parent and none of its passwords: nobody logs in
as one until `ALTER USER … IDENTIFIED BY` gives it a password. **A restore** has the accounts and
privileges of then and today's passwords: a password that was replaced because it leaked doesn't come
back. An account made since has a record and no account, so nobody gets in; one dropped since has an
account and no record, so nobody gets in either.

## Logging in

1. `mysql-server` finds the user's records in the control plane's catalog: for a name the user of the
   API and those made in SQL, one a host. `LoginRecord::choose` takes the narrowest host that fits the
   client's address, in MySQL's order: an address, networks (`/16` before `/8`), masks written out, patterns by
   their beginning, and last everybody: `0.0.0.0/0`, then `%`. (With `0.0.0.0/0` nobody gets into MySQL itself; here it is
   everybody, as it says.) No name is looked up: `localhost` is a client on the same machine.
2. It checks the password in the one fast exchange of `caching_sha2_password`. An unknown user, a
   wrong host, a missing or wrong password and a locked account look the same.
3. The engine gets `Access::Account { host, id }`. It looks the account up again and refuses one that is
   gone (1045), locked (3118) or expired (1862). So a record that is out of date can keep somebody
   out, and never let somebody in.

A session looks at the accounts' version before each statement: a GRANT, REVOKE, DROP or a role's
change counts for the next statement of everybody. That is sooner than MySQL, where global privileges
wait for the next connection.

**Connections that end:**

- `DROP USER` and `ACCOUNT LOCK` end the account's sessions that are awake, at once. One asleep is
  refused when it wakes. (MySQL leaves both open.)
- Deleting a user, or giving one another password, through the API: the control plane calls
  `Node::disconnect_account(db, user, id)`, which leaves those of the same name at another host alone, and for a
  user of the API `Engine::users_changed()` if the database is loaded.
- **A password that leaked** (`Mysql::revoke_leaked`): it is replaced, and the node that serves the database is told
  to end its connections, whichever node heard of the leak. No lease is taken for a database nobody uses.
- **A new password ends the connections of the old one**, whichever way it was changed: the API, as
  [http-api.md](../mysql/http-api.md) says, or `ALTER USER`. (MySQL leaves them open.) A leaked password is
  the usual reason to change one. The node that serves the database closes them; a session asleep, there or
  on another node, is compared with today's password when it wakes, and refused. The connection that changed
  its own user's password stays, awake or asleep (`Session::new_password`).

## Passwords

roll keeps `SHA256(SHA256(password))` and nothing else. It is never shown, logged or returned:
`mysql.user.authentication_string` is empty, `SHOW CREATE USER` has no `AS '…'`, and its `Debug` is a
dot.

It isn't the password, and doesn't log anybody in by itself: a login proves `SHA256(password)`, which
can't be had from it. There are two reasons to keep it secret:

- It is fast to compute, so whoever has it can try billions of passwords a second on it. That is
  nothing against the 170 random bits of roll's own passwords, and enough for one a person thought of.
- With it and one login seen on the wire, `SHA256(password)` follows, and with that anybody can log in.

**The password before this one** is kept beside it in the same way (`old_verifier`), so that an application that goes on with it isn't taken for
somebody who guesses (docs/mysql/README.md, "Wrong passwords"). It lets nobody in: a login with it hears the same 1045, after the same work. It's never
shown or logged either, no branch has it, and it isn't a second password as MySQL's `RETAIN CURRENT PASSWORD` makes one.

- Only the last one before this, whichever way it was replaced. It's gone a week after somebody tried it last (`old_ms`, written every six hours at most), and
  deleted within the hour after that. It goes at once with its user, and when the user's password is taken away.
  Whoever wants it forgotten at once changes the password a second time.
- Somebody who guesses and hits it can notice that, as it costs no try. They need as many tries for it as for any other, and don't get in.
- One that leaked isn't kept, neither as the one that was replaced nor where it was somebody's old one.

So a password given in SQL has to be worth trying: `access/password.rs` refuses, with MySQL's 1819,

- fewer than 12 characters, or more than 256;
- fewer than 20 of only one or two kinds (lower case, upper case, digits, others);
- one with fewer than six different characters, with the user's name in it, or that is a word guessers
  begin with (`Password-2026`);
- under 20 characters, one word with digits and signs around it (`Summer-2026!`, and `B3rl1n-2026!!`, as `3` is read as `e`
  there). The word is small, in capitals or with a capital first, and two small ones written together are one too. A second word
  apart from the first is enough: `summer-budapest-26`. Of random passwords this refuses 1 in 2,000 to 1 in 300 with 12 characters, the more signs the more, and 1 in 4,000 or fewer with 16.

This is asked when a password is set in SQL. Those the API makes, and those that users have, aren't looked at.

`IDENTIFIED WITH … AS 'hash'`, `RANDOM PASSWORD`, a second password (`RETAIN CURRENT PASSWORD`), more than
one factor and other plugins are refused by name. A user made without a password exists, for a definer
or a role, and nobody logs in as it. MySQL would let anybody in.

## Who decides

`Rights::allow` has every kind of statement in one `match` without a "rest": a kind that is new in the
parser doesn't compile until somebody says what it needs, and a test says one of each kind as a user
who may do nothing. It runs first, so a refusal doesn't tell whether a table is there. What a query
names is asked about by the binder, with the same `Rights`, before the table is looked up, and
column by column where the user has no more. That goes for the tables of INSERT, UPDATE and DELETE too:
`Named` (below) is for definitions, `LOCK TABLES` and the like, and the binder asks where it finds the
table.

- **A name is made whole once.** `t` may be a table of the current database, or of the one its trigger or
  foreign key is in. `Rights::allow` says which it is, asks about that one, and answers the names it
  asked about (`access/named.rs`); locks and changes take a name from there and nowhere else. One that
  nobody asked about is an error.
- **Rights belong to names**, not to tables. A statement that waited for a lock acts on whatever has the
  name when its turn comes, though another table had it when it was asked for: who may read `a` reads what
  was `b` after `RENAME TABLE a TO c, b TO a`. A MySQL 8.4 does the same, for SELECT and UPDATE. So a
  rename or a swap is also a grant, and needs ALTER and DROP on the old name and CREATE and INSERT on the new.
- **A temporary table** is its session's, and gives no right to the table that everybody calls so: GRANT,
  RENAME, CREATE VIEW and all else that acts on the shared one asks for grants on that. A view, a
  foreign key and the lists never mean a session's own table.
- **A table's definition** (defaults, generated columns, CHECK) is evaluated by whoever writes a row, so it
  has nothing of a writer's session but what the server allows there: no stored functions, variables,
  subqueries, `SLEEP` or locks (3770, 3763, 3814 and their like). Each kind of expression is allowed or
  refused by name, and of functions those that are always the same are allowed and the others listed
  (`bind/rules.rs`): a new one that isn't always the same is refused until somebody lists it.
- **A view** is read with its definer's rights (its account's grants and default roles), or the
  reader's with `SQL SECURITY INVOKER`. EXPLAIN of a view asks for SHOW VIEW and for all that is behind
  it.
- **A change through a view** is asked about twice: of the user, on the view and its columns, and of the
  view's definer, on the table and the columns behind them (and so on for a view of a view).
- **Stored programs** run with their definer's rights, or the caller's with `SQL SECURITY INVOKER`;
  triggers always with their definer's, who needs TRIGGER on the table whenever one fires, and rights on a
  column of OLD or NEW wherever a statement names it: the binder asks there, so there is no list of
  places that could miss one. In a view it is the view's definer who calls a function. Who
  makes a routine may call and change it, and what was granted on it goes when it is dropped.
- `DEFINER = somebody else` asks for SET_ANY_DEFINER. An account that a view or program runs as is made,
  dropped or renamed only by who has ALLOW_NONEXISTENT_DEFINER (4006), with a warning.
- **A role is an account, not a name**: a grant of one keeps its id, and the next of that name isn't granted.
- **roll's own user** is in no account statement, neither changed nor given as a role.
- **A request that only reads** (`Access::ReadOnly`) writes nothing at all, through a view's function
  either, nor a setting: `Session::may_write` says no whoever's rights are at work. It sees and ends no
  other request, though all of them are the user `roll`.
- **Lists** (`SHOW`, information_schema, `mysql.*`) have what the user may see and no more. `SHOW DATABASES`
  leaves `mysql` out for everybody, though it can be read: `mysqldump --all-databases` takes what is
  listed, and a server the dump is loaded into would lose its own accounts to ones without passwords.
- **Nobody gives more than they have**: GRANT asks for the privilege WITH GRANT OPTION at that level, and
  a schema that is closed to the giver by a partial revoke stays closed to who receives it.

## What a customer has

`full`, which the first user has, is every privilege but these. Each is refused with what a managed
MySQL says:

| Not there | Statement | Answer |
| --- | --- | --- |
| FILE | `SELECT … INTO OUTFILE`, `LOAD DATA INFILE`, `DATA DIRECTORY` | 1227, 1045 |
| SHUTDOWN, SUPER, SYSTEM_VARIABLES_ADMIN | `SHUTDOWN`, `SET GLOBAL`, `SET PERSIST` | 1227 |
| REPLICATION SLAVE, the binlog's | `SHOW REPLICAS`, `SHOW BINLOG EVENTS` | 1227 |
| CREATE TABLESPACE, CLONE_ADMIN and the like | their statements | 1227, 1235 |
| SYSTEM_USER | changing an account that has it | 1227 |

So `GRANT ALL ON *.* TO x` answers 1045, as it does on every managed MySQL: `` GRANT ALL ON `%`.* TO x ``
or ALL on a schema works. The three settings about accounts can be set by who has ROLE_ADMIN.

Whoever has CREATE USER can give any user made in SQL a new password, and so become it, as in MySQL.
Users of the API are safe from that.

## What differs from MySQL

- **What is kept for administrators.** MySQL lets one more in for `CONNECTION_ADMIN` when all connections are taken. Here the last
  hundredth of a database's connections (10 of 1,000) and 8 MB of memory beyond its own are for the users the API made, whatever
  those may do. So whoever fills the database with a user made in SQL doesn't keep its owner out (1040, 1041): they log in, see
  who it is (`SHOW PROCESSLIST`; the one with `FULL` may find no room for long texts), and drop them. A user of the API can still take all there is. Then the way is the API, the
  dashboard or `roll mysql` ([http-api.md](../mysql/http-api.md), "Users"), which need no connection.
- Changes count at once, and dropping or locking ends connections (above).
- Who granted what and when isn't kept: `Grantor` is empty, `Timestamp` is 1970.
- Refused, by name: anonymous users, proxy users, limits per hour, password history and reuse,
  `FAILED_LOGIN_ATTEMPTS`, `REQUIRE X509` and certificates' subjects, `GRANT … AS`.
- At most 1,000 accounts in a database, and 1 MiB of grants for one.

## What each part does

**`wire` (mysql-server)**

- `Catalog::lookup(db, user)` answers all records of that name (`Known`), and `LoginRecord::choose` picks by
  the client's address (from the PROXY header, where there is one). Asked again whenever a session wakes:
  it has to be the same account with the same password.
- A record whose verifier is none, or that is locked, is a wrong password. `require_tls` on a plain
  connection too. `max_connections` is for that account on one node (1226), 0 for no limit of its own. A
  connection whose database moves takes its place along: it isn't refused in the middle of its work.
- `Catalog::payer` is asked once the password was right, when a session wakes, and every 30 s while a database is in
  use without a break. A wrong password costs one look at the logins.
- Carry `host` and `id` (`Start`, `Resume`) to `Access::Account`, for users of the API with
  `host: "%"` and `id: created_ms`. `Access::Full` and `ReadOnly` are only for roll's own requests.
- `Options::directory` is the control plane's, made for that database.
- A user's name may have a dot in it: take what follows the last one for a database only when it looks
  like an id (`my-`, then small letters and digits).

**`control` (mysql-control)**

- A table of records: database, `id`, user, host, verifier, locked, `require_tls`, `max_connections`. `Directory::put`
  replaces what has the same `id` or the same user and host, and keeps the verifier for
  `Verifier::Unchanged`. A branch starts without records. A restore keeps them. Deleting the database
  deletes them.
- `Directory::managed` is the list of the API's users with `created_ms`. A branch's has its parent's too,
  as they were made there, though nobody logs in as them (no password, not in the API's list): a view
  that one of them made is read as that user.
- `name: "roll"` is refused, and a name that a user or a role made in SQL has at `%` is `exists`. The database is
  asked: a branch has its parent's accounts, and roles have no login.
- A user made in SQL is changed and deleted in the database, as `ALTER USER` and `DROP USER` do it. A login whose
  account isn't there (a restore went back to before it) goes with the first of the two.
- `/query` connects as `ROLL` with `Access::Full`, `Access::Data` (it writes, and changes no accounts) or
  `Access::ReadOnly`. What a `Data` request makes runs as `roll` and can't be given another definer (1227), and
  a stored program that runs as `roll` changes no accounts, whoever calls it: nobody leaves one behind for
  somebody who may do more.
- After a user is made or deleted: `Engine::users_changed()` where the database is loaded, and
  `disconnect` for a deleted one.
- docs/mysql/README.md and http-api.md say that `CREATE USER` is refused: that goes with this.
