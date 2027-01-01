import type { MarkName } from "@/components/marketing/compare/marks";
import { OTHER_SANDBOXES } from "@/components/marketing/other-sandboxes";
import { APPS_FREE_USD, SANDBOX_RATE } from "../marketing";
import { formatMonthly, HOURS_A_MONTH } from "../sandbox-sizes";

/**
 * What the alternatives pages say: what else there is in place of a company, roll among them, and
 * who each one suits. Under the same rules as `records.ts`, and read on the same day.
 */
export interface Other {
  name: string;
  /** roll has none: its own logo is drawn. */
  mark?: MarkName;
  /** Its comparison with roll, where there is one. */
  compared?: string;
  suits: string;
  price: string;
  /** What it's good for (`Alternatives.wants`), as far as its own pages say. */
  has: string[];
  source?: string;
}

export interface Alternatives {
  /** The whole answer, in two or three sentences that stand on their own. */
  answer: string;
  /** What somebody may be looking for. */
  wants: { key: string; label: string }[];
  others: Other[];
  /** When to stay. */
  stay: string;
  questions: { q: string; a: string }[];
}

const sandbox = formatMonthly(SANDBOX_RATE.running.price_usd);
const aMonth = (hourly: number) => `$${Math.round(hourly * HOURS_A_MONTH)} a month`;
const month = (name: string) => aMonth(OTHER_SANDBOXES.find((o) => o.name === name)!.hourly);
/** 2 vCPUs and 4 GB at Vercel's $0.128 an hour of processor time and $0.0212 a GB an hour. */
const VERCEL_SANDBOX = aMonth(2 * 0.128 + 4 * 0.0212);
const ROLL_APPS = { name: "roll", price: `$${APPS_FREE_USD} of apps a month at no charge, then they pause until the next`, has: ["idle", "open"] };

const render: Other = { name: "Render", mark: "render", compared: "render", suits: "An app and its database, looked after by one company.", price: "$0 with sleep, $7 a month without", has: ["idle", "postgres", "europe", "awake", "disk"], source: "https://render.com/pricing" };
const railway: Other = { name: "Railway", mark: "railway", compared: "railway", suits: "A project with several pieces: services, databases and disks.", price: "$5 of usage a month free, then from $5", has: ["idle", "postgres", "europe", "awake", "disk"], source: "https://railway.com/pricing" };
const fly: Other = { name: "Fly.io", mark: "fly", compared: "fly-io", suits: "Apps close to people in many places, for somebody who likes settings.", price: "$3.69 a month for 512 MB, less when it stops", has: ["postgres", "europe", "awake", "disk"], source: "https://fly.io/docs/about/pricing/" };
const heroku: Other = { name: "Heroku", mark: "heroku", compared: "heroku", suits: "An app that should run for years with its database and add-ons beside it.", price: "$5 a month with sleep, $7 without", has: ["postgres", "europe", "awake"], source: "https://www.heroku.com/pricing" };
const digitalocean: Other = { name: "DigitalOcean", mark: "digitalocean", suits: "Somebody who wants ordinary servers from the same company later. The product is App Platform.", price: "Three static sites free, containers from $5 a month", has: ["postgres", "awake"], source: "https://www.digitalocean.com/pricing/app-platform" };

