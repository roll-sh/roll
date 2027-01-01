import { OTHER_SANDBOXES } from "@/components/marketing/other-sandboxes";
import { APP_HOUR, APPS_FREE_USD, ASLEEP_FREE_GB, SANDBOX_RATE } from "../marketing";
import { PLAN, PLANS_OPEN, SANDBOXES_TODAY } from "../plans";
import { demoSandboxPrice, formatMonthly, HOURS_A_MONTH } from "../sandbox-sizes";
import type { Company, Need } from "./pages";
import { appMonth, dollars, type DayPlan, type Scene } from "./scene";

/**
 * What the comparison pages say, one record a company. Every line about somebody else was read on
 * their own page on `CHECKED_ON`, which the record's `sources` name; what couldn't be read there is
 * left out, and a row only one side has an answer for isn't shown. roll's side is what works on
 * roll.sh today, never what the repository can do beyond it.
 *
 * To check a company again: open its sources, correct its record, and move `CHECKED_ON` once all
 * of them were read.
 */
export const CHECKED_ON = "1 January 2027";

export interface Line {
  title: string;
  body: string;
}
export interface Step {
  title: string;
  body?: string;
  run?: string;
}
export interface Source {
  name: string;
  url: string;
}
export interface Compared {
  /** Which one to take, in two sentences that stand on their own. */
  answer: string;
  /** The same in a few words, for the page with all of them. */
  short: string;
  scene: Scene;
  /** The company's side of the need's rows (`ROWS`). */
  rows: Record<string, string>;
  /** What it has today and roll hasn't. */
  has: string[];
  theirs: Line[];
  ours: Line[];
  move: { lede: string; steps: Step[]; mind: string };
  questions: { q: string; a: string }[];
  sources: Source[];
}

/** How many sandboxes roll lets somebody have. */
const ROOM = PLANS_OPEN ? `On roll, Free keeps one awake and Pro ${PLAN.pro.awake}.` : `An account on roll can have ${SANDBOXES_TODAY} today.`;
const sandbox = formatMonthly(SANDBOX_RATE.running.price_usd);
const DEDICATED = demoSandboxPrice("vm", 2, 4, 8).running.price_usd;
const dedicated = formatMonthly(DEDICATED);
const awakeApp = dollars(APP_HOUR * HOURS_A_MONTH);
const hourly = (name: string) => OTHER_SANDBOXES.find((o) => o.name === name)!.hourly;
const monthly = (name: string) => dollars(hourly(name) * HOURS_A_MONTH);
/** An app of 512 MB on Railway: its memory, which is charged for as long as it runs. */
const RAILWAY_MEMORY = 0.5 * 0.00000386 * 3600;
/** Fly.io's shared-cpu-1x with 512 MB, by the hour. */
const FLY_HOUR = 3.69 / HOURS_A_MONTH;

/** roll's side of every table, by what it's for, and the order of the rows. */
export const ROWS: Record<Need, { label: string; key: string; roll: string }[]> = {
  apps: [
    { key: "price", label: "What a small app costs", roll: `Up to $${APPS_FREE_USD} of apps a month at no charge: about ${Math.floor(APPS_FREE_USD / APP_HOUR)} hours of half a processor and 512 MB. Past it they pause until next month, since paid plans can’t be bought yet.` },
    { key: "idle", label: "When nobody visits", roll: "It sleeps ten minutes after the last request and costs nothing." },
    { key: "wake", label: "The first visit after that", roll: "Waits about 25 seconds." },
    { key: "where", label: "Where it runs", roll: "The United States, one place." },
    { key: "data", label: "Databases and disks", roll: "Redis and search. No Postgres and no disks yet, so files and tables live somewhere else." },
    { key: "domain", label: "Your own domain", roll: "Not with HTTPS yet. An app answers at a name of its own under up.roll.site." },
    { key: "takes", label: "What you can put there", roll: "A folder, a repository, a Dockerfile or an image. Websites, APIs, workers and cron jobs." },
    { key: "undo", label: "Going back a version", roll: "Any of the last ten, without building again." },
    { key: "promise", label: "Uptime promise", roll: "None. roll is in beta." },
    { key: "papers", label: "Security reports", roll: "None yet." },
  ],
  sandboxes: [
    { key: "price", label: "2 vCPUs and 4 GB, never asleep", roll: `${sandbox} a month with shared processors, ${dedicated} with its own. An 8 GB disk is in it.` },
    { key: "idle", label: "While it sleeps", roll: `Free, up to ${ASLEEP_FREE_GB[0]!.gb} GB of disk on the free plan. Memory and files are kept.` },
    { key: "free", label: "To start with", roll: PLANS_OPEN ? "20 hours a month, one sandbox awake at a time." : `${SANDBOXES_TODAY} sandboxes at no charge today. Once paid plans open, Free has 20 hours a month with one awake at a time.` },
    { key: "long", label: "How long one may run", roll: "As long as you like. By default it’s deleted after three days without use, and you can keep it." },
    { key: "big", label: "The biggest one", roll: "4 vCPUs and 16 GB today. The biggest plans allow 16 vCPUs and 64 GB, which nobody can pick yet." },
    { key: "drive", label: "How you drive it", roll: "A command line, the dashboard, an MCP server and an HTTP API. No Python or JavaScript SDK." },
    { key: "runs", label: "What it runs", roll: "Linux. No Windows, no macOS and no GPUs." },
    { key: "where", label: "Where it runs", roll: "roll’s own servers, one place." },
    { key: "papers", label: "Security reports", roll: "None yet." },
  ],
  redis: [
    { key: "price", label: "What it costs", roll: "Not published yet." },
    { key: "idle", label: "When nobody uses it", roll: "It sleeps five minutes after the last client leaves, and keeps its data." },
    { key: "talk", label: "How your code reaches it", roll: "Any Redis client over TLS, or HTTP with the @upstash/redis package." },
    { key: "like", label: "What it’s like", roll: "Valkey 9.2, compared with it reply by reply." },
    { key: "extra", label: "Commands beyond Redis", roll: "None. No JSON, search or vector commands." },
    { key: "undo", label: "Backups", roll: "Every second of the last seven days: go back to one, or make a copy from it." },
    { key: "where", label: "Where it runs", roll: "The United States, one place." },
    { key: "promise", label: "Uptime promise", roll: "None. roll is in beta." },
    { key: "papers", label: "Security reports", roll: "None yet." },
  ],
  search: [
    { key: "price", label: "What it costs", roll: "Not published yet." },
    { key: "idle", label: "When nobody searches", roll: "It sleeps five minutes after the last search and wakes in milliseconds." },
    { key: "api", label: "Which API it speaks", roll: "Elasticsearch’s and OpenSearch’s. Their own clients work." },
    { key: "meaning", label: "Search by meaning", roll: "Yes, with a model that’s built in and knows many languages." },
    { key: "extra", label: "Around the search", roll: "Synonyms, pinned results and a web crawler. No visitor analytics and no A/B tests." },
    { key: "undo", label: "Backups", roll: "Any moment of the last 24 hours, and a snapshot a day for 14 days." },
    { key: "where", label: "Where it runs", roll: "The United States, one place." },
    { key: "promise", label: "Uptime promise", roll: "None. roll is in beta." },
  ],
  secrets: [
    { key: "price", label: "What it costs", roll: "No price per person. What secrets cost isn’t published yet." },
    { key: "count", label: "Who counts", roll: "Nobody. Plans are for an organization, however many are in it." },
    { key: "rotate", label: "Passwords that change by themselves", roll: "Yes, for databases, cloud keys and more." },
    { key: "dynamic", label: "Passwords made for one use", roll: "Yes, each with an end." },
    { key: "logs", label: "The record of who looked", roll: "Kept for at least 400 days, in a chain that shows if a line was changed." },
    { key: "code", label: "Open source", roll: "All of it, under Apache 2.0." },
    { key: "self", label: "On your own servers", roll: "Yes, at no charge." },
    { key: "promise", label: "Uptime promise", roll: "None. roll is in beta." },
    { key: "papers", label: "Security reports", roll: "None yet." },
  ],
  gateway: [
    { key: "price", label: "What it costs", roll: `The program is free. It runs on a computer of yours, or on a roll sandbox for about ${sandbox} a month.` },
    { key: "reach", label: "What it reaches", roll: "Anthropic, OpenAI, Azure, Bedrock, Vertex, OpenRouter, and any address that answers like Anthropic or OpenAI." },
    { key: "plans", label: "Plans you already pay for", roll: "Claude, ChatGPT, Copilot, Gemini, Kimi, xAI and others. When one reaches its limit, the next takes over." },
    { key: "apis", label: "Which APIs it answers", roll: "Messages, Chat Completions and Responses, and it translates between them." },
    { key: "limits", label: "Limits for each person", roll: "A key each, with the models, the tokens a day and an end date." },
    { key: "extra", label: "Checks on what’s sent", roll: "None." },
    { key: "code", label: "Open source", roll: "All of it, under Apache 2.0." },
    { key: "papers", label: "Security reports", roll: "None yet." },
  ],
};

