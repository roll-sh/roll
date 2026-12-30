# Before roll sqlite and roll mysql are switched on

A list for the day `ROLL_PRODUCTS` on the fleet names `sqlite` or `mysql`. Until then a node has nothing of
them (README.md). None of it is done by the merge itself. The steps, one after the other, with their checks and the
way back: [sqlite-on.md](sqlite-on.md) and [mysql-on.md](mysql-on.md).

## No way back behind the merge

Once a project has a card of kind `sqlite` or `mysql`, an older rolld can't read that project: it doesn't
know the kind, and **fails the whole list of projects**, not only that one. So a rollback goes no further
back than the first release that knows both kinds, which is #3313's. Have that release on every node, and settled, before the
products are named. (Taking a product off `ROLL_PRODUCTS` again is safe: its cards stay, its routes answer
404.)

- **Before a rollback behind #3313 both of these answer 0**, in the system database's `workspace` schema:

  ```sql
  SELECT count(*) FROM resources WHERE kind IN ('sqlite', 'mysql');
  SELECT count(*) FROM deleted_resources WHERE kind IN ('sqlite', 'mysql');
  ```

  A row in the first breaks everybody's list of projects there. One in the second only breaks bringing back that deleted project.
- **Both stay 0 until the day the products are named**: a server refuses such cards while a product is off
  (`Workspace::not_yet`), by every way in.
- From #3313 on a server leaves out a card of a kind it doesn't know, and everybody's list still answers. So the next new kind
  doesn't have this problem.

## The template and the port

- MySQL's port, 3306 (`ROLL_EDGE_MYSQL`), has its listener, target group, security groups and port mapping in
  `deploy/cloud/aws/roll-cloud.yaml`, all with the parameter `Mysql`, and is among the listeners that two processes of a node share
  while one takes over from the other ([mysql-on.md](mysql-on.md)).
- Nodes need 8 GB, **and rolld doesn't start on less** (the template's have 4), and the room of README.md, "What a node needs".
  None of it was tried on an instance of the fleet.

## The bucket's rule for unfinished uploads

Before roll sqlite is switched on. It sends large layers in parts, and a node that is killed in the middle leaves parts
that nothing lists, nothing collects and everybody pays for ([production-bucket.md](production-bucket.md)).

- The rule: end unfinished uploads after **one day**, **only under `dblog/t/sqlite/`**. Never for the whole bucket:
  customers of roll storage hold uploads open in it for as long as they like. It goes beside the bucket's other rules in
  `deploy/cloud/aws/roll-cloud.yaml`, where it is written and applied with the stack's next update. Don't set it with `put-bucket-lifecycle-configuration`: that replaces all of the
  bucket's rules by those it's given.
- Check that it's set. This only reads:

  ```
  aws s3api get-bucket-lifecycle-configuration --bucket <bucket> \
    --query "Rules[?AbortIncompleteMultipartUpload].{rule: ID, status: Status, prefix: Filter.Prefix, days: AbortIncompleteMultipartUpload.DaysAfterInitiation}"
  ```

  One of the answers has the prefix `dblog/t/sqlite/`, 1 day, and `Enabled`. None has another prefix that customers' uploads
  are under, or no prefix at all.
- roll mysql needs none: it and the log send each object in one request.

## Who can reach them from that day

- **A token with a rule for every product (`*`)** covers both at once, as it covers whatever product comes.
- **Every project role** does too (`roll_auth::roles::MEMBER_PRODUCTS`), for the databases at home in that
  project.

There are no databases then, so nothing that exists is opened to anybody. What changes is that such a token
may make some, which costs its owner money.

**Proposed: keep both.** `*` means "whatever roll has", the tokens' page says so, and each product before
these two came the same way. A list of exceptions would be a second meaning of `*` that nobody sees. In
exchange, say it in the changelog before the day, with how to find such tokens (`access_checkup`). How many
databases such a token can make is its account's limit (below).

## A trial first

`ROLL_SQLITE_TRIAL` and `ROLL_MYSQL_TRIAL` leave a product that is on to roll's admins (`Config::trial` in `crates/roll-access`). The operator,
its tokens and an admin's session have all of it. To everybody else it's a product that's off:

- **Its API answers 404**, as it does where the product isn't on, whatever they ask with: a session, a token with `*`, a client they
  signed in, a bot.
- **MCP lists none of its tools** to them and doesn't speak of it, and the token builder doesn't offer it.
- **No card**: a member can't put one in a project, and doesn't see one that an admin put there. A project's events still name it,
  so keep the trial's databases in projects that only admins are in.
- **No link to one**: a member can't link an admin's database in roll secrets or to a service of roll apps, which would hand
  them its credentials. A link that they made before a product went back to a trial goes on.
- **A project with an admin's card** can be deleted by who may, as with any other card. A database that is at home there keeps it, and
  the answer names it.
- **The dashboard** shows it to admins only. `GET /v1/info`, which anyone can read, has it under `trial` and not among `products`.
- A database's own token or password works for whoever has it: handing one out is the admin's choice.

## Before they open to everybody

**A release has to read what the next one stored, and a test has to hold that**, for each of the two products. In every deploy both releases run beside each other for some
minutes, and a database goes from a node of the new one to a node of the old one. The same goes for a rollback. A build that can't read what it finds can't serve the
database, or takes it for damaged. It concerns whatever is stored: the log's segments and manifests, `sqlite-store`'s layers, `kv-store`'s tables, and roll mysql's
own records in them. There is no such test yet (2026-12-30). A trial with our own databases can go on without it.

**Of roll mysql's databases from before:** look in roll's own test databases for indexes, generated columns and partitions over an expression that makes a text of a
DOUBLE or FLOAT, and rebuild them. 1d842a2210 and 2ac21f22f9 changed those texts, so what is stored there may not be found by today's.

## The certificate

`*.sqlite.<region>.<domain>` and `*.mysql.<region>.<domain>` are a certificate of their own (`databases` in
`Hostnames::cert_sets`), ordered as soon as a node of the edge runs one of the two. Public logs then show both
names for good, so the first deploy that names a product announces it. The order needs no address records: nodes prove
the names by TXT records that they write themselves.

## Names

`sqlite` and `mysql` are reserved for new owners, bots and MCP upstreams. Whoever has one keeps it: their
pages, and connections to their upstream, go on (`TAKEN_LATE_NAMES`, `upstreams::name_shape`). A public page
at `/sqlite` or `/mysql` needs that name free: look for such an owner first.

## Also

- The alarms of README.md, "What to watch", are in `deploy/cloud/aws/roll-alerts.yaml`, for the parameter `Databases=true`.
- The numbers in README.md, "What an account may have", are decided (2026-12-27) and hold from the first day, where billing
  is on. Only how many databases there may be with those in the trash is still proposed.
- **Nothing is charged until there are prices** (`PRICES`, README.md, "Bills and the spend cap"), which aren't decided. The
  products may start free up to the limits before that (decided 2026-12-27), and say so. What is used is recorded either way.
- The security review comes first.
- Take both out of `UNRELEASED` in the Add menu (`components/workspace/add/items.ts`): it then says of one
  that is off that it isn't available yet, as it does of Postgres.
- Take both out of `Product::UNRELEASED`, and their note out of docs/cloud/README.md, "Products". A rolld whose `ROLL_PRODUCTS` isn't set
  runs them from then on, but on a node with less than 8 GB it leaves them out and says so in its log. Where they're named it still
  refuses to start there.
