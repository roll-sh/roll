# Switching roll sqlite on

The steps for the day, in their order, each with its check and its way back. **None of it is done.** What must be true
before is in [switching-on.md](switching-on.md). This page is for roll sqlite alone: roll mysql's is [mysql-on.md](mysql-on.md).

What is prepared, and does nothing until somebody applies it (a merge doesn't: the pipeline touches neither the stack nor DNS):

- `deploy/cloud/aws/roll-cloud.yaml`: the bucket's rule for unfinished uploads, and the parameter `Sqlite` (`false` by default), which
  adds `sqlite` to `ROLL_PRODUCTS`. A rule of the template refuses `Sqlite=true` with instances that are too small. `SqliteTrial`
  (`true` by default) leaves it to roll's admins until it's `false` ([switching-on.md](switching-on.md), "A trial first").
- `deploy/cloud/cloudflare/zones.json`: the record `*.sqlite.us-east-1.roll.sh`.
- `.github/workflows/fleet.yml`: the job `databases`, the tests of what confines a tenant's SQL on arm64.

roll sqlite needs no port, security group, listener or right of its own: its clients come in on 443, and the nodes' role may
already end uploads and write under the whole bucket.

## To decide first

1. **Larger instances, about twice the price.** rolld refuses to start with roll sqlite on less than 8 GB, and the template's
   nodes have 4 (t4g.medium). Three t4g.large are $147.17 a month instead of $73.58 (Amazon's list on 2026-12-28, the instances only).
   `ROLL_DATABASES_ON_SMALL_NODES` would start it on 4 GB. It's there for trying things out: don't use it here.
2. **When it opens to everybody.** Steps 1 to 4 are a trial with our own databases. Step 5 opens it, once the trial's numbers are
   good: a decision of its own.
3. **Connections to the system database.** A node has 7 for all products (`SystemDbConnections`), 3 or 4 for each process during a
   swap. roll sqlite looks each request's token up there. How much that takes from the others is measured in step 4. A larger
   `max_connections` at the provider is wanted for other reasons too (deploy/cloud/README.md, "Deploy status").

## 0. Before: nothing changes yet

| What | How it's checked |
| --- | --- |
| The security review is done, and the release that is to be switched on is on every node and settled. **It has to know `ROLL_SQLITE_TRIAL`** (the first with this page in it, or a later one): an older one takes no notice of it and opens roll sqlite to everybody | `deploy/cloud/deploy.sh status`: the same commit on each, no deploy under way. Then `nodes`, below |
| Workers start and are confined on arm64, in the fleet's own image too | `gh workflow run fleet.yml --ref <branch>`, all of its jobs for roll sqlite are green |
| No owner is called `sqlite` | `https://roll.sh/sqlite` is a 404 |
| The stack's parameters of today are written down: the way back needs them | `aws cloudformation describe-stacks --region us-east-1 --stack-name roll-cloud --query 'Stacks[0].Parameters'` |
| So are the bucket's rules | `aws s3api get-bucket-lifecycle-configuration --bucket <bucket>` |
| Nothing else comes along with it | step 1 makes its template from the live one, and its change set shows it |
| There are three nodes on three instances, and no canary: the update of step 1 needs a further instance for each node | `deploy/cloud/deploy.sh status`, and the instances as in step 1's checks |
| The account may run eight such instances at once (16 vCPUs), beside whatever else runs in it | `aws service-quotas get-service-quota --region us-east-1 --service-code ec2 --quota-code L-1216C47A --query Quota.Value` |

**The trial's whole promise rests on one of these: every node knows `ROLL_SQLITE_TRIAL`.** A single older one would give roll sqlite to
everybody who reaches it. Twenty answers can all be one node's, so count the nodes that answered:

```sh
nodes() {
  for i in $(seq 40); do curl -s -m 5 https://api.roll.sh/v1/info; echo; done \
    | jq -r '[.node, .commit[0:10], "trial: \(.trial)", "sqlite for everybody: \(.products | index("sqlite") != null)"] | join("  ")' | sort | uniq -c
}
nodes
```

One line for each node, as many lines as `deploy.sh status` has nodes (3 today), all with the same commit and `trial: []`. `trial: null` is a build
that doesn't know it. A node that is missing hasn't said anything: ask again until all have.

Then pause deploys, and let one that runs finish: `gh workflow disable deploy.yml`.

## 1. The bucket's rule, and larger nodes

One stack update. `NodeMemory` makes the nodes move: a task that asks for 6 GB fits no instance of today, so for each
one the capacity provider starts a larger instance, and the old one goes once it's empty.

**How it goes, without a gap.** The service keeps all its nodes and adds one at a time (`MinimumHealthyPercent` 100, `MaximumPercent` 134). So three times: a
larger instance starts, a node on it becomes healthy, and only then an old one stops: the load balancer takes it out, it hands its leases
over and ends. For clients it's what a replaced task always was: connections to that node end, and they connect again.

**`MaxInstances=8`, twice `MaxNodes`, or it can stand still.** An ordinary replacement reuses the instance that the one before left. Here none
fits, and while a task waits for an instance [ECS only ever adds some](https://aws.amazon.com/blogs/containers/deep-dive-on-amazon-ecs-cluster-auto-scaling/):
the empty old ones stay until the last node has moved. That's six with three nodes, and eight if a fourth is added meanwhile. With a
`MaxInstances` of six the last node would wait for an instance that can't come, and the update with it.

**Not from main's template, but from the live one with roll sqlite's part added**, so that the trial changes one thing at a time (decided
2026-12-28). Main's would bring what else has waited there, previews' builds above all (deploy/cloud/README.md, "Deploy status").
Make it on the day:

```sh
aws cloudformation get-template --region us-east-1 --stack-name roll-cloud --template-stage Original \
  --query TemplateBody --output text > live.yaml
cp live.yaml trial.yaml
git diff e20d724724^ e20d724724 -- deploy/cloud/aws/roll-cloud.yaml | patch trial.yaml   # roll sqlite's part (#3319)
diff live.yaml trial.yaml
```

`patch` refuses the last piece, for its neighbours aren't live: put `ROLL_PRODUCTS` and `ROLL_SQLITE_TRIAL` into the node's task by hand, as main's
template has them. The `diff` then shows the two parameters, the rule about the instances' size, two conditions, the bucket's rule and those two
settings, **and nothing else**. `cfn-lint trial.yaml` finds nothing. Every update of this page is made from this file, also the way back.

```sh
update() {
  aws cloudformation deploy --region us-east-1 --stack-name roll-cloud \
    --template-file trial.yaml --capabilities CAPABILITY_NAMED_IAM \
    --s3-bucket roll-cloud-templates-<account> --s3-prefix roll-cloud \
    --parameter-overrides ImageTag=$(deploy/cloud/deploy.sh current) "$@"
}
LARGE="InstanceType=t4g.large InstanceType2=m6g.large InstanceType3=m7g.large NodeMemory=6144 MaxInstances=8"
update $LARGE --no-execute-changeset      # prints the command that shows the change set
update $LARGE
```

**Read the change set before the second command.** Expected: `DataBucket` modified with `Replacement: False`, the Auto Scaling group,
the node's task definition (`Replacement: True` is right there: it's a new revision), the two services, the launch template if AWS has a newer
image for ECS (then the new instances have a newer kernel too), and the templates of isolated work if their image is another. **If it lists
anything else, stop**: then the file isn't the live template with this alone. The same if it replaces or removes the bucket, the table, the key
or the load balancer.

It's expected to take half an hour, and the empty old instances go about a quarter of an hour later. Neither was measured. If a new node doesn't become
healthy, or one of the deploy's alarms goes off, ECS puts the task definition before back, and CloudFormation the rest.
`aws cloudformation cancel-update-stack --region us-east-1 --stack-name roll-cloud` does the same by hand while it runs.

Checks:

- The rule is there, and every rule of step 0 still is: the command of
  [switching-on.md](switching-on.md), "The bucket's rule for unfinished uploads".
- Each instance is a large one, and there are as many as before:

  ```sh
  aws ec2 describe-instances --region us-east-1 --filters Name=tag:Name,Values=roll-cloud-node Name=instance-state-name,Values=running \
    --query 'Reservations[].Instances[].[InstanceId,InstanceType,Placement.AvailabilityZone]' --output table
  ```
- `deploy/cloud/deploy.sh status` is healthy, and every alarm is OK. Give it an hour before step 3.

**Memory, and two rolld on one node.** `NodeMemory` is what ECS sets aside for a task when it looks for an instance
(`MemoryReservation`). It's no limit: rolld may use what the instance has.

- **An ordinary deploy starts no further instance, and takes no longer than today.** It's a swap: the second rolld is a process in the
  same task, and ECS doesn't see it. Its supervisor starts it if the instance has as much memory free as the serving rolld holds, and 1 GB at
  least. (That doesn't count SQLite's workers, which are processes of their own: up to 1 GB on such a node if 125 databases are in use.)
- **If there isn't so much free**, or the image's base or the swap's protocol changed, `deploy.sh` replaces the tasks instead, as it does today.
  Two such tasks never fit one instance, neither today nor then. So one further instance is there at a time, first for the canary and then for
  the roll, and it goes afterwards. The last time that was measured it took about 22 minutes for three nodes.
- **A stack update** that changes the task definition replaces the tasks too, without the canary: steps 1, 3 and 5.
- **rolld's own look at 8 GB** reads the machine's memory, or the container's hard limit if that is less. The template sets none, so it sees
  the instance's. **Don't add one below 7,000 MB** (`Memory` in the task's container): rolld would refuse to start with roll sqlite.

**Back:** there's no hurry. Larger nodes run everything that the small ones did, and cost more: whatever goes wrong with roll sqlite is
undone by `Sqlite=false` (step 3) alone. To have the small ones again, after that:

1. `update` with the instance types and `NodeMemory` that were written down (leave `MaxInstances`).
2. **That alone leaves most nodes where they are.** A smaller task fits a large instance, so only the first gets a new small one, and
   the next go onto the large ones that have just become empty. Then replace the instances one after another; ECS moves each one's node first:

   ```sh
   aws autoscaling start-instance-refresh --region us-east-1 --auto-scaling-group-name <group> \
     --preferences '{"MinHealthyPercentage": 100, "MaxHealthyPercentage": 134, "ScaleInProtectedInstances": "Refresh"}'
   ```

   Without the last of them it waits for an hour and fails, for ECS protects every instance that has a node.

The bucket's rule can stay: it touches nothing but unfinished uploads under `dblog/t/sqlite/`.

## 2. The DNS record

```sh
export CLOUDFLARE_API_TOKEN=<the apply token>
node deploy/cloud/cloudflare/apply.mjs --dry-run --stack roll-cloud
node deploy/cloud/cloudflare/apply.mjs --stack roll-cloud
```

**The second command applies everything that the first one lists**, not only this record. A cache rule for roll.sh was still
waiting there on 2026-12-20. Expected is `+ *.sqlite.us-east-1.roll.sh`, and nothing else that nobody decided.

Check: `dig +short anything.sqlite.us-east-1.roll.sh` answers what `origin.us-east-1.roll.sh` does.

**Back:** take the line out of `zones.json` and apply again. It does no harm while roll sqlite is off: the name leads to the edge,
which has no certificate for it.

## 3. The switch, for roll's admins

```sh
update Sqlite=true --no-execute-changeset
update Sqlite=true
```

Expected in the change set: the node's task definition and its services, nothing else. The nodes are replaced one at a time, **without a
canary**. A node that doesn't start ends the update by itself: ECS puts the task definition before it back, and so do the
deploy's alarms. For these minutes some nodes run it and some don't, so `/v1/sqlite` may answer 404: try nothing before all do.

Checks, in this order:

1. `nodes` (step 0): a line for every node, each with `trial: ["sqlite"]` and `sqlite for everybody: false`. **If one says `true`, everybody
   who reaches it has it: go back.**
2. The certificate, ordered by the first node that runs it. It takes some minutes, and from then on public logs show the names
   `*.sqlite.us-east-1.roll.sh` **and `*.mysql.us-east-1.roll.sh`**: they're on one certificate.

   ```sh
   openssl s_client -connect x.sqlite.us-east-1.roll.sh:443 -servername x.sqlite.us-east-1.roll.sh </dev/null 2>/dev/null \
     | openssl x509 -noout -ext subjectAltName -enddate
   ```

   In the nodes' log: `edge: ordering a certificate`, then `edge: certificate installed`, with `set=databases`. If it isn't there after
   ten minutes, the log says why (`edge: certificate sync failed`). The other certificates aren't touched by that.
3. Somebody who isn't roll's admin has nothing of it: signed in as such a person, neither the Add menu nor ⌘K shows it.
4. As an admin, a database of our own, in a project that only admins are in:

   ```sh
   roll sqlite create switch-test
   roll sqlite query switch-test "CREATE TABLE t (a INTEGER)"
   roll sqlite query switch-test "INSERT INTO t VALUES (41), (1)"
   roll sqlite query switch-test "SELECT sum(a) FROM t"          # 42
   ```

   Then the same `SELECT` with a libSQL client on the database's URL, from outside. A 503 `unavailable` means that no worker starts:
   go back.

   While it's in use, look at its worker on the node that has it (`aws ssm start-session --target <instance>`, as root). There are
   two processes named `roll-sqlite-workers`. The one with the many threads has to show this, else go back:

   ```sh
   for p in $(pgrep -f '^roll-sqlite-workers'); do grep -E '^(Uid|CapEff|NoNewPrivs|Seccomp|Threads)' /proc/$p/status; ls -l /proc/$p/fd; grep -E 'open files|file size|core' /proc/$p/limits; done
   ```

   `Uid` 10001, `CapEff` 0, `NoNewPrivs` 1, `Seccomp_filters` 2 (with 1 it's Docker's alone), and the limits 256, 0 and 0. Open are
   sockets, and `/dev/null` as 1 and 2: rolld starts it so, and what it writes there goes nowhere. Any other file is wrong. The other
   process, their parent, has one thread, one filter and `NoNewPrivs` 0.
5. The same `SELECT` after twenty minutes without use: it wakes. Then `roll sqlite restore switch-test --at 10m`, and
   `roll sqlite delete switch-test --forever`.
6. After an hour: every alarm is OK, `StoreWait` (README.md, "What to watch") is some milliseconds, no line says
   `what is stored of it is damaged`, and the latency of the other products is as before.

**Back, at any time:** `update Sqlite=false`. The nodes are replaced one at a time as before.

- Nothing is deleted. Databases keep their data, cards stay on their projects, and `/v1/sqlite` answers 404. **Whoever uses one
  can't reach it until it's on again**, so with customers on it this is for an emergency only.
- While it's off nothing is purged from the trash, collected or billed. That goes on when it's on again.
- The certificate isn't renewed while it's off. It's ordered anew when it's on again.
- **Going back to an older build: `update Sqlite=false` first, always, and only then the build.** A build from before this page
  doesn't know `ROLL_SQLITE_TRIAL`. With `sqlite` still in `ROLL_PRODUCTS` it opens roll sqlite to everybody. That holds for
  `deploy/cloud/deploy.sh rollback` too, for as long as the release before is such a build.
- **Never go back to a build before #3313** once a project has a card of a database: that build can't read anybody's list of
  projects ([switching-on.md](switching-on.md), "No way back behind the merge").

## 4. The trial

All databases of the trial are in **one project whose members are all roll's admins**. In a project with others, members still
read of its card in the project's events, and nobody else's work should hang on a trial.

1. Turn deploys on again: `gh workflow enable deploy.yml`. Watch the first one, with a client that writes to a database of ours
   once a second: it's a swap, with two rolld on one node, which roll sqlite has done on one machine and never on the fleet.
   Expected are seconds in which a write is refused or `uncertain`, no commit that was confirmed and is gone, and
   every alarm OK. A statement that runs on keeps the old process there until its 30 s are over, and a WebSocket without
   work is closed with 1001 by then at the latest.
2. The alarms (README.md, "What to watch"): the stack `roll-alerts` updated with `Databases=true` (deploy/cloud/README.md, "Alerts").
3. **The system database's connections.** Ten minutes without load, then ten with clients on a database of ours that read
   as fast as 50 requests a second, and ten at 200. For each: `deploy/cloud/deploy.sh diagnose 1` (each product's latency
   and slow routes), the reads' own p50 and p99, and on the system database
   `SELECT state, count(*) FROM pg_stat_activity GROUP BY state`. It's good when the other products' p99 is what it was without
   load. If it isn't, more connections come first, and step 5 waits. Then the same once during a swap.
4. **On the first day: who gets the cores.** How long one owner's query takes beside another's long ones was measured on GitHub's
   machines only (Linux 7.0), and the fleet's kernel may share differently. In a quiet hour, with eight databases in one account and one in
   another (an admin's second organization):

   ```sh
   scripts/sqlite-fair.py a.txt b.txt     # each line: a database's http_url and a token of it; mode 0600, and delete both files afterwards
   ```

   It puts 32 long queries on the eight for about 20 seconds and writes nothing; ctrl-c ends it. That is load on nodes that everybody uses:
   keep `deploy/cloud/deploy.sh diagnose 1` beside it, and stop if another product gets slower. A database is on one node, so with
   eight some are most likely on the one that has B's. Write down its lines, the build and the nodes' `uname -r`. With the turns
   that databases take on the cores (#3352) B's counting query is expected to take about twice as long as alone at most, and without them many times.
5. The nodes' memory and the bill of the bucket after a week.

**Back** is as in step 3, and touches nobody but us.

## 5. Open to everybody

Its own decision, by the numbers of step 4. Before it: a test holds that a release reads what the next one stored
([switching-on.md](switching-on.md), "Before they open to everybody"), and tokens with `*` are announced in the changelog
([switching-on.md](switching-on.md), "Who can reach them from that day").

```sh
update SqliteTrial=false
```

Checks: `nodes` says `sqlite for everybody: true` for every node; a person who isn't an admin makes a database in a project of theirs,
and a second person who isn't in it can't see it. **Back:** `update SqliteTrial=true`. Then nobody but admins reaches databases in the
dashboard and the API, and nothing is deleted. **Their applications go on**: a database's own token still works.

Afterwards:

1. The docs that say it isn't on roll.sh: `docs/sqlite/README.md`, and `docs/cloud/README.md` under "Hostnames", "Ownership
   keys", "Products" and "Node settings".
2. `UNRELEASED` in the Add menu (`components/workspace/add/items.ts`), and `Product::UNRELEASED`, for `sqlite`. Every rolld whose
   `ROLL_PRODUCTS` isn't set runs it from then on, but those with less than 8 GB: they leave it out and say so in the log.

## What this rests on

- Tried on 2026-12-28: rolld with roll sqlite in a Docker container with the fleet's user (uid 10001), Docker's own seccomp profile
  and no added rights, on x86-64. Its workers start, have their own filter besides Docker's, and answer.
- On arm64 the same day, on GitHub's machines: `sqlite-worker/tests/confined.rs`, 17 of 17, on the machine itself and in such a container.
- A worker in the fleet's own image on arm64, the same day (GitHub's machine, kernel 7.0, Docker 28.0.4 with its own profile): it's
  as step 4 says, each of its 37 threads too, and its parent has one filter. Without use the worker ended after 3 s and its parent 7 s later, and with rolld killed no worker
  was left after 0.1 s. **Open:** any of it on Graviton with ECS's kernel, which step 3 looks at.
- `cfn-lint` finds nothing in the template, nor in step 1's `trial.yaml`, which was made once to try the commands. With `Sqlite=false` roll sqlite's
  part changes the bucket's rule alone.
- `rolld/tests/databases.rs`, `what_is_tried_out_is_there_for_admins_alone`: an admin, a person's session and a token of theirs
  with `*`, against a real rolld.
- A handover from one rolld to the next with roll sqlite in use, on 2026-12-28 on one x86-64 machine: two real rolld in a cluster on Postgres and object storage,
  and SIGUSR2 to the old one, as its supervisor sends it. Beside it some 24,000 requests and WebSockets through the other node, clients that send or read slowly
  among them: none hung, what was committed was there, and the old one left no process of SQLite's behind. Not through `rolld supervise` itself.
- How step 1 goes is from the template and AWS's own description, and wasn't tried.
- **Not tried:** anything on AWS. No change set was made. Step 0's reading was done on 2026-12-28: three nodes on three t4g.medium,
  `MaxInstances` 6, an account limit of 32 vCPUs, and a live template that is behind main's. Do it again on the day.
  The certificate's order for these names wasn't tried either, nor a swap with roll sqlite on the fleet.
