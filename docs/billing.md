# Billing (design)

Status: **v1 built** (`crates/roll-billing`, mounted by rolld; machines wired end to end as the
first product: roll code's sandboxes on roll's machines, [below](#roll-codes-sandboxes-on-machines)).
What v1 leaves out is at the end ([Deferred](#deferred)).

roll bills **an org a monthly plan**. The plan's price comes back as **included usage** across every
roll product, and usage above it is pay as you go at list price, up to a **spend cap**. A person's
own namespace is their personal org, billed the same way.

The one rule behind the design: **billing prices usage; products only report it**. A product says
what an account used (a line item at list price, once by its key). Billing adds it up, applies the
plan, holds the account to its quotas and its cap, and charges the rest through Stripe. Products
never know a plan, a price paid or an invoice.

roll's repo is public. Plans and list prices are here; what anything costs roll is not.

## What others do, and what roll takes

| product | model | what roll takes |
| --- | --- | --- |
| Vercel | a plan per team; the Pro price comes back as usage credit; on-demand usage past it, with a spend limit that pauses projects | the price as included usage, and a cap that stops new paid usage instead of a surprise bill |
| Railway | a subscription that counts toward usage; usage billed per second at list; hard and soft limits | per-second machine usage at list price; the plan's price spent on any product |
| Fly.io | per-second machines, stopped machines pay for their disk only, reservations | asleep and stopped pay for the disk alone, and only past the plan's free amount; reserved machines are a commitment to run, not a discount |
| Neon | plans with included usage, then overage per unit | included usage, then list price |

What roll does differently: **no discounts anywhere**. A reserved machine pays list price for the
whole month. Commitments (later) buy room and guarantees, not a lower rate. There are no regions to
choose, so there's no regional pricing either.

## The model

### Accounts

An account is an org's billing: `org_…` for an org, `usr_…` for a person's own namespace (their
"personal org"), from `roll_workspace::Namespace::of(owner)` (docs/orgs.md, "The billing seam").
The operator's namespace is roll's own and isn't billed.

The same id is **the account roll's machines bill usage to**: every machine roll makes carries
`account: <org_… | usr_…>`, and machines' usage feed answers per account. Machines has no prices;
billing has them all.

An account's row is made on first use (`Billing::ensure_account`, a usage item, a cap, Checkout) on
`free`. One without a row is on `free`. roll's own accounts are on `internal` whatever their row
says ([below](#rolls-own-accounts)).

### Affiliated organisations

An org can pay for the orgs affiliated with it (docs/orgs.md, "Affiliated organisations"). Each keeps its
own account, and roll's machines go on billing it; `Billing::payer` says who pays for an account now, and
that one's plan, quotas, free CI and spend cap are the ones that count, for all of them together. An item is
charged to whoever paid when it was used (`Directory::payers`, never cached), so late usage goes where it
belongs; `billing_usage.org` names the org that used it. At the cap, or 7 days past due, the machines of
every org it pays for sleep too.

The payer's summary and statement say what each org used. The org that's paid for reads its own usage and
whose plan it's on, never the payer's bill, and has no cap, Checkout or portal of its own (409).

### Plans

| plan | price / month | included usage | free while asleep | spend cap by default | bought |
| --- | --- | --- | --- | --- | --- |
| free | $0 | $0.132 (20 awake hours of a shared 2 vCPU / 4 GB with an 8 GB disk) | 16 GB | none: it stops at its included usage | — |
| pro | $20 | $20 | 40 GB | $40 (2× price) | Checkout |
| team | $100 | $100 | 200 GB | $200 | Checkout |
| scale | $500 | $500 | 1,000 GB | $1,000 | Checkout |
| enterprise | per contract | per contract | 1,000 GB | none unless set | the operator |
| internal | $0 | none: nothing is charged | none | none | never: roll's own accounts are on it by themselves |

Included usage is spent at list price on any product. It doesn't roll over, and nothing is refunded
for what's left.

**A free month is a person's**, not each account's: a person's own account and the orgs they made
(`Directory::maker`) that have no plan share `free`'s included usage, its sleeping disk and its CI
minutes, or making another org would be another free month. Once they're used up, all of them stop.
The account's row keeps whose it is (`person`), so an org that was deleted still counts. An account
that paid for a plan this month, owes, or has an included amount of the operator's is out of it, as are
roll's own. The summary's `elsewhere_usd` is what the others used.

**Free while asleep** (`asleep_free_gb`) is the disk that asleep and stopped machines keep for free.
It comes off before included usage is spent, so on free, sleep never uses up the 20 awake hours.

- It's GB kept for the whole month, added up over the account's machines: 40 GB asleep all month and
  160 GB asleep for a quarter of it both fit pro's 40 GB. Nothing counts days, and waking a machine
  resets nothing.
- Past it, sleeping disk is list price, and every sleeping machine is discounted by the same share
  (`machines::asleep_free`). Each statement line says what was free of it.
- A running machine's disk and a reserved machine aren't in it.
- A month settles on the plan it ended on, like included usage.

A plan's limits on roll's machines (pushed to machines on every plan change and at boot):

| plan | awake | machines | creates / min, / day | largest shared | largest VM | largest disk | VM memory awake |
| --- | --- | --- | --- | --- | --- | --- | --- |
| free | 1 | 2 | 2 / 20 | 2 vCPU / 4 GB | none | 8 GB | 0 |
| pro | 25 | 100 | 10 / 500 | 4 / 16 GB | 4 / 8 GB | 64 GB | 32 GB |
| team | 150 | 1,000 | 30 / 3,000 | 8 / 32 GB | 16 / 64 GB | 256 GB | 512 GB |
| scale | 750 | 10,000 | 100 / 20,000 | 8 / 32 GB | 16 / 64 GB | 256 GB | 2 TB |

Free's idle machines sleep after five minutes. Enterprise's limits are the operator's, per account;
until they're set, only its largest disk is held (256 GB).

Under the plan's largest disk, machines hold every machine to 64 GB, or 16 GB of disk per GB of its
memory past 4 GB (a part GB counts whole), and no disk is ever over 256 GB: up to 4 GB of memory
takes up to 64 GB, 8 GB up to 128 GB, 12 GB up to 192 GB, and 16 GB of memory or more 256 GB. A size past that is machines' `400 invalid_spec`; a disk
past the plan's is `403 size_not_allowed` (`"limit": "max_disk_gb"`). Quotas with a `max_disk_gb`
over 256, in `ROLL_BILLING_PLANS` or the operator's terms, are refused.

The defaults live in `crates/roll-billing/src/plans.rs`. `ROLL_BILLING_PLANS` names a JSON file of
`Plan`s that replaces them (an operator running their own roll).

#### Big VMs

A VM of 64 GB or more needs **a paid invoice** (any `invoice.paid` with an amount) or the operator's
approval (`big_vms: true`). Until then the account's largest VM is held to 32 GB: team's and
scale's 16/64 are pushed as 16/32.

16 vCPU / 64 GB is machines' largest VM on any plan, enterprise too: a third of a 48-thread host's
threads, so it can be placed beside others and moved.

### roll's own accounts

roll's own use is free: never charged and never limited by a plan. This is roll using roll, not a
customer's discount (there are none). An account is roll's own when it's:

| `internal` | the account |
| --- | --- |
| `roll` | roll's own org: the one holding roll's own names (`names::ROLL_OWN`: `roll`, with `rollsh` and `roll-sh` leading to it) |
| `admin` | an admin's own namespace (`usr_…` of an account with the admin flag that still signs in) |
| `operator` | an org the operator made: its token, or an admin's session (whoever made it an admin now) |
| `marked` | any other account the operator marked (`PATCH /v1/billing/accounts/{account}` `{"internal": true}`) |

The operator's mark wins either way: `true` makes any account roll's own, `false` bills even an
admin's like a customer's (to try billing as one), and `null` goes back to who the account is.
rolld answers who an account is from the workspace and the people's accounts, asked on every read
(`Directory::internal`), never cached, so an admin who stops being one is billed from then.

Such an account is on the **`internal` plan**, assigned by billing itself (never bought, never
listed by `GET /v1/billing/plans`, not the operator's to pick as a `plan`):

- **never charged**: no subscription, no overage, its settled months `none` with nothing sent to
  Stripe; Checkout and a cap answer 409, and the portal only opens for a customer it had before;
- **never capped**: no spend cap, never suspended, `check_spend` always passes, never past due;
- **no plan limits**: machines get no quota but its own largest disk (unset is unlimited; machines'
  largest VM, 16 vCPU / 64 GB, and largest disk, 256 GB, still hold), big VMs from the start; the
  operator's own quotas for the account still apply if it set some;
- **usage is still recorded**: every line item at list price, shown on the summary and statements,
  with $0 due.

Products with a per-account limit of their own ask billing, never decide who is roll's
themselves: `Billing::unlimited(account)` is true for roll's own (and the operator's namespace,
which isn't billed). roll code's sandboxes lift their per-owner limit with it
([below](#roll-codes-sandboxes-on-machines)). With billing off (no Stripe), nothing is charged, and
roll code asks the same directory billing would (rolld's `Orgs`), so roll's own still has no limit.
The operator's marks need billing on.

### Machine prices

Per hour, billed per millisecond ("a month" below is 730 hours):

| | vCPU | memory, per GB | disk, per GB |
| --- | --- | --- | --- |
| shared | $0.0007 | $0.0011 | $0.0001 |
| VM | $0.0017 | $0.0030 | $0.0001 |

- **Size premium** on vCPU and memory (not disk), by the machine's memory: ×1.00 up to 32 GB, ×1.05
  up to 64 GB.
- **Asleep or stopped** pays for its disk alone, past the plan's [free amount](#plans).
- **Reserved** pays the full list rate (compute and disk) for every millisecond it's reserved,
  whatever its state: a whole month, prorated in the first and last months. No discount.
- **A VM of 64 GB or more** pays at least **10 minutes per start**. A start is machines' `run`: the
  intervals a move splits one run into count as one start. Reserved VMs are exempt.

Examples: a shared 2/4 with 8 GB of disk is $0.0066 an hour ($0.00011 a minute), $4.82 a month if it
never sleeps; a VM 2/4/8 is $0.0162, $11.83 a month; a VM 16 vCPU / 64 GB / 128 GB is $177.36 a
month; a VM 16 / 64 / 256 is $186.70. Asleep, the shared 2/4/8
is free within the plan's amount, and past it $0.0008 an hour, $0.58 a month.

`GET /v1/billing/plans` answers all of this.

### Money

Amounts are integer **nano-dollars** (`i64`; $1 = 10⁹). A price is kept as an exact fraction and
**each amount is rounded once** (half away from zero), when it becomes a line item. Sums are exact.
Overage is charged in **whole cents**, rounded once from the statement's exact overage. The API
writes amounts as decimal strings with nine places (`"20.000000000"`) and takes strings or numbers
with up to nine.

### Included usage and overage

A month is a calendar month in UTC (`YYYY-MM`). For an account and month:

- **included** = what was **paid** for plans in the month, and never less than free's: $20 for a
  whole month of Pro, $3.23 for Team's last day. The plan's other free amounts (sleeping disk, CI
  minutes) come in the same share. A month nothing was paid for is free's, whatever the
  subscription says. The operator's own terms (a plan without a subscription) aren't held to this
- **usage** = the sum of its line items (and minimums still owed)
- **included applied** = min(usage, included)
- **overage** = usage − included applied, never more than the cap
- **due** = what was paid for the plan + the overage in cents (free is never charged)

**Nobody runs up usage that isn't paid for.** Plans are paid before the month they're for. Overage is
charged **while the month goes on**, each time it adds up to the plan's price or $100
(`Config::charge_at_most`), whichever is less, and the rest when the month ends. A charge that fails
puts the account on free's limits [at once](#unpaid). So what an account can leave unpaid is one such
step, and what it uses in the minutes until roll hears of it: machines feed a running machine's usage
every 10 minutes (and everyone's when the UTC day turns), and billing reads the feed every minute.

As a month begins, Stripe makes the plan's invoice and takes the payment about an hour later. Until
then a plan that was paid the month before goes on, with no more than one step of usage. If nothing
is heard for two days it's free's.

Usage reported after its month is settled goes on the open month, marked "(late)".

### Spend cap

The cap bounds overage per month. It defaults to **2× the plan's price**, and an org's owners and
admins set it to any amount (or back to the default with `null`). Free has none: it stops at its
included usage. Enterprise has none unless the operator sets one. roll's own has none and is never
held at one.

When usage reaches included + cap:

- roll **suspends the account on machines** (`POST /v1/accounts/{account}/suspend`, reason
  `spend_cap`): its machines sleep and none starts, nothing is deleted;
- every other paid usage answers **402 `spend_cap_reached`** (`Billing::check_spend`);
- what ran between reaching the cap and the suspension isn't charged (overage stops at the cap).

An account is held the same way when three steps of overage wait for a Stripe that can't be reached.

Raising the cap above usage, or a new month, **resumes** the account at once.

### Unpaid

An invoice that fails (`invoice.payment_failed`, a plan's or overage's) or a payment taken back
through a bank (a dispute) puts the account on **free's limits at once**: free's quotas are pushed,
and with more used this month than free includes, its machines sleep and nothing new starts (reason
`past_due`). Nothing is deleted. Stripe tries the payment again by itself, and the account's people
can pay it in the portal. When every such invoice is paid (or voided, or the dispute won), the plan
is back at once. Until then the account can't buy another plan (409), also after its subscription
ended. A first payment that fails buys nothing, so nothing is owed.

The operator lets an account off with `PATCH /v1/billing/accounts/{account}` `{"unpaid": false}`.

## The usage interface

Everything a product needs is in `roll_billing` (`crates/roll-billing/src/lib.rs`):

```rust
pub struct Usage {
    pub key: String,          // unique, prefixed with the product: "machines:<cursor>:<period>"
    pub account: String,      // org_… or usr_…
    pub product: String,      // "machines", "storage", "postgres", …
    pub resource: String,     // the product's id of what was used
    pub description: String,  // what the statement line says
    pub quantity: f64,
    pub unit: String,
    pub amount_nanos: i64,    // at list price, rounded once; never negative
    pub asleep_gb_ms: i64,    // GB × ms of a sleeping machine's disk, which a plan has some of for free; else 0
    pub at_ms: i64,           // which month it falls in
    pub floor: Option<Floor>, // a minimum it counts toward (a big VM's 10 minutes per start)
}

#[async_trait]
pub trait Feed: Send + Sync {
    fn product(&self) -> &'static str;
    async fn page(&self, after: &str) -> Result<FeedPage, String>; // items after a cursor
}
```

A product reports usage one of two ways:

- **Pulled** (`Billing::add_feed`): billing reads pages after the product's cursor. The page's items
  and the new cursor are stored in **one write** (a compare-and-set on the cursor), so a crash or a
  second node never counts a page twice, and a retry re-reads the same items. It runs on **one
  node**: the cluster's singleton `billing` (`roll_cluster::Cluster::singleton`).
- **Pushed** (`Billing::record`): items written once by key (`ON CONFLICT DO NOTHING`); a retry is a
  no-op.

Before anything that costs:

- `Billing::ensure_account(account)` before making the first resource for an account, so its quotas
  are set first (machines treats unset quotas as unlimited);
- `Billing::check_spend(account)` → `Err(SpendCap)`, answered as 402 `spend_cap_reached`;
- `Billing::unlimited(account)` before a limit of the product's own per account: roll's own
  account is held to none ([roll's own accounts](#rolls-own-accounts)).

rolld keeps the `Arc<Billing>` (`crates/rolld/src/billing.rs`, `Started::billing`) for products to
take; roll code's sandboxes take it ([below](#roll-codes-sandboxes-on-machines)).

### Machines, the first feed

`MachinesFeed` reads machines' `GET /v1/usage?after=<cursor>&limit=500`: closed intervals with
`cursor, account, machine, tier, vcpus, memory_mb, disk_gb, state, reserved, dedicated, run,
started_at, ended_at, ms`. Each becomes one line item per calendar month it spans, priced per
millisecond at list ([Machine prices](#machine-prices)). Billing calls, for each account:

| call | when |
| --- | --- |
| `PUT /v1/accounts/{account}/quotas` | a plan change, an operator change, big VMs earned, an unpaid invoice, and at boot (every account) |
| `POST /v1/accounts/{account}/suspend` `{"reason":"spend_cap"\|"past_due"}` | the cap reached; an unpaid invoice |
| `POST /v1/accounts/{account}/resume` | under the cap again, or a new month |

Without `ROLL_MACHINES_API_KEY` there's no feed, and quotas and suspensions aren't pushed.

### roll code's sandboxes on machines

What roll makes on machines is roll code's sandboxes (docs/code/agents.md, "Billing on roll's
machines"), wired end to end:

- **The account** is the namespace of the workspace project a sandbox was made for, else of its
  owner (an org's roll code owner is the org's, a person's own is theirs): `org_…` or `usr_…`, put
  in machines' create body as `account`. The operator's namespace is roll's own account (`roll`):
  billing records none of its usage and pushes it no quotas.
- **Before each create**: `check_spend` (402 `spend_cap_reached` to the API's create, with the
  limit), then `ensure_account`, so the account's quotas are at machines before its first machine.
- **A project that moves** into an org moves its sandboxes' machines: the next look (kicked at the
  workspace's `project.transfer`) ensures the org's account and calls
  `PUT /v1/machines/{id}/account`. Usage from then is the org's.
- **Limits are the plan's**, enforced by machines from the quotas billing pushed: its 429
  (`limit_reached`, `rate_limited`), 403 (`size_not_allowed`, `account_suspended`) and 402 are kept
  on the sandbox as its `plan_limit`, which the canvas names with a link to the account's billing
  page (`/dashboard/settings/billing` or `/dashboard/orgs/<org>/billing`). A 429 is tried again after its
  `Retry-After`; the others hold until the plan changes.
- **No money in the machines backend**: sizes are `standard`, `large`, `xlarge`, `vm` and
  `vm-large` with no price of their own; what the canvas shows an hour of one is
  `Prices::hour` here, and what's charged is this feed's.
- **Sandboxes per owner** (`ROLL_SANDBOX_MAX_PER_OWNER`) don't hold roll's own account
  (`Billing::unlimited` for the owner's account): it may have as many as an owner may have
  machines, and the list's `max` says so.

Tests: `crates/code-control/tests/sandboxes.rs` (a fake workspace, real billing on SQLite, a mock
machines service).

### CI prices

One rate: **$0.0006 per vCPU-minute**, with 4 GB of memory to each vCPU. A check or job of 2 vCPU and 8 GB
is $0.0012 a minute, billed by the millisecond. No fee per start, no minimum, no markup elsewhere. A
check that asks for more memory than its vCPUs bring pays for the vCPUs that would
(`crates/roll-billing/src/ci.rs`).

| plan | free minutes a month | vCPUs at once |
| --- | --- | --- |
| free | 2,000 | 16 (8 jobs of 2 vCPU) |
| pro | 4,000 | no limit |
| team | 20,000 | no limit |
| scale | 100,000 | no limit |
| enterprise | per contract | no limit |
| internal | nothing is charged | no limit |

- A free minute is one of a 2 vCPU check: a 4 vCPU one uses two. They come off before included usage
  is spent, and don't roll over.
- roll's own checks ([ci-hosted.md](code/ci-hosted.md)) and GitHub Actions jobs
  ([ci-actions.md](code/ci-actions.md)) are the same price, and share the minutes and the vCPUs.
- Paid plans run as many jobs at once as they have. When roll's machines are full, jobs wait and accounts
  take turns ([ci-hosted.md](code/ci-hosted.md#when-rolls-machines-are-full)). Waiting is free.
- On free, jobs past the vCPUs wait in order. The operator can hold any account to a number, or let a free
  one have more, with `ci_vcpus` (`roll billing terms org_… --ci-vcpus 64`); a plan's own limit is in
  `ROLL_BILLING_PLANS`.
- **Never charged:** checks roll skipped, roll's own failures and what they repeat, roll's audits
  and probes, starting or waking a machine, and checks on your own runners.
- On free, checks stop when the minutes are used up. On other plans they go on at list price up to
  the spend cap. Either way the check says why it doesn't run.
- The spend cap is what holds a bill down, so it counts what hasn't been reported yet and GitHub jobs that
  still run. Once it's reached nothing new starts, and GitHub jobs that have run for more than 30
  minutes are stopped; shorter ones may end.

roll code reports a repo's time in blocks of ten minutes, never a row per run.

### roll packages

roll packages (docs/packages/README.md, "Metering") is the first product to push its usage with
`Billing::record` rather than a `Feed`: per owner and day, after the day ends, stored GB-hours
(`packages:stored:<owner_id>:<day>`, at roll storage's $0.023 / GB-month) and egress
(`packages:egress:<owner_id>:<day>`, at $0.09 / GB; roll apps' pulls are internal and free). The
account is the owner's (`org_…` or `usr_…`); an owner the operator made for roll itself has none,
and nothing is recorded. `check_spend` comes before each new upload session or cross-repository
mount (`403 DENIED`, `spend_cap_reached`); pulls are never refused for spend.

### roll apps

What an account with a plan uses of roll apps is on its bill at roll apps' prices (docs/apps/README.md,
"Prices"): CPU, memory, network, builds, and kept logs and build caches, a line for each and project.
The node that checks spending (`apps:spend`) says every 30 s what each project used on each of the last
three days so far, and `Billing::meter` bills what that grew by: once however often it's said, and to
whoever had the project then. Its services stop when `check_spend` says its plan covers no more, and
are back within a minute of it covering them again.

An account on `free` isn't billed for apps: it has `ROLL_APPS_ACCOUNT_USD` a month of them
(docs/apps/README.md, "An account's allowance"), a person's shared with the orgs they made too, apart from `free`'s included usage. An account that owes is
held to `free`'s included usage in apps too, not to the allowance.

### roll sqlite and roll mysql (proposed)

Neither reports to billing yet, and neither is on roll.sh. What they'd charge is proposed:

| line | list price | what it costs roll (S3 Standard, us-east-1) |
| --- | --- | --- |
| stored | $0.25 per GB-month | $0.023, for about 2 GB kept a GB of data |
| rows written | $1.00 per million | an upload of the node's log holds every commit of 50 ms and is $0.000005: $5.00 per million commits that are each alone in theirs, cents when databases share it |
| rows read | $0.001 per million | CPU, and $0.0004 per 1,000 reads that miss the caches |
| waking | nothing | $15 per million with one write |

Lone commits lose money at $1.00 a million rows. The loss is bounded, since a node uploads at most 20
times a second, about $260 a month. Usage counts commits and wake-ups by database and day
(`GET /v1/{sqlite,mysql}/databases/{id}/usage`), so the prices are decided on real numbers.
[docs/databases/README.md](databases/README.md) has the arithmetic.

### Products that plug in next

Each reports `Usage` at its own list prices, through a `Feed` or `record`, and calls `check_spend`
before paid work: storage (GB-months, requests, egress),
Postgres (compute time and storage), search, streams and queues, roll sqlite and roll mysql (storage, rows read, rows
written: prices proposed, docs/databases/README.md "What it costs, and proposed prices"), roll code's
reviews (the model's tokens at list). roll code's per-owner billing (`/v1/code/owners/{owner}/billing`) moves onto the
account then.

## Stripe

Behind the `Stripe` trait (`crates/roll-billing/src/stripe.rs`); tests use a fake. Stripe's URL is
roll's, never a tenant's.

- **Customers**: one per account, made on first Checkout or portal, with
  `metadata.roll_account` (idempotency key `roll-customer-<account>`).
- **Checkout** (`mode=subscription`) for pro, team or scale, with `ROLL_STRIPE_PRICE_<PLAN>`. Paid
  plans are for businesses, so it asks for the business's name, its address and (if it has one) its
  VAT number, and for a yes to the terms. Its
  return pages are `<web>/dashboard/orgs/<org>/billing` (an org) or `<web>/dashboard/settings/billing` (a
  person's own). An account with a subscription changes plan in the portal. **Plans run with the
  calendar month**, as usage does (`billing_cycle_anchor`): the first payment is for the days left
  of this one. With less than $0.60 of it left the plan starts, and is first paid, on the 1st
  (`starts`), and in a month's last half hour there's nothing to buy (409).
- **The billing portal**: payment methods, invoices, plan changes and cancelling.
- **The webhook** (`POST /v1/billing/stripe/webhook`): `Stripe-Signature` checked (HMAC-SHA256 of
  `<t>.<body>`, 5 minutes' tolerance either way), each event applied once by its id:

  | event | effect |
  | --- | --- |
  | `customer.subscription.created` / `.updated` | which plan, by its price, and what it's paid with; whether it's paid for is its invoices' |
  | `customer.subscription.deleted` | no subscription; its month stays what was paid for |
  | `invoice.paid` | what the month comes with, for a plan's; an amount paid earns big VMs |
  | `invoice.payment_failed` | [unpaid](#unpaid) |
  | `invoice.voided` | not owed |
  | `charge.dispute.created` | unpaid, unless it's only a question (`warning_…`) |
  | `charge.dispute.closed` | won: not owed |

  The account is the event's `metadata.roll_account` (an invoice's subscription's too), else its customer's (a dispute's is its
  charge's). Events come in any order: one of a subscription that already ended changes nothing, an
  invoice that was paid or voided stays so, and the end of a second subscription doesn't take the
  plan of the first.
- **Overage** is charged by roll, not by the subscription: each charge is a row of `billing_charges`
  first, then **an invoice of its own**, paid at once with what the plan is paid with (idempotency key
  `roll-usage-<account>-<period>-<n>`). An hour after a month ends, billing **settles** it: the plan,
  what was paid, the included usage, cap and overage are frozen in `billing_settled`, and what the
  month's charges didn't cover is the last one. Together they're the statement's `overage_due_usd`. An
  account without a Stripe customer (the operator's enterprise accounts) is settled `manual`.
- **A plan that ends** leaves its month what was paid for, to the month's end. What's used past that
  is charged to what the subscription was paid with.

### Configuration

| variable | |
| --- | --- |
| `ROLL_STRIPE_SECRET_KEY`, `ROLL_STRIPE_WEBHOOK_SECRET` | both or neither; without them every billing route answers **503 `billing_off`** |
| `ROLL_STRIPE_PRICE_PRO`, `_TEAM`, `_SCALE` | Stripe price ids; a plan without one can't be bought (409) |
| `ROLL_STRIPE_PORTAL` | the billing portal's configuration (`bpc_…`); without it, the Stripe account's default |
| `ROLL_STRIPE_API_URL` (default `https://api.stripe.com`) | Stripe's API; a local stand-in in development ([Local development](#local-development)) |
| `ROLL_MACHINES_URL` (default `https://machines.roll.sh`), `ROLL_MACHINES_API_KEY` | machines' account API and usage feed |
| `ROLL_BILLING_PLANS` | a JSON file of plans replacing the defaults |

Secrets are never logged, returned, or put in an error: the configs' `Debug` leaves them out, and
HTTP errors are stripped of their URL. Every call to Stripe and machines has timeouts, follows no
redirects, and reads a bounded body.

### Turning it on

`scripts/stripe-setup.mjs` makes what roll needs in a Stripe account: the three plans with their
monthly prices, the ways to pay that work for them (cards, Apple Pay, Google Pay, Link, Amazon Pay,
and PayPal once it's connected in the Stripe account; not US bank accounts, whose payments take days
and can bounce), the billing portal (a smaller plan or a cancelled one takes effect at the end of the
paid month, a bigger one is charged at once), and the webhook with the events above. It can be run
again: it finds what it made by its `roll_plan`/`roll` metadata and changes only what differs. Try it on a sandbox's key first.

```sh
STRIPE_KEY_FILE=<a 0600 file with the key> node scripts/stripe-setup.mjs \
  --api https://api.roll.sh --web https://roll.sh --webhook-secret-to <a new file>
```

It prints the price ids and the portal's, and writes the webhook's signing secret to the file, which
Stripe shows only once. In the Stripe account itself: the terms' address under Public details
(Checkout refuses to open without it), and one subscription per customer under Checkout settings.

rolld's own key is a **restricted** one: write on Customers, Checkout Sessions, Customer portal and
Invoices, and nothing else. Accounts that used more than free includes before billing was on are held
to free's limits from the first pass: look at machines' usage by account first, and tell them.

Data: `billing.db` under `--home` on a node of its own, or the system database's `billing` schema
(shared by every node), through code_sql.

## API

Errors are `{"error", "code"?}`. A period is `YYYY-MM`, `current` or `last`.

| route | who | |
| --- | --- | --- |
| `GET /v1/billing/plans` | anyone | plans, quotas, machine list prices |
| `POST /v1/billing/stripe/webhook` | Stripe (its signature) | |
| `GET /v1/orgs/{org}/billing` | the org's members | the summary |
| `GET /v1/orgs/{org}/billing/days` | the org's members | the last 30 days' usage, a total a day (below) |
| `GET /v1/orgs/{org}/billing/statements/{period}` | owners, admins | a month's statement |
| `PUT /v1/orgs/{org}/billing/cap` | owners, admins | `{"cap_usd": "50" \| null}` |
| `POST /v1/orgs/{org}/billing/checkout` | owners, admins, signed in | `{"plan": "pro"}` → `{"url"}` |
| `POST /v1/orgs/{org}/billing/portal` | owners, admins, signed in | → `{"url"}` |
| `GET /v1/billing/me` | a signed-in person | their own account's summary |
| `GET /v1/billing/me/days`, `GET /v1/billing/me/statements/{period}`, `PUT …/cap`, `POST …/checkout`, `POST …/portal` | a signed-in person | as the org's, for their own |
| `GET /v1/billing/accounts` | the operator | every account |
| `GET /v1/billing/accounts/{account}` | the operator | a summary |
| `PATCH /v1/billing/accounts/{account}` | the operator | `plan` (any but `internal`, enterprise too), `price_usd`, `included_usd`, `quotas`, `cap_usd`, `big_vms`, `ci_vcpus` (CI at once, from 4); `null` back to the plan's; `internal`: `true`, `false` or `null` (who the account is) |
| `GET /v1/billing/accounts/{account}/statements/{period}` | the operator | |

Who may call what is roll-access's (docs/permissions.md): the org routes are product `workspace`,
resource the org, read for the summary and the days and `admin` for the rest, so a member's session reads and an
owner's or admin's manages. A token of theirs reaches what its rules and their role both allow, but
Checkout and the portal are a person's session only (their URLs act as the account). `/v1/billing/me`
is a session's alone; `/v1/billing/accounts` is the operator's.

**Days**: `{"account", "start", "usd": [30 amounts]}`, `start` the first's unix day (UTC) and today
the last. What was used at list price, before the plan's included usage; a machine's hours count on
the days they ran. A month's free sleeping disk is off its sleeping days by the same share as on its
statement, so this month's past days can rise as more sleeps past the free amount. A minimum still
owed (a big VM's 10 minutes) is the month's, not a day's.

**Summary**:

```json
{
  "account": "org_…", "kind": "org", "paid_for": false, "paid_by": null, "orgs": [], "plan": "pro", "plan_name": "Pro",
  "price_usd": "20.000000000", "included_usd": "20.000000000", "asleep_free_gb": 40, "period": "2026-12",
  "usage_usd": "23.100000000", "included_applied_usd": "20.000000000", "overage_usd": "3.100000000",
  "cap_usd": "40.000000000", "cap_default": true, "capped": false, "subscribed": true,
  "elsewhere_usd": "0.000000000", "charged_usd": "0.000000000", "charged_every_usd": "20.000000000",
  "past_due_since": null, "on_free_limits": false, "starts": null, "big_vms": false, "custom": false,
  "internal": null, "internal_mark": null,
  "ci": { "free_minutes": 4000, "used_minutes": 1240.4, "vcpus": null }
}
```

`price_usd` is the plan's for a whole month, `included_usd` what this month comes with (what was paid
for it). `charged_usd` is the overage charged so far, and `charged_every_usd` how much adds up before
it is (`null` without a subscription). `past_due_since` is since when an invoice isn't paid, and
`starts` the month a plan begins that was bought too late to be charged for this one; with either,
`on_free_limits` is true.

`ci` is the plan's free CI minutes a month, the minutes used so far (of a 2 vCPU check, the free ones
first) and how many vCPUs may work at once (`null`: no limit).

`paid_for` says another org pays: then `plan` is that one's, price, included and overage are 0, `cap_usd` is
`null`, and `usage_usd` is what this one used. `paid_by` is that org (`{account, name, display_name}`, `null`
for somebody who may not know of it). `orgs` is what each org on this account's bill used, its own first
(`{account, name, display_name, usage_usd}`; those the reader may not know of are one entry of `null`s), and
empty when it pays for nobody.

`internal` is why the account is roll's own (`roll`, `admin`, `operator`, `marked`) or `null`;
then `plan` is `internal` (`"Internal"`), price, overage and due are 0, `cap_usd` is `null` and
`capped` false. `internal_mark` is the operator's mark (`true`, `false`, or `null`). The operator's
list (`GET /v1/billing/accounts`) has `internal` too.

**Statement**: `account, period, plan, state` (`open` | `settled`), `lines` (`product, resource,
description, quantity, unit, amount_usd, free_usd, org, paid`: `free_usd` is already off `amount_usd`; `org`
is whose it is when this account pays for another's; `paid` lines are this org's that another paid for, in no
total but `paid_usd`), `orgs` (as the summary's), `paid_usd`,
`asleep_free_gb, asleep_free_usd` (the plan's free sleeping disk, and the lines' `free_usd` added up), `usage_usd, price_usd, included_usd,
included_applied_usd, overage_usd, cap_usd, capped, overage_due_usd, total_due_usd, charged_usd` (the
overage charged so far), and `invoice` (`{state: "charged" | "manual"}` once settled with something
due, else `null`).

The CLI is `roll billing` (`show`, `statement [PERIOD]`, `cap USD|default`, `plan PLAN`, `portal`,
`plans`; `--org ORG`, else the person's own; the operator's `accounts` and `terms ACCOUNT`, with
`--internal on|off|auto` for roll's own). The dashboard's client is
`apps/dashboard/src/lib/billing-api.ts`. MCP has `workspace_get_org_billing`, `workspace_get_org_billing_days` and
`workspace_get_org_statement`; the cap, Checkout and the portal are a person's calls.

### The dashboard

`/dashboard/orgs/<org>/billing` (an org's) and `/dashboard/settings/billing` (the signed-in person's own),
`components/billing/`; the org's settings and the owner page link there.

- **Plan**: the plan, its price, included usage and main limits; a compare-plans table from
  `GET /v1/billing/plans` (free, pro, team, scale, enterprise "talk to us"). An account without a
  subscription buys a plan through Checkout; one with a subscription switches or cancels in the
  portal.
- **This month**: included usage used and left as a meter (the cap's room hatched, a tick where the
  month is heading), the overage so far and the month's end at this rate, and the spend cap, with
  what happens at it: machines sleep, nothing is deleted.
- **The last 30 days**: what each day cost, as a chart.
- **Where it went**: each product, dearest first, and under it what it was spent on, by name (a
  computer's, a repository's). What's no longer in the account's lists is one line with its sum,
  never an id.
- **By organisation**: what each org on its bill used, its own first. An org that's paid for shows its usage and
  who pays, with no plan, cap or upgrade.
- **Statements**: past months, each opening to its lines and totals as the API gives them (shown to
  the cent, exact in the title), and a CSV of the same.
- **States**: a payment that failed, a plan that starts next month, held at the cap, and billing not set up (503
  `billing_off`: "billing isn't set up on this server").
- Members read the plan and this month; owners and admins (and a person for their own) also see
  spend by resource and the statements, and change the plan and the cap. The API decides either way.
- **roll's own** (`internal`): the plan is "Internal · free" with why, this month is the usage at
  list price with $0 due, and there's no upgrade, payment, cap or plan table; spend and statements
  show as for anyone.
- Home's month and the sidebar's month meter read the selected context's summary
  (`lib/billing-summary.ts`), and fall back to the workspace's estimate where billing is off.

## Flows

- **Upgrade**: an owner picks pro on `/dashboard/orgs/acme/billing` → Checkout → Stripe sends
  `customer.subscription.created` → the plan is pro, its quotas pushed to machines.
- **A month**: machines report usage → billing prices it per account → the summary shows usage
  against included and the cap → overage is charged each time it adds up to a step → an hour after
  the month ends it's settled and the rest charged.
- **The cap**: usage reaches included + cap → machines suspended, other products answer 402 → an
  admin raises the cap (or the month turns) → resumed.
- **A failed payment**: free's limits at once, machines asleep → paid in the
  portal → `invoice.paid` → the plan's limits again.

## Tables

| table | |
| --- | --- |
| `billing_accounts` | id, plan, the operator's price / included / quotas, cap, big VMs, CI vCPUs at once, Stripe customer and subscription, the subscription that ended last, what it's paid with, unpaid since, fell back, suspended, what was last pushed, the operator's `internal` mark, whose free month it's on (`person`) |
| `billing_usage` | line items by key: account, period, product, resource, description, quantity, unit, amount, sleeping GB-milliseconds, the org that used it when another pays |
| `billing_floors` | minimums by key (a big VM's run): quantity so far, the minimum, the rate |
| `billing_cursors` | each feed's cursor |
| `billing_meters` | what a product's meter said last, by key: what it grows by is billed |
| `billing_stripe_events` | webhook events applied, by id |
| `billing_settled` | a month frozen per account: terms (the free sleeping disk too), overage, cents due, how it's charged |
| `billing_invoices` | Stripe's invoices (and disputes) by id: account, month, the plan and how much of it was paid, `paid`, `failed` or `void` |
| `billing_charges` | overage charged, by account, month and number: cents, what it's paid with, its invoice once Stripe has it |

Every read-then-write is one code_sql write; a write closure only touches the database, and calls to
machines and Stripe happen after it returns.

## Tests

`crates/roll-billing/tests/billing.rs` (a fake Stripe, a fake machines server, no outside call):
list prices to the nano-dollar, sleeping disk free up to the plan's, included usage then overage, a big VM's 10 minutes per start counted
by run, the spend cap suspending and resuming, quotas pushed on change and at boot, Checkout and the
portal, the webhook refused unsigned and applied once, an unpaid invoice putting the account on
free's limits at once and paying it bringing the plan back, a month coming with what was paid for it,
overage charged as it adds up and together equal to the statement, a refused charge (and a Stripe
that's down) stopping the account, a disputed payment owed again, a plan that ends charged for its
last month, and roll's own accounts free and held to
nothing (roll's org, an admin, the operator's mark on and off). The gate's auth matrix is
`crates/rolld/tests/auth.rs` (`an_orgs_billing_is_read_by_its_members_and_run_by_its_admins`,
which also has rolld's answer of who is roll's own: an admin made one, and the operator's org
`roll`). The
pages are `apps/dashboard/src/components/billing/billing-page.test.tsx`: a plan bought through
Checkout, the cap editor for owners and admins only, a statement's totals as the API gives them,
and roll's own shown free with nothing to buy, pay or cap. roll code's sandbox limit for roll's own
is `crates/code-control/tests/sandboxes.rs::rolls_own_account_is_held_to_no_sandbox_limit`.

## Local development

Billing runs end to end on one computer with stand-ins for Stripe and machines and no keys:
`scripts/billing-fakes.mjs` (Node, no dependencies) serves both. Its Checkout and portal are pages
that send rolld the signed webhooks Stripe would (pay, switch plan, cancel, fail a payment, pay the
invoice), and its machines feed is filled by `POST /fake/usage`. `GET /fake/state` on either port
shows what it holds. Never put a real Stripe key here: the stand-in only takes `sk_test_…`.

```sh
node scripts/billing-fakes.mjs   # Stripe on :12111, machines on :12112

ROLL_STRIPE_SECRET_KEY=sk_test_local ROLL_STRIPE_WEBHOOK_SECRET=whsec_local \
ROLL_STRIPE_PRICE_PRO=price_pro ROLL_STRIPE_PRICE_TEAM=price_team ROLL_STRIPE_PRICE_SCALE=price_scale \
ROLL_STRIPE_API_URL=http://127.0.0.1:12111 \
ROLL_MACHINES_URL=http://127.0.0.1:12112 ROLL_MACHINES_API_KEY=mk_local \
ROLL_MACHINES_IMAGE=ghcr.io/roll-sh/agent@sha256:0000000000000000000000000000000000000000000000000000000000000000 \
ROLL_WEB_URL=http://localhost:3000 rolld …
```

(`ROLL_MACHINES_API_KEY` also makes machines the sandboxes' backend, which needs a digest-pinned
`ROLL_MACHINES_IMAGE`; the stand-in doesn't run sandboxes.) The fakes' own settings are the same
variables (`ROLL_STRIPE_WEBHOOK_SECRET`, `ROLL_MACHINES_API_KEY`, the price ids), plus `ROLL_URL`
(rolld, default `http://127.0.0.1:7070`).

Usage for an account goes in as machines' intervals; billing's next pass (every 30 seconds) prices
it, and a past month with usage is settled an hour after it ends, its overage paid at the stand-in
on an invoice of its own:

```sh
curl -s -X POST http://127.0.0.1:12112/fake/usage -H 'content-type: application/json' -d '{"intervals": [
  {"account": "org_…", "machine": "mch_web", "tier": "shared", "vcpus": 2, "memory_mb": 4096,
   "disk_gb": 8, "state": "running", "started_at": "2026-11-01T00:00:00Z", "ended_at": "2026-11-30T00:00:00Z"}]}'
```

## Deferred

- **Deleting free accounts' unused disks**: free keeps every sleeping disk for good, even when its
  owner never comes back. Planned: deleted after 30 days without use, emails first.
- **Other products' usage and 402s**: storage, Postgres, search, streams, queues and code
  reviews report `Usage` and call `check_spend` ([Products that plug in next](#products-that-plug-in-next)).
- **Per-account work in the tick**: every account is synced on each pass; at scale this becomes a
  queue of changed accounts.
- **Enterprise** (the seams are in place: plan `enterprise`, the operator's `PATCH` of price,
  included, quotas, cap and big VMs, and settled months marked `manual` without a Stripe customer):
  - **commitments**: a yearly amount spent like included usage; buys room and guarantees, never a
    lower rate;
  - **invoice billing**: net terms instead of a card, from the settled months;
  - **dedicated hosts**: machines' `dedicated` field is in the feed and ignored until priced;
  - **guaranteed room**: capacity held for an account, priced as reserved;
  - **SLA credits**: from `/v1/availability`, as a negative adjustment on a settled month.
- **Seats, tax, currencies other than USD, credits and coupons**: not planned for v1; no discounts.
