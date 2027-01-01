/**
 * The marketing site's catalogue: every product, what it's compatible with, what it does and the
 * terminal scenes that show it. Every claim and number here is from the product's own docs (the
 * file is named next to each measured number); measured numbers are local runs and say so. Keep it
 * that way: nothing goes here that the repo doesn't back.
 */
import {
  ArrowRightLeft,
  Blocks,
  Bot,
  Box,
  CalendarClock,
  CheckCheck,
  Cog,
  Copy,
  Database,
  Eye,
  Fingerprint,
  Flag,
  GitBranch,
  GitCommitHorizontal,
  GitMerge,
  HardDrive,
  History,
  Import,
  Inbox,
  KeyRound,
  Laptop,
  Layers,
  Link2,
  ListOrdered,
  MessageSquare,
  Moon,
  Network,
  Plug,
  Receipt,
  Rocket,
  Route,
  Rows3,
  Scale,
  Search,
  Send,
  ShieldAlert,
  ShieldCheck,
  Shuffle,
  SquareTerminal,
  Undo2,
  UserCheck,
  Users,
  Waves,
  Waypoints,
  Workflow,
  Zap,
  type LucideIcon,
} from "lucide-react";

import { PLANS } from "./plans";
import { demoSandboxPrice } from "./sandbox-sizes";

// Standard shared machine on roll's fleet (docs/billing.md, "Machine prices"). No credits or plan fees.
export const SANDBOX_RATE = demoSandboxPrice("shared", 2, 4, 8);

/** Sleeping disk each plan has for free, in GB kept all month. */
export const ASLEEP_FREE_GB = PLANS.map((p) => ({ plan: p.name, gb: p.asleepGb }));

/** What apps cost in dollars (docs/apps/README.md, "Metering"): a second of a vCPU and of a GB of memory, a GB sent out, a build's minute, a GB stored for a month. */
export const APP_RATES = { vcpuSecond: 0.000012, gbSecond: 0.000004, sentGb: 0.05, buildMinute: 0.005, storedGb: 0.1 };
/** An app's dollars an hour while one of it runs, at the size it's made with: half a vCPU and 512 MB. */
export const APP_HOUR = (0.5 * APP_RATES.vcpuSecond + 0.5 * APP_RATES.gbSecond) * 3600;
/** What an account's apps may use in a month at no charge before they're paused (`AppsAccountUsd`, deploy/aws). */
export const APPS_FREE_USD = 10;

export const INSTALL = "curl -fsSL https://roll.sh/install.sh | sh";

/** What someone pastes into their coding agent: the page it names tells the agent the rest, sign-up too. */
export const AGENT_PROMPT = "Read https://roll.sh/SKILL.md and set me up on roll.";

/** roll's MCP server, where an agent finds the tools it needs by searching them (docs/mcp.md, "Search mode"). */
export const MCP_URL = "https://api.roll.sh/v1/mcp?tools=search";

export type GroupId = "data" | "messaging" | "build" | "platform";

export const GROUPS: { id: GroupId; name: string }[] = [
  { id: "data", name: "Data" },
  { id: "messaging", name: "Messaging" },
  { id: "build", name: "Build & run" },
  { id: "platform", name: "Platform" },
];

export interface Product {
  slug: string;
  name: string;
  group: GroupId;
  icon: LucideIcon;
  /** What it speaks, in a few words. */
  compat: string;
  /** What it is, for someone who's never heard of it. */
  what: string;
  /** What people use for this today. */
  insteadOf: string;
  tagline: string;
  blurb: string;
  features: { icon: LucideIcon; title: string; body: string }[];
  dashboard?: string;
  /** What isn't there yet, said plainly. */
  status?: string;
}

