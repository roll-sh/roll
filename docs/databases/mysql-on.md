# Switching roll mysql on

The steps for the day, in their order, each with its check and its way back. **None of it is done.** What must be true
before is in [switching-on.md](switching-on.md). It follows [sqlite-on.md](sqlite-on.md), and says only what is different here.

What is prepared, and does nothing until somebody applies it (a merge doesn't: the pipeline touches neither the stacks nor DNS):

- `deploy/cloud/aws/roll-cloud.yaml`: the parameter `Mysql` (`false` by default) adds `mysql` to `ROLL_PRODUCTS` and opens port 3306.
  `MysqlTrial` (`true` by default) leaves roll mysql to roll's admins until it's `false`. With `Mysql=false` the template makes
  exactly what it made before.
- `deploy/cloud/aws/roll-alerts.yaml`: the alarms, with `Databases=true`.
- `deploy/cloud/cloudflare/zones.json`: the record `*.mysql.us-east-1.roll.sh`.

## To decide first

1. **After roll sqlite's trial, or before it.** Proposed: after. Then the nodes are large already, the certificate is there, and the
   day has one new thing in it: the port. Nothing here depends on roll sqlite, though.
2. **A port that the whole internet can reach.** 3306 is among the first that scanners try. Everything up to the password is
   what the security review looks at first (below).
3. **Larger instances**, if roll sqlite didn't bring them: about twice the price ("What it costs").
4. **When it opens to everybody.** Steps 1 to 4 are a trial with our own databases. Step 5 is a decision of its own.

## What the stack needs

| Line in `roll-cloud.yaml` | Why |
| --- | --- |
| Parameters `Mysql`, `MysqlTrial`; conditions `HasMysql`, `TriesMysql` | the switch |
| Rule `MysqlNeedsLargeNodes` | rolld doesn't start with roll mysql on less than 8 GB, and then no node does |
| `LoadBalancerSecurityGroup`: 3306 from everywhere | clients |
| `NodeSecurityGroup`: 3306 from the load balancer alone | nobody reaches a node past it |
| `Tg3306`, and its place in the Auto Scaling group's `TargetGroupARNs` | instances are the targets. The health check is the other ports': `GET :7070/healthz` |
| `Listener3306` | plain TCP: MySQL turns to TLS inside its protocol, on the node. Idle connections live an hour, as on the other ports |
| `PortMappings`: 3306 | host networking: the instance's port |
| `ROLL_SWAP_SHARE`: `ROLL_EDGE_MYSQL=0.0.0.0:3306` | **without it a node listens on any free port instead, and nobody finds it** (`listen.rs`, `reserve`) |
| `ROLL_PRODUCTS`: `mysql`, and `ROLL_MYSQL_TRIAL` | the product, for roll's admins alone |

And values, not lines: the larger instances, `NodeMemory=6144`, `MaxInstances=8` (step 1), and `HealthCheckResetsPerHost=1100` (step 3).

Not needed:

- **A rule of the bucket.** roll mysql and the log send each object in one request ([production-bucket.md](production-bucket.md)).
- **A right of the nodes' role.** Everything is under `dblog/` in the bucket they have.
- **A certificate of its own.** `*.mysql.…` is on roll sqlite's.
- **Limits.** What an account may have is in the code (README.md, "What an account may have"): 10 databases and 500 MB on the free plan.

**Memory on a node of 8 GB**, all of it bounds that hold whatever clients ask (`Room` in `rolld/src/databases.rs`):

| roll mysql's | | Beside it |
| --- | ---: | --- |
| commands, statements and sessions in use | 500 MB; an account 125, a database 96 | |
| sessions asleep | 125 MB | |
| blocks read lately | 166 MB | |
| commits that aren't in tables yet | 166 MB | |
| writing tables | 250 MB | |
| **together** | **1.2 GB** | roll sqlite 1.8 GB, if it's on, and the rest (5 GB with both) for the other products, the log and the kernel |

Nothing is taken in advance: a node on which nobody uses it holds none of this. On its disk of 30 GB roll mysql takes up to 12 GB: 2 of blocks,
4 of large transactions, 4 of sorts and temporary tables, 2 of cursors.

### What else would come along

Main's template is ahead of the live one. An update from main's would bring these too, by no parameter. Listed with
`compare.py` against main's template as it was on 15 December, which isn't the live one: do it again with the live one on the day.

| What | Whose |
| --- | --- |
| Previews built once on the fleet: `ROLL_CODE_FARGATE_BUILDS`, `ROLL_PREVIEWS_IMAGES_MAX_GB`, two labels of the preview task, a rule of the bucket | previews; to go live on a day of its own (decided 2026-12-28) |
| The bucket's rule `sqlite-uploads-1-day` | roll sqlite, step 1 there |
| Two empty secrets for roll CI, and the execution role's right to read them | roll CI |
| The deploy role may read the fleet builder's push key | deploys |
| The dashboard's container has 60 s to stop instead of 30 | deploys |

So the update isn't made from main's, but from the live template with roll mysql's part added.

## 0. Before: nothing changes yet

All of [sqlite-on.md](sqlite-on.md), step 0, with these differences:

- **The release on every node knows `ROLL_MYSQL_TRIAL`** (#3319 or later) **and `MysqlNoMemory`** (the metrics of this page; with 1030 in `MysqlFailed`, and without what a client raises itself).
- No owner is called `mysql`: `https://roll.sh/mysql` is a 404.
- `nodes` there, with `mysql` for `sqlite`:

  ```sh
  nodes() {
    for i in $(seq 40); do curl -s -m 5 https://api.roll.sh/v1/info; echo; done \
      | jq -r '[.node, .commit[0:10], "trial: \(.trial)", "mysql for everybody: \(.products | index("mysql") != null)"] | join("  ")' | sort | uniq -c
  }
  ```
- The template: as there, with one more part on top.

  ```sh
  aws cloudformation get-template --region us-east-1 --stack-name roll-cloud --template-stage Original \
    --query TemplateBody --output text > live.yaml
  cp live.yaml trial.yaml
  git log --format=%h -1 --diff-filter=A -- docs/databases/mysql-on.md     # <c>: the merge that brought this page
  git diff <c>^ <c> -- deploy/cloud/aws/roll-cloud.yaml | patch trial.yaml
  ```

  If the text has `?` where there was another character, take the template as it was uploaded (deploy/cloud/README.md, "Deploy status").
  Tried on a stand-in for the live one, `patch` put in the security groups, target group and listener by itself and refused the pieces whose
  neighbours aren't live: the parameters, the rule, the conditions, the port mapping, `ROLL_SWAP_SHARE`, `ROLL_PRODUCTS` and the trial. Put
  those in by hand, as main's has them. **Then these two decide whether it's right**, with the live stack's parameters
  (those that aren't given have their defaults):

  ```sh
  deploy/cloud/aws/compare.py live.yaml trial.yaml Apps=true               # nothing differs
  deploy/cloud/aws/compare.py live.yaml trial.yaml Apps=true Mysql=true    # 9 differences
  ```

  The nine: the listener, the target group and its place at the Auto Scaling group, a line in each of two security groups, and in the node's task
  the port mapping, `ROLL_MYSQL_TRIAL`, and other values of `ROLL_PRODUCTS` and `ROLL_SWAP_SHARE`. `cfn-lint trial.yaml` finds nothing.

Then pause deploys: `gh workflow disable deploy.yml`.

## 1. Larger nodes

If roll sqlite's step 1 was done, there is nothing to do here. Otherwise it's that step, without the bucket's rule: `update $LARGE`, with
its checks and its way back. An hour with every alarm OK before step 3.

## 2. The DNS record

As [there](sqlite-on.md#2-the-dns-record). Expected is `+ *.mysql.us-east-1.roll.sh`. Check: `dig +short anything.mysql.us-east-1.roll.sh`
answers what `origin.us-east-1.roll.sh` does. It does no harm while roll mysql is off: nothing listens on 3306.

## 3. The switch, for roll's admins

`update` is the function of [sqlite-on.md](sqlite-on.md#1-the-buckets-rule-and-larger-nodes), with this `trial.yaml`.

```sh
update Mysql=true HealthCheckResetsPerHost=1100 --no-execute-changeset
update Mysql=true HealthCheckResetsPerHost=1100
```

The second value: an instance without a node resets the health checks of each target group, some 108 a minute (970 to 975 with nine, measured in
November). A tenth makes about 1,080 of it, and the alarm `tcp-resets`, which rolls deploys back, leaves out 1,000 for each such instance.
**Both 1,080 and 1,100 are calculated, not measured**: check 9 compares them with the real number in the first hour.

**Read the change set before the second command.** Expected:

| Resource | Change |
| --- | --- |
| `Tg3306`, `Listener3306` | added |
| `LoadBalancerSecurityGroup`, `NodeSecurityGroup`, `AutoScalingGroup`, `ResetsAlarm` | modified, `Replacement: False` |
| `NodeTask` | `Replacement: True`: a new revision |
| `NodeService`, `CanaryService` | modified: they name the revision |

**If it lists anything else, stop.** The nodes are then replaced one at a time, without a canary. Until a node is new, a connection to 3306 that
reaches it is refused.

Checks, in this order:

1. `nodes`: a line for every node, each with `trial: ["mysql"]` (beside `sqlite`, if that is tried out too) and `mysql for everybody: false`. **If
   one says `true`, everybody who reaches it has it: go back.**
2. The port and the certificate. With roll sqlite on the certificate is there already; otherwise it takes some minutes.

   ```sh
   openssl s_client -starttls mysql -connect x.mysql.us-east-1.roll.sh:3306 -servername x.mysql.us-east-1.roll.sh </dev/null 2>/dev/null \
     | openssl x509 -noout -ext subjectAltName -enddate
   ```
3. Every node answers on 3306, not only the first: the target group has as many healthy targets as there are nodes
   (`deploy/cloud/deploy.sh diagnose 1` lists `HealthyHostCount` by target group), and 20 connections in a row work.
4. Without TLS nobody gets in: `mysql --ssl-mode=DISABLED -h x.mysql.us-east-1.roll.sh -u app.my-x -p` says 3159.
5. Somebody who isn't roll's admin has nothing of it: signed in as such a person, neither the Add menu nor ⌘K shows it, and `/v1/mysql` is a 404.
6. As an admin, a database of our own, in a project that only admins are in:

   ```sh
   roll mysql create switch-test        # prints DATABASE_URL, whose parts the client wants one by one
   mysql -h my-….mysql.us-east-1.roll.sh -u app -p --ssl-mode=VERIFY_IDENTITY app \
     -e "CREATE TABLE t (a INT PRIMARY KEY); INSERT INTO t VALUES (41), (1); SELECT SUM(a) FROM t"    # 42
   ```
7. The same `SELECT` after a minute without use: it wakes. In the log `mysql: database unloaded`, then `mysql: database loaded`. Then
   `roll mysql restore switch-test --at 1m`, and `roll mysql delete switch-test --forever`.
8. The alarms: `Databases=true` for the stack `roll-alerts` (deploy/cloud/README.md, "Alerts").
9. **In the first hour, the 1,100.** This update leaves instances without a node for some minutes. `deploy/cloud/deploy.sh diagnose 1` shows for these the resets of
   the targets and of the load balancer (`TCP_Target_Reset_Count` and `TCP_ELB_Reset_Count`, together) and `UnHealthyHostCount` by target group, of which port 8443's counts: divide the first by the second, in minutes
   in which the second doesn't change. If that is over 1,100, `update HealthCheckResetsPerHost=<the number, rounded up to the next 50>`, which changes the alarm alone. Do it
   before deploys are turned on again: too small a number rolls a good deploy back. Much too large a one hides real resets. Write the number into the template's comment.

**Back, at any time:** `update Mysql=false HealthCheckResetsPerHost=1000`. See "Going back".

## 4. The trial

All databases of the trial are in **one project whose members are all roll's admins**.

### The first hours

| Look at | Good | Bad, and then |
| --- | --- | --- |
| `StoreWait` (commits that wait for S3) | some milliseconds | over 10,000: this node can't store. All nodes: S3. One: replace it |
| `MysqlNoPlace` (1040), `MysqlNoMemory` (1041) | 0, but for what we fill on purpose | with `MysqlMemory` under 50 it's one database or account at its own bound. From 50 on it may be the node, which refuses whoever holds much then, and from 75 nearly everybody: go back if it's not us. Between 30 and 50 it may be too, when somebody asks for some 100 MB at once. The alarm is at 40 |
| `MysqlFailed` (1105, 1030) | 0 | the system database or S3 didn't answer; the log has the reason |
| `MysqlUnflushed` | up to 50 | from 75 on commits wait, and are refused after 30 s. The alarm is at 60. Nobody has measured where a node settles that writes a lot and is well: if it's above 60, move the alarm |
| `LeaseTakeovers`, `HandoffFailures` | 0, through deploys too | a node died or let go badly: `deploy/cloud/deploy.sh diagnose 1` |
| Pauses: the log's `mysql: a move held a database's clients up` | only in a deploy, up to about 3,000 ms | at other times: why did a database move? |
| `mysql: database loaded`, `ms` | up to about 100 ms: three round trips to S3 are in it | several hundred: S3 or the system database is slow |
| The node's memory, `MemoryUtilization` of the service `rolld` | as before, and `MysqlOpen` × some MB | over 100 (6 GB): go back |
| `mysql: a database is let go`, `what is stored of it is damaged` | none | the second is an incident ([garbage.md](garbage.md)) |
| `Latency` p99 of the other products | as before | the system database's connections: [sqlite-on.md](sqlite-on.md), step 4.3 |

The metrics are in the namespace `RollCloud` with `service` = `rolld`, once a minute from each node (README.md, "What to watch"). The lines, in
CloudWatch's Logs Insights on `/roll-cloud/nodes`:

```
fields @timestamp, @logStream, msg, db, ms, connections | filter msg like /^mysql: / and not (msg = "mysql: database unloaded") | sort @timestamp desc | limit 200
```

**Pauses as a client has them** say more than any of these. The fleet test's own client writes a row every 25 ms, each a transaction over two tables that it sends again
until it's confirmed, and says how long each took. Make the tables first; what it prints here are errors and what took over 100 ms:

```sh
roll mysql query switch-test "CREATE TABLE a (id BIGINT PRIMARY KEY, v TEXT NOT NULL)"
roll mysql query switch-test "CREATE TABLE b (id BIGINT NOT NULL, v TEXT NOT NULL)"
docker run --rm --init -w /work -e HOST -e USER_NAME=app -e PASSWORD -e PATIENCE_MS=15000 \
  -v "$PWD/crates/rolld/tests/fleet_e2e/mysql:/here:ro" -v /etc/ssl/certs/ca-certificates.crt:/ca.crt:ro node:22-alpine \
  sh -c "cp /here/pool.mjs . && npm install --silent --no-audit --no-fund mysql2@3 >&2 && exec node pool.mjs" | tee -i all.txt | awk '$1 != "ack" || $3 > 100'
```

`HOST` and `PASSWORD` are taken from the environment, so neither is in a command line. Ctrl-C ends it. Afterwards both tables have as many rows as
`all.txt` has lines with `ack`, or one more: the one that was on its way.
It costs about 20 uploads a second while it runs: some $0.36 an hour. Run it for minutes, not for days.

### In the first days

1. Turn deploys on again, `gh workflow enable deploy.yml`, and watch the first with that client running. Expected: no row that was confirmed and is gone, and pauses
   of up to about 3 seconds. On the fleet test's stack a node's swap took 1.9 to 17.5 s.
2. The system database's connections, as in [sqlite-on.md](sqlite-on.md), step 4.3. roll mysql looks a password up at each login and each time a session wakes,
   and not for each statement.
   Measure what many sleeping connections of **one** database do that all ask at once, 1,000 say: they are looked up one after the other, some five questions each
   (reckoned: 5 s at 1 ms a question). Whoever waits 10 s is told to try again (1105). If that comes near, who pays is to be asked once for all of them, or they may wait longer.
3. A node taken out while the client writes (`aws ecs stop-task` for one task): the pause, and the counts of both tables.
4. The nodes' memory and the bill of the bucket after a week.

**Back** is as in step 3, and touches nobody but us.

### Clients that share an address

A login's limits count by address, as nobody knows yet who it is: 64 places for one IPv4 address (or one IPv6 /64), and one of them at a time has its user
looked up. Offices, and other clouds behind a NAT, share an address today. That is enough for them as long as a login takes well under a second: the others
wait for a place, up to 10 s.

- **Apps on roll have an address each today**, by the code: each instance is a Fargate task with a public IP of its own (`ROLL_APPS_FARGATE_PUBLIC_IP=1`), and
  there is no NAT gateway.
- **The day roll apps gets fixed outgoing addresses** (docs/apps/README.md plans a NAT gateway with Elastic IPs), all apps of a region share a few. Before that day roll mysql
  has to know those addresses: more places for them, counted by database and not by address. Otherwise one customer's app that connects a lot, or
  tries wrong passwords, keeps all others' waiting. Nothing in the code does that yet.

## 5. Open to everybody

A decision of its own, by the numbers of step 4. Before it: the review's findings are done, a test holds that a release reads
what the next one stored ([switching-on.md](switching-on.md), "Before they open to everybody"), and tokens with `*` are announced (there, "Who can reach them from
that day").

```sh
update MysqlTrial=false
```

Checks: `nodes` says `mysql for everybody: true` for every node; a person who isn't an admin makes a database in a project of theirs, and a
second person who isn't in it can't see it. Afterwards, as [there](sqlite-on.md#5-open-to-everybody): the documents that say it isn't on roll.sh
(`docs/mysql/README.md`, `docs/cloud/README.md`, which also counts nine ports), and both `UNRELEASED` lists.

## Going back

| From | Back | Databases made meanwhile |
| --- | --- | --- |
| 1, larger nodes | no hurry: they run everything. [As there](sqlite-on.md#1-the-buckets-rule-and-larger-nodes) | there are none |
| 2, DNS | the line out of `zones.json`, and apply. It may as well stay | there are none |
| 3 and 4, the trial | `update Mysql=false HealthCheckResetsPerHost=1000`: nodes are replaced one at a time, then the listener and the target group go | kept, and nobody reaches them, admins neither: 3306 refuses, `/v1/mysql` is a 404 |
| 5, open | first `update MysqlTrial=true` | kept. In the dashboard and the API only admins reach them, and nobody makes new ones. **Their applications go on**: a password still works |
| 5, and it has to stop | `update Mysql=false …` as above | kept. **Every application that uses one stands still until it's on again**: for an emergency only |

**While it's off** nothing is deleted, purged, collected or billed, and history doesn't get shorter: all that goes on when it's on again. What is stored goes on
costing. Cards stay on their projects. Services of roll apps that are linked to one keep a `DATABASE_URL` that leads nowhere.

**To get data out before it's switched off**: `mysqldump`, with the database's host, user and password. With roll mysql off there is no other way than to switch it on.

**Going back to an older build:**

- **`update Mysql=false` first, always, and only then a build that doesn't know `ROLL_MYSQL_TRIAL`** (before #3319): with `mysql` still in `ROLL_PRODUCTS` it
  opens roll mysql to everybody. That holds for `deploy/cloud/deploy.sh rollback` too.
- **Never to a build before #3313** once a project has a card of a database ([switching-on.md](switching-on.md)).
- **Nothing holds yet that an older build can read what a newer one stored.** In every deploy it has to, for some minutes: databases move between
  nodes of both. A test of it is a condition of step 5 ([switching-on.md](switching-on.md), "Before they open to everybody"). Until then a change of what
  is stored is a reason not to roll back, and our trial's databases hold nothing we need.

## What it costs a month

us-east-1. The instances are Amazon's list on 2026-12-28 (sqlite-on.md), S3's prices are README.md's. **What is marked "from memory" wasn't looked up**: check it
against Amazon's list before anybody decides by it.

| | Idle, nobody uses it | A small database in use: 10 GB, a commit a second for 8 hours a day | A node that commits without a break |
| --- | ---: | ---: | ---: |
| Larger instances, 3 × t4g.large for 3 × t4g.medium | +$73.58, once for both databases | the same | the same |
| Uploads: $5 a million | $0 | 0.86 million: $4.32 | at most 20 a second: $263, whatever the traffic |
| Stored: $0.023 a GB, about twice the data with history | what is stored | $0.46 | by the data |
| Old versions the bucket keeps for 35 days | $0 | $0.027 for each GB rewritten | by what is rewritten |
| Listener and target group | $0: only the traffic counts | cents (from memory) | some $4 for each GB an hour on average (from memory) |
| Data out to the internet | $0 | $0.09 a GB (from memory) | $0.09 a GB (from memory) |
| Leases (DynamoDB) | $0: a node renews all of its leases in one write | $0 | $0 |
| 8 metrics, 6 alarms, their log lines | some $3 (from memory) | the same | the same |
| **Together** | **some $77, or $3 if roll sqlite brought the nodes** (the $3 from memory) | **some $5 more** | **some $263 more, for each such node** |

A database that nobody uses costs what it stores. Nothing is charged to anybody until there are prices ([README.md](README.md), "Bills and the spend cap").

## For the security review

For reviewers who haven't built it. The crates are in [docs/mysql](../mysql/README.md#how-its-put-together), users and rights in
[mysql-users.md](mysql-users.md), and what a node gives away [there](../mysql/README.md#what-a-node-gives-away). Each line is a question to answer by trying, on the final
commit. "Meant" is what the authors believe.

**A. Before a password.** Everybody on the internet. Code: `mysql-server/src/{login,logins,io}.rs`, `mysql-proto/src/{handshake,auth,packet,wire}.rs`, `rolld/src/edge.rs`.

| Question | Meant |
| --- | --- |
| How much memory, how many tasks and descriptors can somebody without a password hold? | 1,024 logins at once, 64 from one network (IPv4 address, IPv6 /64), 10 s each. What they say over 4 KB has 16 MB for all together; a TLS handshake that stops half way holds up to 70 KB beside that. One more ends the oldest (docs/mysql/README.md, "Before a password is checked") |
| Is anything that a client says (lengths, counts, compressed sizes) used before it's bounded? | nothing sizes memory by what a peer says |
| Does the answer, or the time it takes, tell whether a database or a user exists? | one answer for all, the same work for all |
| Can a password be guessed? How fast, and does it cost the system database? | roll's have 170 bits; those made in SQL have rules. Each try is one lookup in the catalog. **Nothing slows down tries but the bounds above** |
| Does anything get in without TLS, or ask for a password before it? | 3159 before any password |
| Does a name that TLS gave (SNI) and one in the user (`app.my-…`) contradict each other? | the user's wins; the password is checked against that database |
| Is the client's address the client's own? | it's from the load balancer's PROXY header. Who else can send one to 3306 on a node? |
| Does a wrong password wake a database or take a lease? | neither |

**B. Between tenants.** Code: `mysql-control/src/{engine,cluster}.rs`, `mysql-server/src/{node,peers}.rs`, `crates/budget`, `crates/kv-store`, `crates/tenant-log`.

| Question | Meant |
| --- | --- |
| Can a session read or write another database's data, by any name, id, branch, restore or cache? | a database is a tenant of the store; keys, blocks and files on disk are by tenant |
| Do blocks in memory and on the node's disk (`mysql-cache`, `-spill`, `-scratch`) stay apart, and what is left there after a crash? | by tenant and object; spill files have no name or are removed at start |
| Can one account take a node's memory, cores, disk, connections or uploads from the others? | the bounds of node, account and database; cores in turns; the log's share by tenant |
| What does `SHOW PROCESSLIST`, `KILL`, `information_schema` or an error's text say of others? | the database's own connections only |
| After a branch, a restore or a delete, who still has a way in? | a branch has none of its parent's logins; a restore has today's passwords |
| Two nodes that both think they have a database? | storage decides (create-only segments, compare-and-swap) |
| What travels between nodes with a connection (`Resume`), and can anybody else make one? | sealed with the cluster's secret, for one node and one database. rolld's port 7070 is the nodes' alone |

**C. From SQL to the node.** Code: `mysql-engine/src/{access,exec,programs}`, `mysql-parser`, `mysql-types`.

| Question | Meant |
| --- | --- |
| Is there any statement or function that reads or writes a file, opens a connection or starts a process? | none. `INTO OUTFILE`, `LOAD DATA INFILE` and `DATA DIRECTORY` are refused; `LOAD DATA LOCAL` asks the client for its file |
| Unlike roll sqlite's workers the engine runs **inside rolld**. What ends or stops the process: a panic, a stack that ends, memory that isn't counted, a loop that never gives its thread back? | depth, allocations, time and KILL are bounded (docs/mysql, "How deep a statement may go"). This is where the most is at stake: rolld is every product |
| Where is `unsafe`, and what can SQL bring there? | |
| Can a user get more rights: by a view, a routine, a trigger, a definer, a role, a rename, `PREPARE`? | `Rights::allow` has every statement and no "rest" |
| Does `read_only` hold for functions, temporary tables, settings, `CALL`? | the engine refuses, not the parser |
| Regular expressions, JSON, `REPEAT`, collations, dates: what takes long, and does it let others have the thread? | in turns after some milliseconds |

**D. The console, the API and MCP.** Code: `mysql-control/src/{api,console,sql,users}.rs`, `roll-access/src/catalog.rs` (roll mysql's rows and `mysql_action`), `roll-mcp/src/tools.rs`, `rolld/src/secrets.rs`
(`Mysql`), `apps/dashboard/src/components/resource`.

| Question | Meant |
| --- | --- |
| Who may do what, by each kind of credential: session, token, `*`, bot, MCP client, link? | docs/mysql/http-api.md, "Who may do what" |
| Can a `query` do more than its action: drop with `write`, manage users without `admin`, write with `read`? | the engine decides for users and for reading. **What needs `delete` is found by words in the text**: try to hide them |
| Does an answer, a log line, an error or an audit row have a password or somebody's data? | a password is in one answer, once; `[redacted]` for who may not reveal |
| During the trial: does anybody but an admin learn of it or reach it? | 404 everywhere; a password that an admin hands out works |
| Does a leaked password end what it opened, on every node? | yes; a node that doesn't answer is in the log as an error |
| What does the dashboard do with a name, a value or an error that has markup in it? | text |
| Can an agent be brought by the data it reads to write? | `mysql_query` only reads; `mysql_execute` is another tool with its own rule |

**What exists to start from:** `mysql-server/tests/server/{hostile,login}.rs` and `memory.rs`, `mysql-parser/tests/hostile.rs`, `mysql-engine/tests/{access,bounds,deep,doubling,kept,limits}`,
`mysql-control/tests/{logins,thrown_out,cluster,nodes}.rs`, `kv-store/tests/{lost,owners,model}.rs`, `rolld/tests/{auth,databases}.rs`.

## What this rests on

- `cfn-lint` finds nothing in either template. `compare.py` says that `Mysql=false` makes what main's template made before, with and without closed previews and roll
  sqlite, and that `Mysql=true` makes the nine differences.
- Port 3306 through a load balancer that behaves as the fleet's (PROXY header, health check on 7070), with TLS, drivers' pools, nodes that die and nodes that are swapped under `rolld supervise`: the
  fleet test (docs/cloud/README.md, "Testing the fleet"), with HAProxy, not on AWS.
- The trial: `rolld/tests/databases.rs`, `so_it_is_with_roll_mysql`: an admin, a person's session and a token of theirs with `*`, a card, a link and MCP, against a real rolld.
- **Not tried:** anything on AWS. No change set was made, and the live template wasn't read: since the last reading (2026-12-28) roll apps went live. `patch` was tried on a stand-in. The numbers of the
  alarms are proposals. Memory with every product in use on 8 GB was counted, not measured.