export const OTHERS: Record<string, Alternatives> = {
  heroku: {
    answer: "Render is the closest to Heroku: $7 a month for an app that never sleeps, with Postgres beside it. Railway suits a project with several services, and Fly.io an app that runs in many places. roll is for apps that mostly sit idle, which cost nothing there, but it has no Postgres yet.",
    wants: [
      { key: "idle", label: "$0 while nobody visits" },
      { key: "awake", label: "Always awake for under $10" },
      { key: "postgres", label: "Postgres" },
      { key: "europe", label: "Runs in Europe" },
      { key: "open", label: "Open source" },
    ],
    others: [
      render,
      railway,
      fly,
      digitalocean,
      { ...ROLL_APPS, compared: "heroku", suits: "Side projects and things your agents make, many of them, mostly idle. Your own domain isn’t ready yet." },
    ],
    stay: "Your app runs well there. Heroku said in December 2026 that it keeps the platform running and takes new customers.",
    questions: [
      { q: "What’s the cheapest alternative to Heroku?", a: "For an app that may sleep, Render’s free plan and roll are $0, and Railway has $5 of usage a month free. For one that never sleeps, Fly.io starts at $3.69 a month with 512 MB, and Render and Heroku are both $7." },
      { q: "Does Heroku still have a free plan?", a: "No. The cheapest is Eco, $5 a month for 1,000 hours that all your Eco apps share, and they sleep after 30 minutes." },
      { q: "Which alternatives to Heroku have Postgres?", a: "Render from $6 a month, Fly.io from $4 a month, Railway by usage, and DigitalOcean. roll has none yet: with roll your database stays where it is." },
    ],
  },
  vercel: {
    answer: "Netlify is the closest to Vercel for websites, and Cloudflare Workers suits small functions with a lot of visitors. Render and Railway run ordinary servers with a database. roll runs any container and lets it sleep, in one place in the United States, next to the agents that build it.",
    wants: [
      { key: "free", label: "Free to start" },
      { key: "static", label: "Made for websites" },
      { key: "server", label: "Runs an ordinary server" },
      { key: "postgres", label: "Postgres" },
      { key: "open", label: "Open source" },
    ],
    others: [
      { name: "Netlify", mark: "netlify", suits: "Websites with a few functions, and a team of any size on one plan.", price: "$0, then $9 or $20 a month with credits", has: ["free", "static"], source: "https://www.netlify.com/pricing/" },
      { name: "Cloudflare Workers", mark: "cloudflare", suits: "Small functions and static files with a great many requests.", price: "100,000 requests a day free, then from $5 a month", has: ["free", "static"], source: "https://developers.cloudflare.com/workers/platform/pricing/" },
      { ...render, has: ["free", "static", "server", "postgres"], suits: "A server and its database. Static sites are free." },
      { ...railway, has: ["free", "server", "postgres"] },
      { ...ROLL_APPS, compared: "vercel", suits: "Containers, workers and sites with few visitors, made by your agents. Your own domain isn’t ready yet.", has: ["free", "server", "open"] },
    ],
    stay: "Your site is made with Next.js and people all over the world visit it.",
    questions: [
      { q: "What’s the best free alternative to Vercel?", a: "For a static site, Netlify, Cloudflare or Render. For a server, Render’s free plan and roll both sleep when nobody visits: Render takes about a minute to wake and roll about 25 seconds." },
      { q: "Can I run Next.js without Vercel?", a: "Yes. Next.js runs as an ordinary Node.js server, so it works on Render, Railway, Fly.io and roll. You lose the many places Vercel answers from." },
    ],
  },
  railway: {
    answer: "Render is the closest to Railway, with fixed prices: $7 a month for an app and $6 for Postgres. Fly.io costs less for an app that’s always on, and runs in more places. roll puts every app to sleep by itself and has sandboxes for agents, but no Postgres and no disks yet.",
    wants: [
      { key: "idle", label: "$0 while nobody visits" },
      { key: "awake", label: "Always awake for under $10" },
      { key: "postgres", label: "Postgres" },
      { key: "disk", label: "Disks" },
      { key: "open", label: "Open source" },
    ],
    others: [
      render,
      fly,
      heroku,
      digitalocean,
      { ...ROLL_APPS, compared: "railway", suits: "Apps that stand alone and mostly sit idle, and computers for your agents. Your own domain isn’t ready yet." },
    ],
    stay: "Your project has a database, a disk and services that talk in private. Moving all of that for a few dollars rarely pays.",
    questions: [
      { q: "What’s like Railway but free?", a: "Render has free apps that sleep after 15 minutes, and roll has $10 of apps a month at no charge. Railway has a free plan too, with $5 of usage a month." },
      { q: "Which alternatives to Railway have a disk?", a: "Render at $0.25 a GB a month and Fly.io at $0.15. Apps on roll have none yet, so files have to go somewhere else." },
    ],
  },
  upstash: {
    answer: "Redis Cloud is the other big one, from $5 a month, with copies in several regions on its Pro plan. Render has a simple store beside your app for $10 a month. roll’s Redis sleeps when nobody uses it and goes back to any second of the last week, in one region and without a published price yet.",
    wants: [
      { key: "free", label: "Free to start" },
      { key: "http", label: "Works over HTTP" },
      { key: "regions", label: "Several regions" },
      { key: "undo", label: "Back to any second" },
      { key: "open", label: "Open source" },
    ],
    others: [
      { name: "Redis Cloud", mark: "redis", suits: "Somebody who wants Redis from the people who make it.", price: "30 MB free, then from $5 a month", has: ["free", "regions"], source: "https://redis.io/pricing/" },
      { name: "Render Key Value", mark: "render", suits: "An app that already runs on Render.", price: "25 MB free, then from $10 a month", has: ["free"], source: "https://render.com/pricing" },
      { name: "roll", compared: "upstash", suits: "Apps with quiet hours, and agents that each need a copy of the data.", price: "Not published yet", has: ["http", "undo", "open"] },
    ],
    stay: "Your code runs in many regions and reads close by, or you use Upstash’s own JSON and search commands.",
    questions: [
      { q: "Is there an open source alternative to Upstash?", a: "roll is open source, and its Redis answers the same HTTP requests as Upstash, so the @upstash/redis package works with it. You can also run Valkey or Redis yourself." },
      { q: "What costs less than Upstash?", a: "Little does for a small cache: Upstash is free up to 256 MB and 500,000 commands a month. With many millions of commands, a fixed plan is cheaper than paying by the command, and Upstash has those too, from $10 a month." },
    ],
  },
  algolia: {
    answer: "Typesense and Meilisearch are the closest to Algolia: both are open source, answer while you type and charge for the server and not for each search. Elastic Cloud suits large and unusual searches. roll answers the Elasticsearch API and sleeps when nobody searches, without a published price yet.",
    wants: [
      { key: "open", label: "Open source" },
      { key: "nocount", label: "No price for each search" },
      { key: "elastic", label: "The Elasticsearch API" },
      { key: "idle", label: "Sleeps when idle" },
      { key: "import", label: "roll can move you there" },
    ],
    others: [
      { name: "Typesense", mark: "typesense", suits: "A fast search box, on its cloud or on your own server.", price: "By the memory and processors of your cluster", has: ["open", "nocount"], source: "https://cloud.typesense.org/pricing" },
      { name: "Meilisearch", mark: "meilisearch", suits: "A search box that works well without much tuning.", price: "From $0.02 an hour, about $20 a month", has: ["open", "nocount"], source: "https://www.meilisearch.com/pricing" },
      { name: "Elastic Cloud", mark: "elastic", compared: "elastic-cloud", suits: "Big catalogues, logs, and searches with rules of their own.", price: "Hosted from $99 a month", has: ["nocount", "elastic"], source: "https://www.elastic.co/pricing/cloud-hosted" },
      { name: "roll", compared: "algolia", suits: "Apps with quiet hours, and anybody who knows Elasticsearch.", price: "Not published yet", has: ["open", "nocount", "elastic", "idle", "import"] },
    ],
    stay: "People who aren’t programmers run your shop’s search. Nothing here has Algolia’s analytics, A/B tests and recommendations together.",
    questions: [
      { q: "What’s the best open source alternative to Algolia?", a: "For a search box that answers while you type, Typesense or Meilisearch. Both are open source and have a cloud. If you’d rather have the Elasticsearch API, take roll, which is open source too, or OpenSearch." },
      { q: "How do I get my data out of Algolia?", a: "roll’s command line reads your indices with an Algolia key: `roll search migrate shop --from algolia --app-id YourAppID --dry-run` lists what comes over. It brings records, settings, synonyms and rules." },
    ],
  },
  e2b: {
    answer: `Daytona is the closest to E2B, with more languages, GPUs and nearly the same price. Modal suits Python and GPU work, and Vercel Sandbox a project that’s on Vercel already. roll suits coding agents that keep a computer for days: 2 vCPUs and 4 GB are ${sandbox} a month there, but it has no SDK.`,
    wants: [
      { key: "sdk", label: "An SDK" },
      { key: "gpu", label: "GPUs" },
      { key: "quiet", label: "Waiting costs no processor time" },
      { key: "cheap", label: "Under $15 for a whole month" },
      { key: "open", label: "Open source" },
    ],
    others: [
      { name: "Daytona", mark: "daytona", compared: "daytona", suits: "Products that start many sandboxes, on Linux or Windows, with or without a GPU.", price: `About ${month("Daytona")} for 2 vCPUs and 4 GB, never asleep`, has: ["sdk", "gpu"], source: "https://www.daytona.com/pricing" },
      { name: "Modal", mark: "modal", compared: "modal", suits: "Python, GPUs and sandboxes in one place.", price: `Up to ${month("Modal")} for the same in full use, less when it’s quiet`, has: ["sdk", "gpu", "quiet"], source: "https://modal.com/pricing" },
      { name: "Vercel Sandbox", mark: "vercel", suits: "An app on Vercel that has to run code it doesn’t trust.", price: `Up to ${VERCEL_SANDBOX} for the same in full use, less when it’s quiet`, has: ["sdk", "quiet"], source: "https://vercel.com/pricing" },
      { name: "roll", compared: "e2b", suits: "Coding agents like Claude Code that keep their computer for days.", price: `${sandbox} a month for the same, never asleep, with shared processors`, has: ["cheap", "open"] },
    ],
    stay: "Your product already starts its sandboxes with E2B’s SDK, or they run in your own cloud.",
    questions: [
      { q: "What’s the cheapest alternative to E2B?", a: `For a sandbox with 2 vCPUs and 4 GB that’s on all month, roll: ${sandbox}, with shared processors. E2B and Daytona come to about $121. If yours run for seconds at a time, compare the free credit first: $100 once at E2B, up to $200 once at Daytona and $30 a month at Modal.` },
      { q: "Is E2B open source?", a: "Yes, its code is on GitHub under Apache 2.0. roll is open source under the same licence." },
    ],
  },
  doppler: {
    answer: "Infisical is the closest to Doppler: it’s open source, free for five people or machines, and you can run it yourself. AWS Secrets Manager suits an app that lives on AWS, at $0.40 a month for each secret. roll has no price per person and starts your app with its secrets, but it’s in beta.",
    wants: [
      { key: "open", label: "Open source" },
      { key: "self", label: "On your own servers" },
      { key: "nopeople", label: "No price per person" },
      { key: "price", label: "A published price" },
      { key: "rotate", label: "Passwords that change by themselves" },
    ],
    others: [
      { name: "Infisical", mark: "infisical", compared: "infisical", suits: "A team that wants Doppler’s kind of service with the code open.", price: "Free for five, then $23 a month for each", has: ["open", "self", "price", "rotate"], source: "https://infisical.com/pricing" },
      { name: "AWS Secrets Manager", mark: "aws", suits: "An app on AWS with a few secrets that other AWS services read.", price: "$0.40 a month a secret, $0.05 for 10,000 reads", has: ["nopeople", "price"], source: "https://aws.amazon.com/secrets-manager/pricing/" },
      { name: "roll", compared: "doppler", suits: "Teams of any size, and apps that run on roll.", price: "No price per person, the rest not published yet", has: ["open", "self", "nopeople", "rotate"] },
    ],
    stay: "You’re three people or fewer, or you have a contract with an uptime promise in it.",
    questions: [
      { q: "Is there an open source alternative to Doppler?", a: "Two of them here: Infisical, which is MIT apart from its enterprise folder, and roll, which is Apache 2.0. You can run both on your own servers." },
      { q: "How do I get my secrets out of Doppler?", a: "`roll secrets import --from doppler` reads every environment with your own token and puts it in roll. With --dry-run it prints the names and changes nothing. Infisical and others have importers of their own." },
    ],
  },
};