export const PRODUCTS: Product[] = [
  {
    slug: "postgres",
    name: "Postgres",
    group: "data",
    icon: Database,
    compat: "Postgres 18",
    what: "A Postgres database for your app.",
    insteadOf: "Amazon RDS, Neon, Supabase's database",
    tagline: "Give every bot its own Postgres.",
    blurb: "A database that sleeps when nobody is connected, with a copy for every bot and every minute of the last seven days to go back to.",
    // docs/cloud/README.md, "Postgres on the fleet": roll's own engine, version 18, no read replicas or pooled address.
    features: [
      { icon: GitBranch, title: "A copy for every bot", body: "All of your data at an address of its own, from now or from any minute of the last seven days." },
      { icon: History, title: "Back to any minute", body: "Put your database back to just before it went wrong. What it was until then is kept." },
      { icon: Moon, title: "Sleeps when idle", body: "Five minutes after the last connection closes. The next one wakes it." },
    ],
    dashboard: "/dashboard",
    // Only roll's own admins can make one there (`ROLL_PG_TRIAL`): delete this line once everyone can.
    status: "You can’t make a Postgres on roll.sh yet: we’re trying it out ourselves first.",
  },
  {
    slug: "redis",
    name: "Redis",
    group: "data",
    icon: Zap,
    compat: "Redis and Valkey clients, RESP2 and RESP3",
    what: "A Redis cache and key-value store.",
    insteadOf: "ElastiCache, Upstash, Redis Cloud",
    tagline: "Redis, durable on object storage, at zero when idle.",
    blurb: "Tested byte for byte against Valkey 9.2. Many tenants share a node, and an idle database costs only its storage.",
    features: [
      { icon: Plug, title: "Any client", body: "RESP2 and RESP3 over TCP or TLS with SNI, and an Upstash-compatible REST API for the edge." },
      { icon: HardDrive, title: "Durable", body: "Writes are kept on object storage, with an optional sync mode that acknowledges only once they're there." },
      { icon: GitBranch, title: "Branches from any second", body: "Branch a database as it was at any moment in its retention window, without copying it." },
      { icon: Copy, title: "Read replicas", body: "Add read replicas for read-heavy traffic." },
    ],
    dashboard: "/dashboard",
  },
  {
    slug: "nosql",
    name: "NoSQL",
    group: "data",
    icon: Rows3,
    compat: "ScyllaDB 2026.3, Cassandra 5.0, DynamoDB",
    what: "A database for tables with millions of rows.",
    insteadOf: "Cassandra, ScyllaDB, DynamoDB",
    tagline: "A table that never ends.",
    blurb: "For the things you have millions of: messages, clicks, readings. It works like Cassandra or ScyllaDB, takes the DynamoDB SDKs too, and sleeps when nobody is connected.",
    // docs/nosql/architecture.md and preview-environments.md.
    features: [
      { icon: Rows3, title: "Kept by key", body: "Rows with the same key lie together, so asking by the key opens only those." },
      { icon: Import, title: "Bring what you have", body: "Copy the data of a running Cassandra or ScyllaDB over with one command, once or every day." },
      { icon: Moon, title: "Sleeps when idle", body: "Five minutes after the last connection closes. The next one wakes it." },
    ],
    dashboard: "/dashboard",
    // Not one of the products people are members of (`MEMBER_PRODUCTS`, crates/roll-auth/src/roles.rs), so
    // only roll's own admins can make one there: delete this line once everyone can.
    status: "You can’t make a NoSQL database on roll.sh yet: we’re trying it out ourselves first.",
  },
  {
    slug: "search",
    name: "Search",
    group: "data",
    icon: Search,
    compat: "Elasticsearch 9, OpenSearch 3.9",
    what: "Search for your shop, your app or your docs.",
    insteadOf: "Elasticsearch, OpenSearch, Algolia",
    tagline: "It knows what you meant.",
    blurb: "A search box for your shop, your app or your docs that puts up with mistakes. It works like Elasticsearch or OpenSearch, and sleeps when nobody searches.",
    // docs/search/README.md and guides/ecommerce.md, app-search.md, migrate-from-algolia.md.
    features: [
      { icon: Plug, title: "The clients you have", body: "The official Elasticsearch clients work. OpenSearch is there too, if that’s what you use." },
      { icon: GitBranch, title: "Try it on a copy", body: "Copy the whole search, as it is or as it was yesterday, and change it without touching the real one." },
      { icon: Moon, title: "Sleeps when idle", body: "Five minutes after the last search. The next one wakes it." },
    ],
    dashboard: "/dashboard",
  },
  {
    slug: "storage",
    name: "Storage",
    group: "data",
    icon: HardDrive,
    compat: "S3 API: aws-cli, boto3, rclone, mc",
    what: "S3-compatible object storage for files.",
    insteadOf: "Amazon S3, Cloudflare R2, MinIO",
    tagline: "S3 with branches and an undo button.",
    blurb: "The S3 API your tools already use, with copy-on-write bucket branches and a recovery window for every delete and overwrite.",
    features: [
      { icon: GitBranch, title: "Branching buckets", body: "Branch a bucket for a preview or a migration. Nothing is copied until it changes." },
      { icon: Undo2, title: "Seven days to undo", body: "Deleted and overwritten objects wait in the trash, recoverable, before anything is gone." },
      { icon: Fingerprint, title: "Checksummed end to end", body: "Every object is verified on the way in and out. CopyObject moves a reference, not the bytes." },
      { icon: Blocks, title: "The whole API", body: "Versioning, Object Lock, lifecycle, IAM and STS, notifications, replication, S3 Express directory buckets." },
    ],
    status: "You can’t make a bucket on roll.sh yet: we’re trying it out ourselves first.",
    dashboard: "/dashboard",
  },
  {
    slug: "streams",
    name: "Streams",
    group: "messaging",
    icon: Waves,
    compat: "Kafka protocol, Kafka 4.1 tools",
    what: "Event streams your services publish and read.",
    insteadOf: "Kafka, Confluent, Amazon MSK",
    tagline: "Write it once. Everyone reads it.",
    blurb: "A stream keeps what happens, in the order it happened. Every bot and service reads all of it, each at its own place and in its own time.",
    // crates/stream-broker/README.md; a topic's `retention.ms` is seven days unless told otherwise (src/topic_config.rs).
    features: [
      { icon: Plug, title: "Your Kafka clients", body: "The clients and tools made for Kafka connect as they are. A web request writes and reads too." },
      { icon: CheckCheck, title: "Nothing is used up", body: "Reading takes nothing out. Whoever stops goes on from the same place, and a new reader can start with the oldest." },
      { icon: GitBranch, title: "A copy to try things on", body: "Branch a stream and a test reads what really happened, without touching the real one." },
    ],
    dashboard: "/dashboard",
    // Only roll's own admins can make one there (docs/members.md, "streams, NoSQL, queues, tasks"): delete this line once everyone can.
    status: "You can’t make a stream on roll.sh yet: we’re trying it out ourselves first.",
  },
  {
    slug: "queues",
    name: "Queues",
    group: "messaging",
    icon: Inbox,
    compat: "RabbitMQ 4: AMQP, MQTT, STOMP",
    what: "Message queues between your services.",
    insteadOf: "RabbitMQ, Amazon MQ, CloudAMQP, SQS",
    tagline: "Whoever’s free takes the next one.",
    blurb: "A queue keeps your jobs in line and hands each one to a single bot. Once it’s done it’s gone, and if the bot quits halfway another one gets it.",
    // docs/queues/README.md and http-api.md.
    features: [
      { icon: Plug, title: "Works like RabbitMQ", body: "Code you have for RabbitMQ only needs a new address. Devices, older programs and plain web requests use the same queue." },
      { icon: ArrowRightLeft, title: "Nothing gets lost halfway", body: "A job goes back to the front of the line if whoever had it stops before it’s done." },
      { icon: Moon, title: "Sleeps when idle", body: "Five minutes after the last connection closes. The next one wakes it." },
    ],
    dashboard: "/dashboard",
    // Only roll's own admins can make one there (docs/members.md, "streams, NoSQL, queues, tasks"): delete this line once everyone can.
    status: "You can’t make a queue on roll.sh yet: we’re trying it out ourselves first.",
  },
  {
    slug: "tasks",
    name: "Tasks",
    group: "messaging",
    icon: CalendarClock,
    compat: "HTTP messages, schedules, workflows",
    what: "Background jobs, cron and durable workflows.",
    insteadOf: "a job queue, cron boxes, a workflow engine",
    tagline: "Messages, schedules and durable workflows over HTTP.",
    blurb: "Publish to a URL and roll delivers it, with retries, delays and a dead-letter queue. An alternative to Cloud Tasks, QStash and Inngest.",
    features: [
      { icon: Send, title: "Reliable delivery", body: "Retries, delays and a dead-letter queue, signed with Standard Webhooks." },
      { icon: ListOrdered, title: "Queues with rules", body: "FIFO queues and rate limits for the APIs on the other end." },
      { icon: CalendarClock, title: "Schedules", body: "Cron in any time zone." },
      { icon: Workflow, title: "Workflows", body: "Inngest-style steps that survive restarts, and point-in-time restore of a cell." },
    ],
    status: "You can’t use Tasks on roll.sh yet: we’re trying it out ourselves first.",
    dashboard: "/dashboard",
  },
  {
    slug: "apps",
    name: "Apps",
    group: "build",
    icon: Rocket,
    compat: "A folder, a repo, a Dockerfile or an image",
    what: "Hosting for your own code: websites, APIs, workers, cron.",
    insteadOf: "Heroku, Railway, Fly.io",
    tagline: "Put your app online. Take it back in a click.",
    blurb: "Run one command in your folder and it has an address. The last ten versions are kept, and an app nobody visits costs nothing.",
    features: [
      { icon: Moon, title: "Sleeps when nobody visits", body: "Ten minutes after the last request it stops, and costs nothing until the next one starts it again." },
      { icon: Layers, title: "Every version kept", body: "The last ten. An old one goes back online without being built again." },
      { icon: Cog, title: "Workers and cron", body: "Background workers and scheduled jobs, beside your website." },
    ],
    dashboard: "/dashboard",
  },
  {
    slug: "previews",
    name: "Previews",
    group: "build",
    icon: Eye,
    compat: "From a pull request, a branch or your folder",
    what: "Your app a second time, with the change in it.",
    insteadOf: "a shared staging environment",
    tagline: "See the change before it’s live.",
    blurb: "Your app runs a second time, at an address of its own, with the change in it and a copy of your data. People leave notes on it, and the ones you name sign it off.",
    features: [
      { icon: Layers, title: "A copy of your data", body: "Whatever you do in a preview stays there. The mails it would have sent are caught." },
      { icon: MessageSquare, title: "Notes on the page", body: "Point at what’s wrong. The note lands on the pull request, and a bot can fix it." },
      { icon: UserCheck, title: "Signed off by people", body: "Name who has to look. The change can’t land until they have." },
      { icon: Moon, title: "It sleeps, then it’s gone", body: "Ten minutes after the last visit it stops. When the pull request closes, it’s deleted." },
    ],
    dashboard: "/dashboard",
  },
  {
    slug: "code",
    name: "Code",
    group: "build",
    icon: GitMerge,
    compat: "git smart HTTP v2, GitHub mirror",
    what: "Git hosting with a merge queue, built for agents.",
    insteadOf: "a git host plus a separate merge queue",
    tagline: "Source control for a world of agents. Keep the code rolling.",
    blurb: "Merges happen on the server, pull requests land without a checkout, and a merge queue keeps main green while dozens of agents push at once.",
    features: [
      { icon: Zap, title: "Lands in O(change)", body: "Server-side three-way merges: about 1,300 to 1,700 merges a second, from 64 agents on a laptop." },
      { icon: GitMerge, title: "A merge queue", body: "Only tested trees reach main. A failing pull request drops out without blocking the next." },
      { icon: Users, title: "Reviews in one place", body: "People, review apps, GitHub reviewers and roll's own reviewer, on one record with one set of rules." },
      { icon: GitCommitHorizontal, title: "git, derived", body: "Clone and push with plain git. Mirror to GitHub, fast-forward, commit ids intact." },
    ],
    dashboard: "/dashboard/code",
  },
  {
    slug: "agents",
    name: "Agents",
    group: "build",
    icon: Bot,
    compat: "Claude Code, Codex and ACP agents",
    what: "Your coding agents, run and watched from one place.",
    insteadOf: "agents in a dozen terminal tabs",
    tagline: "Every agent you run, on one canvas.",
    blurb: "Run Claude Code, Codex and ACP agents on your own machines or hosted sandboxes, with your own logins, and watch and steer them all from roll.",
    features: [
      { icon: Laptop, title: "Your machines", body: "roll agent up turns a laptop or a build box into a machine roll can run agents on. Provider logins never leave it." },
      { icon: Waypoints, title: "Threads on a canvas", body: "Delegations, handoffs and forks as cards and edges; approvals wait on one click." },
      { icon: Flag, title: "Checkpoints", body: "Work is checkpointed in a private git index, so a rollback never touches your own index or working files unasked." },
      { icon: Box, title: "Sandboxes", body: `A shared sandbox with 2 vCPUs, 4 GB of RAM and 8 GB of disk runs for $${SANDBOX_RATE.running.price_usd.toFixed(4)} an hour. Asleep it's free, up to ${ASLEEP_FREE_GB[0].gb} GB of disk on Free and ${ASLEEP_FREE_GB[1].gb} GB on Pro.` },
    ],
    dashboard: "/dashboard/agents",
  },
  {
    slug: "secrets",
    name: "Secrets",
    group: "platform",
    icon: KeyRound,
    compat: "roll run, 6 SDKs, Terraform, Kubernetes",
    what: "Secrets and environment variables, per environment.",
    insteadOf: "Doppler, Infisical, Vault, .env files",
    tagline: "Secrets that stay right when everything rotates.",
    blurb: "Versioned secrets and environment variables per project, linked to the roll resources they belong to, injected without touching a file.",
    features: [
      { icon: Link2, title: "Linked to resources", body: "A database's password is linked to the database, so a rotation updates every place that uses it." },
      { icon: History, title: "History", body: "Every value is versioned, with point-in-time rollback and an audit log in a hash chain." },
      { icon: SquareTerminal, title: "roll run", body: "Inject values into a process at start, and restart it when they change. Nothing is written to disk." },
      { icon: Blocks, title: "Everywhere", body: "Clients for TypeScript, Go, Python, Java, .NET and Ruby; a GitHub Action, Terraform, Kubernetes and Lambda." },
    ],
    dashboard: "/dashboard",
  },
  {
    slug: "access",
    name: "Access & MCP",
    group: "platform",
    icon: ShieldCheck,
    compat: "Claude Code, Cursor, VS Code, Codex and any MCP client",
    what: "Connect your agents, and pick how far they get.",
    insteadOf: "a pile of all-powerful API keys",
    tagline: "Let agents in. Not everywhere.",
    blurb: "An agent connects with one yes from you. It can work on its own, ask you before the big things, or only look, and you can shut it out at any time.",
    features: [
      { icon: ShieldCheck, title: "Three ways in", body: "Full access, ask first or read only. Finer rules when you want them." },
      { icon: UserCheck, title: "It asks you first", body: "Before it deletes, deploys or opens a secret. Your yes is for that one thing, once." },
      { icon: Network, title: "One address", body: "Every product is behind it, and your agent finds the tool it needs by itself." },
      { icon: ShieldAlert, title: "Leaked tokens stop working", body: "One that turns up in a commit on roll, or that GitHub finds, is revoked on the spot." },
    ],
    dashboard: "/dashboard/access",
  },
  {
    slug: "gateway",
    name: "Gateway",
    group: "platform",
    icon: Route,
    compat: "Messages, Responses, Chat Completions",
    what: "One address for all your AI plans and keys.",
    insteadOf: "LiteLLM, keys on every laptop",
    tagline: "Your AI plans, taking turns.",
    blurb: "Put your Claude, ChatGPT and other plans in one place and point every coding agent at it. When one hits its limit, the next takes over.",
    // docs/code/gateway.md: "Subscriptions", "Routing", "The public address", "Usage and cost".
    features: [
      { icon: Shuffle, title: "The next takes over", body: "When a plan or a key hits its limit, the work goes on with the next one in your order." },
      { icon: KeyRound, title: "A key for each person", body: "With its own models, tokens a day and end date. Taking one back stops only that one." },
      { icon: Receipt, title: "See who used what", body: "Tokens and cost, by person, computer and model." },
      { icon: Scale, title: "Sign-ins stay with you", body: "They’re kept on the computer the gateway runs on, never with roll. What a plan allows is between you and its provider." },
    ],
    dashboard: "/dashboard/agents",
  },
];

export const productHref = (slug: string) => `/products/${slug}`;

export const productBySlug = (slug: string) => PRODUCTS.find((p) => p.slug === slug);