const rollApp: DayPlan = { name: "roll", rule: { kind: "sleeps", after: 10 }, money: ({ hours }) => appMonth(hours), note: "Asleep ten minutes after the last visit. The first one after that waits about 25 seconds." };
const appDay = (...theirs: DayPlan[]): Scene => ({ kind: "day", unit: "visits", each: 1, theirs, ours: rollApp });
const month = (name: string, note: string): Scene => ({
  kind: "month",
  theirs: [{ name, hour: hourly(name), note }],
  ours: [
    { name: "Shared", hour: SANDBOX_RATE.running.price_usd, note: "Its processors are shared with other sandboxes." },
    { name: "Dedicated", hour: DEDICATED, note: "A virtual machine with its own processors and memory." },
  ],
});

const SIGN_IN: Step = { title: "Sign in to roll", body: "Install the command line and log in. Your browser asks whether it’s you.", run: "curl -fsSL https://roll.sh/install.sh | sh\nroll login" };
/** How an app gets here from a platform whose settings roll can read. */
const appMove = (name: string, token: string, from: string, mind: string): Compared["move"] => ({
  lede: `roll reads your ${name} app with your own token, which stays on your computer, and writes down what it found.`,
  steps: [
    SIGN_IN,
    { title: `Look at what ${name} has`, body: "Run it in your app’s folder. Nothing is written yet, and it says what it can’t carry over.", run: `${token}\nroll apps import ${from}` },
    { title: "Write it down and put it online", body: "Your app is now in roll.toml and its settings are in old.env. Take any database out of roll.toml first.", run: `roll apps import ${from} --write --vars-out old.env\nroll up --all --dry-run\nroll up --all` },
    { title: "Bring the settings", body: "Set them on the app, then delete the file.", run: "roll apps vars --from-file old.env -s web\nrm old.env" },
    { title: "Open it at its new address", body: `It answers under up.roll.site, and you can change the name. Leave your own domain with ${name}: roll has no HTTPS for it yet.`, run: "roll domains list" },
  ],
  mind: `Your own domain can’t come along yet: roll has no HTTPS for it, so an app that has to answer there should stay with ${name}. ${mind}`,
});
const KEEP_DATABASE = (where: string) => `Your database stays where it is, because roll has no Postgres yet: keep DATABASE_URL as it was${where}. An app that keeps files on a disk can’t move today.`;

const beta = (name: string) => ({ q: `Is roll as proven as ${name}?`, a: `No. roll is in beta: it’s young, it runs in one place in the United States, and it makes no uptime promise. For something a business depends on, ${name} is the safer choice today.` });
const secretsMove = (name: string, token: string, source: string, map: string, run: string): Compared["move"] => ({
  lede: `One command reads every environment from ${name} and puts it in roll. It prints names, never values.`,
  steps: [
    SIGN_IN,
    { title: "See what would come over", run: `export ${token}\nroll secrets import --from ${name.toLowerCase()} \\\n  --source ${source} --all-environments \\\n  --map ${map} \\\n  --create-environments --dry-run` },
    { title: "Bring it, then compare the two", body: "Run it again without --dry-run. Once more with --check in its place, and it tells you about any key that’s missing or different." },
    { title: "Change how your app starts", run: `${run} -- npm start    # before\nroll run -- npm start` },
  ],
  mind: `roll doesn’t write back to ${name}, so change a secret in one of the two only until you’ve moved.`,
});

export const RECORDS: Record<string, Compared> = {
  heroku: {
    answer: "Take Heroku if your app needs Postgres beside it, has visitors day and night, or has to run in Europe: $7 a month keeps it awake. Take roll if it’s a side project or something an agent made that often sits idle, because then it costs nothing.",
    short: "Heroku for an app that’s always busy and needs Postgres. roll for the ones that mostly sit idle.",
    scene: appDay(
      { name: "Basic", rule: { kind: "always" }, money: () => "$7 a month", note: "512 MB, never asleep." },
      { name: "Eco", rule: { kind: "sleeps", after: 30 }, money: () => "$5 a month", note: "Asleep after 30 minutes. The $5 covers 1,000 hours for all your Eco apps." },
    ),
    rows: {
      price: "$7 a month for a Basic dyno with 512 MB. Eco dynos are $5 a month together, for 1,000 hours.",
      idle: "Eco sleeps after 30 minutes. Basic stays awake. The price is the same either way.",
      where: "The United States or Europe. Ten more places in Private Spaces.",
      data: "Postgres from $5 a month, a Redis-like store from $3, and a marketplace of add-ons.",
      domain: "Yes, with a certificate that renews itself.",
      takes: "Code you push with Git, or a Docker image.",
      undo: "An earlier release, from the app’s history.",
      papers: "SOC 1, 2 and 3, ISO 27001, PCI and HIPAA.",
    },
    has: ["Your own domain, with HTTPS", "Postgres", "Add-ons", "Europe", "Private networks", "SOC 2"],
    theirs: [
      { title: "Your app has a database", body: "Heroku Postgres is a command away, from $5 a month. roll has none yet." },
      { title: "People come all day", body: "A Basic dyno is $7 whatever happens. On roll an app that never sleeps uses up its free share in about two weeks." },
      { title: "Nobody may wait", body: "The first visit to a sleeping app on roll takes about 25 seconds." },
    ],
    ours: [
      { title: "It mostly sits there", body: "Ten idle apps on roll cost nothing. On Heroku you pay $5 or more before the first visit." },
      { title: "An agent builds it", body: "Your coding agent signs up, deploys and reads the logs by itself." },
      { title: "You want to read the code", body: "All of roll is open source." },
    ],
    move: appMove("Heroku", "export HEROKU_API_KEY=$(heroku auth:token)", "--from heroku --app my-app", KEEP_DATABASE("")),
    questions: [
      { q: "Is Heroku shutting down?", a: "No. In February 2026 Heroku said it would keep the platform running and stable, and its update of 4 December 2026 says nothing changes for customers who pay by card and that new ones are welcome. New Enterprise contracts are only for some." },
      { q: "Is roll cheaper than Heroku?", a: `For an app that sleeps most of the day, yes: it’s $0 on roll and $5 to $7 a month on Heroku. For one that never sleeps, no: the same size comes to ${awakeApp} a month on roll, and your account’s apps pause once they’ve used $${APPS_FREE_USD} in a month.` },
      beta("Heroku"),
    ],
    sources: [
      { name: "Heroku’s prices", url: "https://www.heroku.com/pricing" },
      { name: "Eco dynos and their hours", url: "https://devcenter.heroku.com/articles/eco-dyno-hours" },
      { name: "Regions", url: "https://devcenter.heroku.com/articles/regions" },
      { name: "Going back to a release", url: "https://devcenter.heroku.com/articles/releases" },
      { name: "Docker images", url: "https://devcenter.heroku.com/articles/container-registry-and-runtime" },
      { name: "Compliance", url: "https://www.heroku.com/compliance" },
      { name: "Heroku’s update on its future", url: "https://www.heroku.com/blog/an-update-on-heroku/" },
      { name: "Certificates for your domain", url: "https://devcenter.heroku.com/articles/automated-certificate-management" },
    ],
  },
  vercel: {
    answer: "Take Vercel for a website that should be fast everywhere, above all one made with Next.js: it answers from 126 places and only charges for the processor while your code works. Take roll for things that aren’t a website, like a worker or a container, and for a place where your agents work next to what they build.",
    short: "Vercel for a website with visitors all over the world. roll for workers, containers and agents.",
    scene: appDay({ name: "Hobby", rule: { kind: "moment" }, money: ({ visits }) => (visits > 1_000_000 ? "Past Hobby’s limits" : "$0 a month"), note: "On only while it answers, inside Hobby’s limits." }),
    rows: {
      price: "Hobby is $0 inside its limits: a million function calls, 4 hours of processor time and 100 GB of traffic a month. Pro is $20 a month, and that’s credit for usage.",
      idle: "Nothing runs and nothing is charged.",
      where: "Pages from 126 places in 51 countries. Your code in any of 19 regions.",
      data: "Postgres and others from its marketplace, run by partners like Neon.",
      domain: "Yes, with a certificate that renews itself.",
      takes: "Websites, functions and cron jobs. A server from a Dockerfile runs as a function, in beta.",
      undo: "The version before on Hobby, any version on Pro.",
      promise: "99.99% on Enterprise.",
    },
    has: ["Your own domain, with HTTPS", "126 places", "19 regions", "An uptime promise", "Postgres partners"],
    theirs: [
      { title: "It’s a website", body: "Pages come from a place near each visitor, and nobody waits for it to wake up. On roll the first visitor can wait 25 seconds." },
      { title: "It’s made with Next.js", body: "Vercel makes Next.js." },
      { title: "A company depends on it", body: "Enterprise promises 99.99%. roll promises nothing yet." },
    ],
    ours: [
      { title: "It runs for a long time", body: "A function on Vercel stops after 300 seconds on Hobby and 800 on Pro. A worker on roll has no such limit." },
      { title: "You want a plain server", body: "Your container runs as it is, as one long process." },
      { title: "Agents do the work", body: "Each one gets its own Linux computer, beside the app it builds." },
    ],
    move: appMove("Vercel", "export VERCEL_TOKEN=<your token>", "--from vercel --project my-site", "Code that reads VERCEL_URL needs another name for it. A database from Vercel’s marketplace belongs to its own company, so it goes on working from roll."),
    questions: [
      { q: "Can roll run Next.js?", a: "Yes. roll sees that it’s Next.js, builds it and runs it as a server. It runs in one place in the United States, so visitors far away wait longer than on Vercel." },
      { q: "Is roll cheaper than Vercel?", a: `Both can be $0 for a small site. Vercel charges for the moments your code works, and roll for the minutes your app is awake, so a site with a few visits all day long costs less on Vercel.` },
      beta("Vercel"),
    ],
    sources: [
      { name: "Vercel’s prices", url: "https://vercel.com/pricing" },
      { name: "The Hobby plan", url: "https://vercel.com/docs/plans/hobby" },
      { name: "Regions", url: "https://vercel.com/docs/regions" },
      { name: "How long a function may run", url: "https://vercel.com/docs/functions/limitations" },
      { name: "Containers", url: "https://vercel.com/docs/functions/runtimes/container" },
      { name: "Going back a version", url: "https://vercel.com/docs/instant-rollback" },
      { name: "Certificates for your domain", url: "https://vercel.com/docs/domains/working-with-ssl" },
    ],
  },
  railway: {
    answer: "Take Railway if your project has a database, a disk or services that talk to each other in private: it has all three, in four regions. Take roll for apps that stand alone and mostly sit idle, and for agents that need a cheap computer of their own.",
    short: "Railway for a whole project with databases. roll for apps that stand alone, and for agents.",
    scene: appDay(
      { name: "Always on", rule: { kind: "always" }, money: ({ hours }) => `${dollars(Math.max(5, hours * RAILWAY_MEMORY))} a month`, note: "Hobby starts at $5. This is the memory of 512 MB; the processor is added as it’s used." },
      { name: "Serverless", rule: { kind: "sleeps", after: 10 }, money: () => "$5 a month", note: "A switch for each service. Asleep 5 to 10 minutes after it last sent anything. $5 is Hobby’s minimum." },
    ),
    rows: {
      price: "Free has $5 of usage a month. Hobby is at least $5 a month and Pro at least $20, both with as much usage in them.",
      idle: "It stays on, unless you switch on Serverless. Then it sleeps after 5 to 10 minutes without outgoing traffic.",
      where: "California, Virginia, Amsterdam and Singapore.",
      data: "Postgres, MySQL, MongoDB and Redis, and disks for your services.",
      domain: "Yes, with a certificate. Two for each service on Hobby, 20 on Pro.",
      undo: "An earlier deployment, from its menu.",
      promise: "A target of 99.99% on Pro.",
      papers: "SOC 2.",
    },
    has: ["Your own domain, with HTTPS", "Postgres", "MySQL", "MongoDB", "Disks", "Private networks", "Four regions"],
    theirs: [
      { title: "It’s more than one piece", body: "An app, its database and a worker in one project, with a private network between them. roll has neither the network nor the database yet." },
      { title: "It keeps files", body: "Railway has disks. An app on roll starts empty after every sleep." },
      { title: "Your visitors are in Europe or Asia", body: "Amsterdam and Singapore are on its list." },
    ],
    ours: [
      { title: "You have many small things", body: "Every app sleeps by itself. A connection to a database doesn’t keep it awake, only visits do." },
      { title: "You’d rather start without a card", body: `Each account has $${APPS_FREE_USD} of apps a month.` },
      { title: "Your agents need computers", body: `A sandbox with 2 vCPUs and 4 GB is ${sandbox} a month if it never sleeps.` },
    ],
    move: appMove("Railway", "export RAILWAY_API_TOKEN=<your token>", "--from railway --project my-project", KEEP_DATABASE(", with the public address Railway calls DATABASE_PUBLIC_URL, because the other one only answers inside Railway")),
    questions: [
      { q: "Does Railway sleep too?", a: "Yes, if you switch on Serverless for a service. It then sleeps 5 to 10 minutes after it last sent anything out, so an open database connection can keep it awake. Railway says the first request after that can fail with a 502." },
      { q: "Is roll cheaper than Railway?", a: `For idle apps, yes: $0 on roll against Hobby’s minimum of $5 a month. An app that never sleeps is cheaper on Railway, where 512 MB of memory comes to about ${dollars(RAILWAY_MEMORY * HOURS_A_MONTH)} a month plus the processor time it uses.` },
      beta("Railway"),
    ],
    sources: [
      { name: "Railway’s prices", url: "https://railway.com/pricing" },
      { name: "Plans", url: "https://docs.railway.com/pricing/plans" },
      { name: "Serverless", url: "https://docs.railway.com/deployments/serverless" },
      { name: "Regions", url: "https://docs.railway.com/deployments/regions" },
      { name: "Going back to a deployment", url: "https://docs.railway.com/deployments/deployment-actions" },
      { name: "Your own domain", url: "https://docs.railway.com/networking/domains/working-with-domains" },
    ],
  },
  render: {
    answer: "Take Render if you need Postgres, a disk or a place in Europe, or an app that’s always awake for $7 a month. Take roll if you have many small apps, because every one of them sleeps, and for the sandboxes your agents work in.",
    short: "Render for one app with a database. roll for many small ones, and for agents.",
    scene: appDay(
      { name: "Free", rule: { kind: "sleeps", after: 15 }, money: () => "$0 a month", note: "Asleep after 15 minutes, and about a minute to wake. 750 hours a month for all of them." },
      { name: "Starter", rule: { kind: "always" }, money: () => "$7 a month", note: "Half a processor and 512 MB, never asleep." },
    ),
    rows: {
      price: "$0 with 512 MB for 750 hours a month, or $7 a month for half a processor and 512 MB that stay on.",
      idle: "A free one sleeps after 15 minutes. A paid one stays awake.",
      wake: "Waits about a minute.",
      where: "Oregon, Ohio, Virginia, Frankfurt and Singapore.",
      data: "Postgres from $6 a month and a Redis-like store from $10. Disks at $0.25 a GB.",
      domain: "Yes, with a certificate that renews itself. Two on Hobby, 15 on Pro, then $0.25 a month for each.",
      papers: "SOC 2 Type II and ISO 27001.",
    },
    has: ["Your own domain, with HTTPS", "Postgres", "Disks", "Private networks", "Five regions", "SOC 2", "ISO 27001"],
    theirs: [
      { title: "Your app has a database", body: "Postgres is $6 a month, and there’s a free one that ends after 30 days." },
      { title: "It has to stay awake", body: `$7 a month does it. The same size comes to ${awakeApp} on roll.` },
      { title: "Somebody asks for papers", body: "Render has SOC 2 Type II and ISO 27001. roll has neither." },
    ],
    ours: [
      { title: "Workers and cron jobs are in it", body: `They’re apps like any other on roll, out of the same $${APPS_FREE_USD} a month.` },
      { title: "You don’t want to wait a minute", body: "A sleeping app on roll is there in about 25 seconds." },
      { title: "Your agents need computers", body: `A sandbox with 2 vCPUs and 4 GB is ${sandbox} a month if it never sleeps.` },
    ],
    move: appMove("Render", "export RENDER_API_KEY=<your key>", "--from render --service my-app", KEEP_DATABASE(", with its External Database URL, because the internal one only answers inside Render")),
    questions: [
      { q: "Which free plan is better?", a: `Render gives you 750 hours a month for web apps with 512 MB. roll gives you $${APPS_FREE_USD} of any app, which is about ${Math.floor(APPS_FREE_USD / APP_HOUR)} hours of half a processor and 512 MB, and wakes in about 25 seconds instead of a minute.` },
      { q: "Is roll cheaper than Render?", a: `Not for an app that’s always awake: $7 a month on Render, and ${awakeApp} for the same size on roll. For apps that sleep, both can be $0.` },
      beta("Render"),
    ],
    sources: [
      { name: "Render’s prices", url: "https://render.com/pricing" },
      { name: "What’s free on Render", url: "https://render.com/docs/free" },
      { name: "Regions", url: "https://render.com/docs/regions" },
      { name: "Your own domain", url: "https://render.com/docs/custom-domains" },
    ],
  },
  "fly-io": {
    answer: "Take Fly.io if your app should wake in two seconds, run close to people in several parts of the world or keep files on a disk. Take roll if you’d rather not size machines or write settings: your folder goes online with one command and sleeps by itself.",
    short: "Fly.io for apps close to people in many places. roll for one command and nothing to set.",
    scene: appDay(
      { name: "Stops when idle", rule: { kind: "sleeps", after: 5 }, money: ({ hours }) => `${dollars(hours * FLY_HOUR)} a month`, note: "512 MB, stopped after a few quiet minutes, about 2 seconds to start. Its stored image is $0.15 a GB on top." },
      { name: "Always on", rule: { kind: "always" }, money: () => "$3.69 a month", note: "A shared processor and 512 MB." },
    ),
    rows: {
      price: "$3.69 a month for a shared processor and 512 MB that stay on. Less when it stops.",
      idle: "With autostop it stops after a few minutes. You then pay $0.15 a GB a month for its image.",
      wake: "Waits about 2 seconds, or a few hundred milliseconds if it was suspended.",
      where: "Ashburn, San Jose, Frankfurt, London, Tokyo and Singapore.",
      data: "Managed Postgres from $4 a month, and disks at $0.15 a GB a month.",
      domain: "Yes, with a certificate from Let’s Encrypt.",
      takes: "Your source code, which it builds, or a Docker image.",
    },
    has: ["Your own domain, with HTTPS", "Wakes in 2 seconds", "Six regions", "Postgres", "Disks", "Private networks"],
    theirs: [
      { title: "People can’t wait", body: "Two seconds to start against roll’s 25." },
      { title: "They’re all over the world", body: "You can run the same app in London, Tokyo and San Jose." },
      { title: "It’s always on", body: `$3.69 a month for 512 MB. The same memory with half a processor is ${awakeApp} on roll.` },
    ],
    ours: [
      { title: "You don’t want to think about machines", body: "No sizes to pick, no fly.toml. roll looks at your folder and builds it." },
      { title: "You’d rather start without a card", body: `Each account has $${APPS_FREE_USD} of apps a month.` },
      { title: "It’s more than hosting", body: "Secrets, search, Redis and your agents’ sandboxes are in the same project." },
    ],
    move: appMove("Fly.io", 'export FLY_API_TOKEN="$(fly tokens create readonly)"', "--from fly --app my-app", `${KEEP_DATABASE(", if the internet can reach it. A Fly Postgres usually answers on Fly’s private network only")} Fly never shows a secret again, so bring those from where you keep them.`),
    questions: [
      { q: "Is roll cheaper than Fly.io?", a: `For an app that sleeps most of the day both cost little: $0 on roll, and often under $1 a month on Fly.io. For an app that never sleeps Fly.io is much cheaper, at $3.69 a month for 512 MB.` },
      { q: "Is Fly.io closing regions?", a: "New apps can use six regions: Ashburn, San Jose, Frankfurt, London, Tokyo and Singapore. Fly.io says its other regions close in 2027." },
      beta("Fly.io"),
    ],
    sources: [
      { name: "Fly.io’s prices", url: "https://fly.io/docs/about/pricing/" },
      { name: "Autostop and autostart", url: "https://fly.io/docs/launch/autostop-autostart/" },
      { name: "Regions", url: "https://fly.io/docs/reference/regions/" },
      { name: "Your own domain", url: "https://fly.io/docs/networking/custom-domain/" },
    ],
  },
  e2b: {
    answer: `Take E2B if your own product starts sandboxes from Python or JavaScript, or they have to run in your own cloud. Take roll if you want computers for coding agents like Claude Code: the same size is ${sandbox} a month on roll and about ${monthly("E2B")} on E2B, both never asleep.`,
    short: "E2B to start sandboxes from your own product. roll for computers your coding agents live in.",
    scene: month("E2B", "$0.000014 a vCPU and $0.0000045 a GB of memory, each second."),
    rows: {
      price: `About ${monthly("E2B")} a month, at $0.000014 a vCPU and $0.0000045 a GB each second.`,
      idle: "Nothing while it’s paused. Memory and files are kept as long as you want.",
      free: "$100 of credit, once, and 10 sandboxes at the same time. Pro is $150 a month and allows 100.",
      long: "An hour at a time on Hobby, 24 hours on Pro.",
      big: "8 vCPUs and 8 GB, unless you ask for more.",
      drive: "SDKs for Python and JavaScript, and a command line.",
      where: "Their cloud, or your own on Enterprise.",
      papers: "SOC 2, and HIPAA.",
    },
    has: ["A Python SDK", "A JavaScript SDK", "Your own cloud", "SOC 2"],
    theirs: [
      { title: "Your product makes the sandboxes", body: "A few lines of Python or JavaScript start one. On roll it’s a command line, MCP or plain HTTP." },
      { title: "You need a hundred at once", body: `Pro runs 100 together for $150 a month. ${ROOM}` },
      { title: "The data can’t leave your cloud", body: "E2B can run inside your own account on Enterprise." },
    ],
    ours: [
      { title: "An agent lives in it", body: "It sleeps when the agent rests and wakes with everything still open, for as many days as you like." },
      { title: "You bring your own plan", body: "Claude Code and Codex run in it with the plan you have." },
      { title: "You watch the bill", body: `${sandbox} a month with shared processors, ${dedicated} with its own.` },
    ],
    move: {
      lede: "There’s no import, because a sandbox is usually made new. What changes is the line that makes one.",
      steps: [
        SIGN_IN,
        { title: "For one command", body: "It makes a sandbox with your folder in it, runs the command, brings dist back and deletes the sandbox.", run: "roll sandbox run --get dist -- npm run build" },
        { title: "For one that stays", body: "It sleeps when nothing goes on, and the next command wakes it.", run: "roll sandbox create my-agent\nroll sandbox exec my-agent -- git clone https://github.com/me/app" },
        { title: "For an agent", body: "Connect it to roll’s MCP server, and it makes and uses sandboxes by itself.", run: "claude mcp add --transport http roll 'https://api.roll.sh/v1/mcp?tools=search'" },
      ],
      mind: "Code written for E2B’s SDK has to be rewritten: roll has no SDK for sandboxes.",
    },
    questions: [
      { q: "Why is roll so much cheaper than E2B?", a: `roll’s ${sandbox} is for a sandbox whose processors are shared with others, on servers of roll’s own. With its own processors it’s ${dedicated} a month. E2B’s ${monthly("E2B")} is what its prices for each second come to over a month without a pause.` },
      { q: "Can I run Claude Code in both?", a: "Yes. On roll it’s what sandboxes are for: you sign in with the Claude plan you have and watch every agent from one page. E2B gives you the sandbox and its SDK, and the rest is yours to build." },
      beta("E2B"),
    ],
    sources: [
      { name: "E2B’s prices", url: "https://e2b.dev/pricing" },
      { name: "Plans and limits", url: "https://e2b.dev/docs/billing" },
      { name: "Pausing a sandbox", url: "https://e2b.dev/docs/sandbox/persistence" },
      { name: "Your own cloud", url: "https://e2b.dev/docs/byoc" },
    ],
  },
  daytona: {
    answer: `Take Daytona if you need GPUs, Windows or a hundred sandboxes at once, or you start them from your own code. Take roll if you want a few Linux computers for coding agents: the same size is ${sandbox} a month on roll and about ${monthly("Daytona")} on Daytona, both never asleep.`,
    short: "Daytona for GPUs, Windows and large numbers. roll for a few computers your agents live in.",
    scene: month("Daytona", "$0.101 a core, which is 2 vCPUs, and $0.0162 a GB of memory, each hour."),
    rows: {
      price: `About ${monthly("Daytona")} a month, at $0.101 a core (2 vCPUs) and $0.0162 a GB an hour. Ones that may be interrupted cost 30% less.`,
      idle: "No processor or memory to pay for while it’s stopped.",
      free: "Up to $200 of credit, once, and 100 sandboxes at the same time. Team is $250 a month.",
      long: "24 hours at a time on Starter, 48 on Team.",
      big: "64 cores and 128 GB.",
      drive: "SDKs for Python, TypeScript, Ruby, Go and Java.",
      runs: "Linux, Windows and macOS, and GPUs.",
      where: "You can choose a region, for 1.15 to 2 times the price.",
    },
    has: ["GPUs", "Windows", "macOS", "Five SDKs", "Your own cloud"],
    theirs: [
      { title: "You need a GPU or Windows", body: "roll has neither." },
      { title: "You start hundreds", body: `100 at once on the free plan, 5,000 on Team. ${ROOM}` },
      { title: "Your code starts them", body: "There’s an SDK for five languages." },
    ],
    ours: [
      { title: "An agent lives in it", body: "It sleeps when the agent rests and wakes with everything still open, for as many days as you like." },
      { title: "You bring your own plan", body: "Claude Code and Codex run in it with the plan you have." },
      { title: "You watch the bill", body: `${sandbox} a month with shared processors, ${dedicated} with its own.` },
    ],
    move: {
      lede: "There’s no import, because a sandbox is usually made new. What changes is the line that makes one.",
      steps: [
        SIGN_IN,
        { title: "For one command", body: "It makes a sandbox with your folder in it, runs the command, brings dist back and deletes the sandbox.", run: "roll sandbox run --get dist -- npm run build" },
        { title: "For one that stays", body: "It sleeps when nothing goes on, and the next command wakes it.", run: "roll sandbox create my-agent\nroll sandbox exec my-agent -- git clone https://github.com/me/app" },
        { title: "For files you have there", body: "Download them from Daytona, then copy the folder in.", run: "roll sandbox cp ./work my-agent:~/work" },
      ],
      mind: "Code written for Daytona’s SDKs has to be rewritten: roll has no SDK for sandboxes.",
    },
    questions: [
      { q: "Why is roll so much cheaper than Daytona?", a: `roll’s ${sandbox} is for a sandbox whose processors are shared with others, on servers of roll’s own. With its own processors it’s ${dedicated} a month. Daytona’s ${monthly("Daytona")} is its price on demand for a whole month, and 30% less if the sandbox may be interrupted.` },
      { q: "Which one starts faster?", a: "Daytona says its sandboxes are ready in under 100 milliseconds. roll’s don’t start that fast when they’re new, and one that sleeps wakes by itself with the next command." },
      beta("Daytona"),
    ],
    sources: [
      { name: "Daytona’s prices", url: "https://www.daytona.com/pricing" },
      { name: "Sandboxes", url: "https://www.daytona.io/docs/en/sandboxes/" },
      { name: "Limits", url: "https://www.daytona.io/docs/en/limits/" },
    ],
  },
  modal: {
    answer: `Take Modal for Python jobs and GPUs, and for sandboxes your own code starts: it bills the processor time they use. Take roll for a Linux computer a coding agent keeps for days: ${sandbox} a month if it never sleeps, where the same size at full speed is about ${monthly("Modal")} on Modal.`,
    short: "Modal for Python and GPUs. roll for a computer a coding agent keeps for days.",
    scene: month("Modal", "With the processor and memory in full use. Modal bills what’s used, so a quiet sandbox costs less."),
    rows: {
      price: `Up to ${monthly("Modal")} a month in full use, at $0.00003942 a core (2 vCPUs) and $0.00000667 a GB each second. Less when it’s quiet.`,
      free: "$30 of credit every month. Team is $250 a month with $100 in it.",
      idle: "You can save it and stop. Saved memory is kept 7 days, and saved files 30 days unless you say otherwise.",
      drive: "SDKs for Python, JavaScript and Go.",
      runs: "Linux, and GPUs from a T4 to an H100.",
      where: "You can choose a region, for a higher price.",
    },
    has: ["GPUs", "A Python SDK", "JavaScript and Go SDKs", "Regions"],
    theirs: [
      { title: "You need a GPU", body: "Modal has seven kinds or more, billed by the second. roll has none." },
      { title: "It’s a Python job", body: "You write a function, and Modal runs it in the cloud." },
      { title: "You want to pay for work only", body: "A sandbox that waits for a model’s answer uses almost no processor, and Modal doesn’t charge for it." },
    ],
    ours: [
      { title: "It should still be there next week", body: "Files and memory stay while it sleeps, for as long as you keep it." },
      { title: "A person looks in", body: "Open its terminal, its files and the site it’s running from the dashboard." },
      { title: "You bring your own plan", body: "Claude Code and Codex run in it with the plan you have." },
    ],
    move: {
      lede: "Only the sandboxes move. Keep Python functions and GPU jobs on Modal.",
      steps: [
        SIGN_IN,
        { title: "For one command", body: "It makes a sandbox with your folder in it, runs the command, brings dist back and deletes the sandbox.", run: "roll sandbox run --get dist -- npm run build" },
        { title: "For one that stays", body: "It sleeps when nothing goes on, and the next command wakes it.", run: "roll sandbox create my-agent\nroll sandbox exec my-agent -- pip install -r requirements.txt" },
      ],
      mind: "Code written for Modal’s SDK has to be rewritten: roll has no SDK for sandboxes.",
    },
    questions: [
      { q: "Is roll cheaper than Modal?", a: `For a computer that’s on all month, yes: ${sandbox} on roll against up to ${monthly("Modal")} on Modal for 2 vCPUs and 4 GB. Modal bills what’s used, so a short job or a quiet sandbox can cost very little there, and $30 a month is free.` },
      { q: "Does roll have GPUs?", a: "No. For GPUs, take Modal or Daytona." },
      beta("Modal"),
    ],
    sources: [
      { name: "Modal’s prices", url: "https://modal.com/pricing" },
      { name: "Sandboxes", url: "https://modal.com/docs/guide/sandboxes" },
      { name: "Saving a sandbox", url: "https://modal.com/docs/guide/sandbox-snapshots" },
      { name: "Choosing a region", url: "https://modal.com/docs/guide/region-selection" },
    ],
  },
  upstash: {
    answer: "Take Upstash if your code runs in many parts of the world, or you need a published price and an uptime promise. Take roll if you’d like to go back to any second of the last week or give every agent its own copy of the data. Your @upstash/redis code works with both.",
    short: "Upstash for data close to people everywhere. roll to undo any second, and a copy for every agent.",
    scene: {
      kind: "day",
      unit: "commands",
      each: 40,
      theirs: [{ name: "By the command", rule: { kind: "moment" }, money: ({ visits }) => (visits <= 500_000 ? "$0 a month" : `${dollars((visits / 100_000) * 0.2)} a month`), note: "Free up to 500,000 commands a month. On pay as you go it’s $0.20 for each 100,000, and storage apart." }],
      ours: { name: "roll", rule: { kind: "sleeps", after: 5 }, money: () => "No price yet", note: "Commands aren’t counted. It sleeps five minutes after the last client leaves." },
    },
    rows: {
      price: "Free for 256 MB and 500,000 commands a month. Then $0.20 for 100,000 commands and $0.25 a GB, or a fixed price from $10 a month.",
      idle: "No commands, so nothing to count. Storage past the free part is charged.",
      talk: "Any Redis client, or HTTP with the @upstash/redis package.",
      like: "Redis, with its commands up to version 8.4.",
      extra: "JSON, search and vector commands of its own.",
      undo: "Backups by hand or every day, kept 1 or 3 days.",
      where: "A main region you choose, and copies to read from in others, from Virginia to Sydney.",
      promise: "With the Prod Pack, $200 a month for each database.",
      papers: "SOC 2, with the Prod Pack.",
    },
    has: ["A published price", "Regions around the world", "JSON commands", "An uptime promise", "SOC 2"],
    theirs: [
      { title: "Your code runs at the edge", body: "People in Sydney read from Sydney. On roll every read goes to the United States." },
      { title: "You need to know the price", body: "roll hasn’t published one for Redis." },
      { title: "You use JSON or search commands", body: "roll has the commands of Valkey and nothing beyond." },
    ],
    ours: [
      { title: "You might need to go back", body: "Any second of the last seven days, not last night’s backup." },
      { title: "Agents try things out", body: "Each gets a copy of the real data in one command, and can break it." },
      { title: "You send a lot of small commands", body: "roll doesn’t count them." },
    ],
    move: {
      lede: "Two settings change. Your code stays as it is.",
      steps: [
        SIGN_IN,
        { title: "Make a database", run: "roll redis create cache --eviction allkeys-lru" },
        { title: "Point your code at it", body: "This prints an address and a token. Put them where UPSTASH_REDIS_REST_URL and UPSTASH_REDIS_REST_TOKEN are. For a normal Redis client, take the address from the second command.", run: "roll redis rest cache\nroll redis url cache" },
        { title: "Let the cache fill up again", body: "For data you have to keep, copy the keys yourself: read them there with SCAN and write them here." },
      ],
      mind: "JSON, SEARCH and VECTOR commands don’t exist on roll. Look for them in your code first.",
    },
    questions: [
      { q: "Does the @upstash/redis package work with roll?", a: "Yes. roll answers the same HTTP requests. `roll redis rest` prints the address and the token the package asks for." },
      { q: "Is roll’s Redis cheaper than Upstash?", a: "Nobody can say yet, because roll hasn’t published a price for Redis. Upstash is free for 500,000 commands a month and then $0.20 for each 100,000." },
      beta("Upstash"),
    ],
    sources: [
      { name: "Upstash’s prices for Redis", url: "https://upstash.com/pricing/redis" },
      { name: "Global databases", url: "https://upstash.com/docs/redis/features/globaldatabase" },
      { name: "Backups", url: "https://upstash.com/docs/redis/features/backup" },
      { name: "Which commands work", url: "https://upstash.com/docs/redis/overall/compatibility" },
    ],
  },
  algolia: {
    answer: "Take Algolia if people who aren’t programmers run your shop’s search: it has analytics, A/B tests, recommendations and ready-made search boxes. Take roll if you’d like the Elasticsearch API and search by meaning without a price for each search and record.",
    short: "Algolia for a shop team that tunes its search. roll for a search you build yourself.",
    scene: {
      kind: "day",
      unit: "searches",
      each: 3,
      theirs: [{ name: "Grow", rule: { kind: "moment" }, money: ({ visits }) => `${visits <= 10_000 ? "$0" : dollars(((visits - 10_000) / 1000) * 0.5)} a month`, note: "10,000 searches a month are free, then $0.50 for each 1,000. Records past 100,000 cost extra." }],
      ours: { name: "roll", rule: { kind: "sleeps", after: 5 }, money: () => "No price yet", note: "Searches aren’t counted. It sleeps five minutes after the last one and wakes in milliseconds." },
    },
    rows: {
      price: "10,000 searches a month and 100,000 records are free on Grow. Then $0.50 for 1,000 searches and $0.40 for 1,000 records.",
      idle: "No searches, so nothing to count. Records past the free part are charged.",
      api: "Its own, with libraries and ready-made search boxes.",
      meaning: "NeuralSearch, on the Elevate plan.",
      extra: "Analytics, A/B tests, recommendations and a studio for the people who run the shop.",
      where: "17 regions.",
      promise: "99.99%, on Elevate.",
    },
    has: ["Analytics", "A/B tests", "Recommendations", "Ready-made search boxes", "17 regions"],
    theirs: [
      { title: "A shop team runs it", body: "They move products up and see what people looked for, without a programmer." },
      { title: "You want a search box today", body: "Algolia’s ready-made parts put one on your page. On roll you make it, or connect one made for Elasticsearch." },
      { title: "Shoppers are all over the world", body: "17 regions against one." },
    ],
    ours: [
      { title: "You have many records and few searches", body: "roll doesn’t count either." },
      { title: "You know Elasticsearch", body: "The API, the clients and the queries are the ones you know." },
      { title: "You want to try before you change", body: "Make a copy of the whole index, break it, throw it away." },
    ],
    move: {
      lede: "roll reads your Algolia indices and brings the records, the settings, the synonyms and the rules.",
      steps: [
        SIGN_IN,
        { title: "Make a cluster", run: "roll search clusters create shop" },
        { title: "See what comes over", body: "It lists what it can’t carry, with the reason.", run: "export ALGOLIA_API_KEY=<an admin key>\nroll search migrate shop --from algolia \\\n  --app-id YourAppID --index products --dry-run" },
        { title: "Copy it", run: "roll search migrate shop --from algolia \\\n  --app-id YourAppID --index products --wait" },
        { title: "Change your search box", body: "It now talks to Elasticsearch’s API. The copy brings a search template made from your index’s settings." },
      ],
      mind: "Pinned results are matched letter by letter, so pass the search in lowercase too. Analytics, A/B tests and recommendations stay behind.",
    },
    questions: [
      { q: "Is roll a drop-in replacement for Algolia?", a: "No. Your records, synonyms and rules come over, but the code that searches has to change, because roll answers Elasticsearch’s API and not Algolia’s." },
      { q: "Does roll understand typos?", a: "Yes. The import sets it up with the same word lengths Algolia uses: one typo from four letters, two from eight." },
      beta("Algolia"),
    ],
    sources: [
      { name: "Algolia’s prices", url: "https://www.algolia.com/pricing" },
    ],
  },
  "elastic-cloud": {
    answer: "Take Elastic Cloud for logs, security or a search a company depends on: it’s made by the people who make Elasticsearch, has Kibana and runs on three clouds, from $99 a month. Take roll for the search in a small app or for trying things out, where a cluster would mostly stand idle.",
    short: "Elastic Cloud for logs and serious search. roll for small clusters that mostly stand idle.",
    scene: {
      kind: "day",
      unit: "searches",
      each: 3,
      theirs: [{ name: "Hosted", rule: { kind: "always" }, money: () => "From $99 a month", note: "Servers that are always on. Its Serverless bills by use instead." }],
      ours: { name: "roll", rule: { kind: "sleeps", after: 5 }, money: () => "No price yet", note: "It sleeps five minutes after the last search and wakes in milliseconds." },
    },
    rows: {
      price: "Hosted from $99 a month. Serverless from $0.14 an hour for a unit of writing, $0.09 for a unit of searching, and $0.047 a GB.",
      idle: "Hosted stays on. Serverless charges for what it uses.",
      api: "Elasticsearch’s. They make it.",
      extra: "Kibana, monitoring and security products.",
      where: "AWS, Azure and Google Cloud, in many regions.",
      promise: "99.95%, from Platinum.",
    },
    has: ["Kibana", "Monitoring", "Security", "Three clouds", "An uptime promise"],
    theirs: [
      { title: "It’s for logs or security", body: "Kibana, alerts and dashboards come with it." },
      { title: "You need every feature", body: "roll follows Elasticsearch 9 closely, but not every part of it is there." },
      { title: "A company depends on it", body: "There’s support, and 99.95% from Platinum." },
    ],
    ours: [
      { title: "It mostly stands idle", body: "A test cluster on roll sleeps five minutes after its last search." },
      { title: "Everyone wants their own", body: "Copy a cluster with its data, for a person or an agent." },
      { title: "You want search by meaning", body: "The model for it is built in." },
    ],
    move: {
      lede: "roll copies indices over the network, with their mappings. Your clients only need the new address.",
      steps: [
        SIGN_IN,
        { title: "Make a cluster", run: "roll search clusters create app" },
        { title: "See what’s there", body: "Without --index it lists the indices.", run: "export ELASTICSEARCH_API_KEY=<a key that can read>\nroll search migrate app --from elasticsearch \\\n  --host https://my-cluster.es.io" },
        { title: "Copy an index", run: "roll search migrate app --from elasticsearch \\\n  --host https://my-cluster.es.io --index products --wait" },
        { title: "Change the address", body: "The official clients work. Send a few of your real searches to both and compare.", run: "roll search clusters show app" },
      ],
      mind: "Stay where you are if you use Elastic’s security or monitoring products. They aren’t part of Elasticsearch’s API.",
    },
    questions: [
      { q: "Is roll’s search Elasticsearch?", a: "No. It’s an engine of roll’s own that answers the Elasticsearch 9 and OpenSearch APIs, so the official clients work. It isn’t made by Elastic, and some features are missing." },
      { q: "Is roll cheaper than Elastic Cloud?", a: "roll hasn’t published a price for search. Elastic’s Hosted starts at $99 a month and its Serverless bills by use." },
      beta("Elastic Cloud"),
    ],
    sources: [
      { name: "Prices of Hosted", url: "https://www.elastic.co/pricing/cloud-hosted" },
      { name: "Prices of Serverless", url: "https://www.elastic.co/pricing/serverless-search" },
      { name: "Regions", url: "https://www.elastic.co/docs/deploy-manage/deploy/elastic-cloud/regions" },
    ],
  },
  doppler: {
    answer: "Take Doppler if you want a service with a published price and a promise of uptime that does nothing but secrets: three people are free, then it’s $8 to $21 a month for each. Take roll if you’d rather not pay by the person, want the code to be open, or your apps run on roll anyway.",
    short: "Doppler for a finished service with a promise. roll for no price per person and open code.",
    scene: {
      kind: "team",
      unit: "people",
      theirs: [
        { name: "Developer", free: 3, each: 8, note: "Three people are free, and each one after that is $8 a month." },
        { name: "Team", free: 0, each: 21, note: "$21 a month for each person, with SAML sign-in, roles and rotation." },
      ],
      ours: { note: "roll has no price per person. What secrets will cost isn’t published yet." },
    },
    rows: {
      price: "Free for three people, then $8 a month for each. Team is $21 a month for each.",
      count: "People. Service accounts and AI agents are free.",
      rotate: "From the Team plan.",
      dynamic: "On Enterprise.",
      logs: "3 days on Developer, 90 on Team.",
      self: "On Enterprise.",
      promise: "99.95%, on Enterprise.",
    },
    has: ["A published price", "An uptime promise"],
    theirs: [
      { title: "You’re three people", body: "It costs nothing, and it does this one thing." },
      { title: "You need a contract", body: "Enterprise has an uptime promise of 99.95% and can run on your own servers." },
      { title: "Your apps can’t start without it", body: "roll is in beta. Keep a copy of your secrets, whichever you take." },
    ],
    ours: [
      { title: "The team grows", body: "Twenty people on Doppler’s Team plan are $420 a month. roll doesn’t count people." },
      { title: "You want to read the code", body: "roll is open source, and you can run it on your own servers." },
      { title: "You need passwords for one use", body: "A database login that ends by itself is for everybody here, not for Enterprise only." },
    ],
    move: secretsMove("Doppler", "DOPPLER_TOKEN=<your token>", "shop", "dev=development,stg=staging,prd=production", "doppler run"),
    questions: [
      { q: "Is roll a good free alternative to Doppler?", a: "For a small team, yes: roll has no price per person. But it’s in beta, and what secrets cost isn’t published yet. Doppler is free too for up to three people." },
      { q: "Do Doppler’s references come over?", a: "Yes. A value that points at another key goes on pointing at it after the import. Doppler’s own DOPPLER_ keys are left out." },
      beta("Doppler"),
    ],
    sources: [
      { name: "Doppler’s prices", url: "https://www.doppler.com/pricing" },
    ],
  },
  infisical: {
    answer: "Take Infisical if you want a service with a published price, a SOC 2 report and support, or an open source one that’s been around longer. Take roll if many people and machines need secrets: Infisical charges from $20 a month for each of them, and roll doesn’t count.",
    short: "Infisical for an established open source service. roll when many people and machines need secrets.",
    scene: {
      kind: "team",
      unit: "people and machines",
      theirs: [
        { name: "Pro", free: 0, each: 23, note: "$23 a month for each person or machine that signs in, $20 if you pay for a year." },
        { name: "Advanced", free: 0, each: 46, note: "$46 a month for each, $40 if you pay for a year, with passwords for one use." },
      ],
      ours: { note: "roll has no price per person. What secrets will cost isn’t published yet." },
    },
    rows: {
      price: "Free for five. Pro is $23 a month for each, $20 by the year. Advanced is $46, or $40 by the year.",
      count: "People and machines, each of them.",
      rotate: "From the Pro plan.",
      dynamic: "From the Advanced plan.",
      logs: "30 days on Pro.",
      code: "MIT, apart from its enterprise folder.",
      self: "Yes. The enterprise features need a licence.",
      promise: "99.99%, on Enterprise.",
      papers: "SOC 2.",
    },
    has: ["A published price", "SOC 2", "An uptime promise"],
    theirs: [
      { title: "You need papers", body: "Infisical has SOC 2. roll has no report yet." },
      { title: "You’re five or fewer", body: "It’s free, with three environments and ten syncs." },
      { title: "You want to know the price", body: "$23 a month for each, or $20 by the year. roll hasn’t published one." },
    ],
    ours: [
      { title: "Machines count too", body: "Ten people and ten servers are $460 a month on Infisical’s Pro plan. roll doesn’t count either." },
      { title: "All of it is open", body: "No part of roll’s code is under another licence." },
      { title: "Your apps run on roll", body: "They get their secrets when they start, without a token to hand out." },
    ],
    move: secretsMove("Infisical", "INFISICAL_TOKEN=<your token>", "<workspace id>", "dev=development,prod=production", "infisical run"),
    questions: [
      { q: "Are both open source?", a: "Yes. roll is Apache 2.0, all of it. Infisical is MIT, apart from a folder with its enterprise features, which need a licence." },
      { q: "Is roll cheaper than Infisical?", a: "roll has no price per person or machine, and hasn’t published one for secrets yet. Infisical is free for five of them and then $20 to $46 a month for each." },
      beta("Infisical"),
    ],
    sources: [
      { name: "Infisical’s prices", url: "https://infisical.com/pricing" },
      { name: "Its licence", url: "https://github.com/Infisical/infisical/blob/main/LICENSE" },
      { name: "Running it yourself", url: "https://infisical.com/docs/self-hosting/overview" },
    ],
  },
  litellm: {
    answer: "Take LiteLLM if your own app calls models: it reaches over 100 providers with your API keys, and has budgets, guardrails and company sign-in. Take roll’s gateway if it’s for coding agents and the Claude and ChatGPT plans you pay for: when one plan reaches its limit, the next goes on.",
    short: "LiteLLM for apps that call many models. roll for coding agents on the plans you have.",
    scene: {
      kind: "day",
      unit: "requests",
      each: 12,
      theirs: [{ name: "Your API keys", rule: { kind: "moment" }, money: () => "By the token", note: "The program is free. Each provider bills its tokens." }],
      ours: { name: "roll", rule: { kind: "moment" }, money: () => "Inside your plans", note: "One plan until its limit, then the next. API keys can come last." },
      turns: [
        { name: "Claude", colour: "var(--logo-claude)" },
        { name: "ChatGPT", colour: "var(--logo-chatgpt)" },
        { name: "Gemini", colour: "var(--logo-gemini)" },
      ],
    },
    rows: {
      price: "The open source one is free, on a server of yours. Enterprise has a price on request.",
      reach: "Over 100 providers.",
      plans: "Claude Code can send its own Claude sign-in through it.",
      limits: "Keys with budgets, for people and teams.",
      extra: "Guardrails.",
      code: "MIT, apart from its enterprise folder.",
      papers: "SOC 2 Type 2 and ISO 27001.",
    },
    has: ["100 providers", "Guardrails", "Support day and night", "SOC 2", "ISO 27001"],
    theirs: [
      { title: "Your product calls models", body: "One address for over 100 providers, and a budget for each team." },
      { title: "You check what’s sent", body: "Guardrails look at prompts and answers. roll’s gateway has none." },
      { title: "You need support or papers", body: "Enterprise has support day and night, SOC 2 Type 2 and ISO 27001." },
    ],
    ours: [
      { title: "You pay for plans", body: "Several Claude, ChatGPT and other plans stand in line, and your agents go on with the next one." },
      { title: "You don’t want a server to look after", body: "One click puts it on a roll sandbox. Or it runs on your own computer." },
      { title: "It’s for a few people", body: "Each gets a key with the models and the tokens a day you choose." },
    ],
    move: {
      lede: "The gateway is set up in the dashboard, and each computer connects with one command.",
      steps: [
        { title: "Set it up", body: "Open Model access in the dashboard, choose a sandbox or a computer of yours, and sign in to your plans there. API keys go in the same place." },
        { title: "Make a key", body: "One for each person or computer. You can limit its models and its tokens a day." },
        { title: "Connect your computer", body: "Asks for the key, then points Claude Code, Codex and opencode at the gateway.", run: "curl -fsSL https://roll.sh/install.sh | sh\nroll connect" },
        { title: "Change your mind", body: "This puts everything back as it was.", run: "roll connect --undo" },
      ],
      mind: "What a plan allows is between you and its provider. Read its terms before you share one.",
    },
    questions: [
      { q: "Can I use my Claude plan with both?", a: "With roll you sign in to the plan once, and your agents use it through the gateway. LiteLLM passes on the sign-in each Claude Code has of its own. What a plan allows is between you and its provider." },
      { q: "Where are my sign-ins and keys?", a: "On the computer or sandbox the gateway runs on, and nowhere else at roll: the dashboard and its database never hold them. With LiteLLM they’re on the server you run." },
      beta("LiteLLM"),
    ],
    sources: [
      { name: "LiteLLM Enterprise", url: "https://www.litellm.ai/enterprise" },
      { name: "What’s in Enterprise", url: "https://docs.litellm.ai/docs/enterprise" },
      { name: "Claude Code with a Claude plan", url: "https://docs.litellm.ai/docs/tutorials/claude_code_max_subscription" },
      { name: "Its licence", url: "https://github.com/BerriAI/litellm/blob/main/LICENSE" },
    ],
  },
};

/** What they're for, and roll's product for it. */
export const NEEDS: { need: Need; title: string; product: string }[] = [
  { need: "apps", title: "Somewhere to run an app", product: "apps" },
  { need: "sandboxes", title: "Computers for your agents", product: "agents" },
  { need: "redis", title: "Redis", product: "redis" },
  { need: "search", title: "Search", product: "search" },
  { need: "secrets", title: "Keys and passwords", product: "secrets" },
  { need: "gateway", title: "One address for AI models", product: "gateway" },
];

/** The rows both have an answer for. */
export const rowsOf = ({ slug, need }: Company) => ROWS[need].flatMap(({ key, label, roll }) => (RECORDS[slug]!.rows[key] ? [{ label, theirs: RECORDS[slug]!.rows[key]!, roll }] : []));

/** What every page says about the names on it. */
export const apart = (names: string) => `roll isn’t connected to ${names}. The names and logos belong to their owners and are here only to say who is meant.`;
