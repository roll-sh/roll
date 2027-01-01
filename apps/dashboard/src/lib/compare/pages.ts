import type { MarkName } from "@/components/marketing/compare/marks";
import { breadcrumbs, type Family, type SitePage } from "../site-family";

/**
 * The comparison pages: which there are, and what each says about itself. Light, since every public
 * page loads it with its head: what's compared is `records.ts` and `others.ts`, which only the page
 * that shows it loads (docs/marketing.md, "The comparison pages").
 */
export type Need = "apps" | "sandboxes" | "redis" | "search" | "secrets" | "gateway";

export interface Company {
  slug: string;
  name: string;
  mark: MarkName;
  need: Need;
  title: string;
  description: string;
}

export const COMPANIES: Company[] = [
  { slug: "heroku", name: "Heroku", mark: "heroku", need: "apps", title: "roll vs Heroku: price, sleep and how to move", description: "Heroku charges $7 a month for an app that never sleeps and has Postgres. On roll an app nobody visits costs nothing. Both side by side, and how to move." },
  { slug: "vercel", name: "Vercel", mark: "vercel", need: "apps", title: "roll vs Vercel: websites, APIs and workers", description: "Vercel runs your site close to its visitors, all over the world. roll runs any app or container in one place and lets it sleep. What each is good at, with prices." },
  { slug: "railway", name: "Railway", mark: "railway", need: "apps", title: "roll vs Railway: sleep, price and databases", description: "Railway has databases, disks and four regions. roll puts every idle app to sleep by itself and has sandboxes for agents. Prices and limits side by side." },
  { slug: "render", name: "Render", mark: "render", need: "apps", title: "roll vs Render: free apps, sleep and price", description: "Both have free apps that sleep. Render adds Postgres, disks and five regions, and $7 a month keeps an app awake. Where each one is the better choice." },
  { slug: "fly-io", name: "Fly.io", mark: "fly", need: "apps", title: "roll vs Fly.io: sleep, regions and price", description: "Fly.io starts a stopped app in about two seconds and runs in six regions. roll needs no settings to sleep and no card to start. Both side by side." },
  { slug: "e2b", name: "E2B", mark: "e2b", need: "sandboxes", title: "roll vs E2B: sandboxes for coding agents", description: "A 2 vCPU, 4 GB sandbox that never sleeps costs about $121 a month on E2B and $4.82 on roll. E2B has SDKs and runs in your own cloud. Compared in full." },
  { slug: "daytona", name: "Daytona", mark: "daytona", need: "sandboxes", title: "roll vs Daytona: sandbox price and limits", description: "Daytona has GPUs, Windows and five SDKs. The same small Linux sandbox costs about $121 a month there and $4.82 on roll. Prices and limits side by side." },
  { slug: "modal", name: "Modal", mark: "modal", need: "sandboxes", title: "roll vs Modal: sandboxes, GPUs and price", description: "Modal is for Python and GPUs, and bills the processor time you use. roll gives a coding agent a whole Linux computer that sleeps. Which one is for what." },
  { slug: "upstash", name: "Upstash", mark: "upstash", need: "redis", title: "roll vs Upstash: serverless Redis compared", description: "Upstash counts every Redis command and copies your data to regions all over the world. roll’s Redis sleeps, and you can go back to any second of the week." },
  { slug: "algolia", name: "Algolia", mark: "algolia", need: "search", title: "roll vs Algolia: search for a shop or an app", description: "Algolia has analytics, A/B tests and recommendations, and counts searches and records. roll’s search speaks Elasticsearch’s API. Which one to take, and how to move." },
  { slug: "elastic-cloud", name: "Elastic Cloud", mark: "elastic", need: "search", title: "roll vs Elastic Cloud: small search clusters", description: "Elastic makes Elasticsearch and runs it from $99 a month, with Kibana. roll’s search answers the same API and sleeps when nobody searches. Compared." },
  { slug: "doppler", name: "Doppler", mark: "doppler", need: "secrets", title: "roll vs Doppler: where to keep your secrets", description: "Doppler is free for three people, then $8 to $21 for each person. roll has no price per person and its code is open. What each does, and the import command." },
  { slug: "infisical", name: "Infisical", mark: "infisical", need: "secrets", title: "roll vs Infisical: two open secret stores", description: "Infisical charges for every person and machine that signs in, from $20 a month. roll doesn’t. Rotation, syncs, licences and the import command, side by side." },
  { slug: "litellm", name: "LiteLLM", mark: "litellm", need: "gateway", title: "roll vs LiteLLM: a gateway for AI models", description: "LiteLLM reaches over 100 model providers with your API keys. roll’s gateway is for coding agents and the Claude and ChatGPT plans you have. Compared." },
];

export const compareHref = (slug: string) => `/compare/roll-vs-${slug}`;
export const alternativesHref = (slug: string) => `/alternatives/${slug}`;
/** The company a `/compare/…` address names. */
export const comparedBy = (param: string) => COMPANIES.find((c) => `roll-vs-${c.slug}` === param);

/** The pages of everything else somebody could take, and how each opens. */
export const ALTERNATIVES: { slug: string; title: string; description: string }[] = [
  { slug: "heroku", title: "Heroku alternatives for small apps", description: "Render, Railway, Fly.io, DigitalOcean and roll in place of Heroku: what each costs for a small app, which ones sleep for free and which have Postgres." },
  { slug: "vercel", title: "Vercel alternatives for sites and APIs", description: "Netlify, Cloudflare Workers, Render, Railway and roll in place of Vercel: who each one suits, what it costs to start and where it runs." },
  { slug: "railway", title: "Railway alternatives, with prices", description: "Render, Fly.io, Heroku, DigitalOcean and roll in place of Railway: which have databases and disks, which sleep, and what a small app costs a month." },
  { slug: "upstash", title: "Upstash alternatives for serverless Redis", description: "Redis Cloud, a Redis of your own on Railway or Render, and roll in place of Upstash: prices, regions and who each one suits." },
  { slug: "algolia", title: "Algolia alternatives for site search", description: "Typesense, Meilisearch, Elastic Cloud and roll in place of Algolia: open source or not, what they count, and what the smallest one costs." },
  { slug: "e2b", title: "E2B alternatives for agent sandboxes", description: "Daytona, Modal, Vercel Sandbox and roll in place of E2B: what the same sandbox costs an hour, which have SDKs or GPUs, and how long one may run." },
  { slug: "doppler", title: "Doppler alternatives for app secrets", description: "Infisical, AWS Secrets Manager and roll in place of Doppler: what they charge for, which are open source and who each one suits." },
];

export const COMPARE_TITLE = "roll compared with what you use today";

const card = { picture: "compare", alt: "What do you use today? The marks of seven companies on a line, and roll’s below it." };

const pages: Record<string, SitePage> = {
  "/compare": {
    title: COMPARE_TITLE,
    description: "roll beside Heroku, Vercel, Railway, E2B, Upstash, Algolia, Doppler and others: prices, limits, and when the other one is the better choice.",
    ...card,
  },
  ...Object.fromEntries(COMPANIES.map(({ slug, title, description }) => [compareHref(slug), { title, description, ...card }])),
  ...Object.fromEntries(ALTERNATIVES.map(({ slug, title, description }) => [alternativesHref(slug), { title, description, ...card }])),
};

/** A page's own name in the trail above it. */
const trail = (path: string): [string, string][] => {
  const company = COMPANIES.find((c) => compareHref(c.slug) === path);
  const other = ALTERNATIVES.find((a) => alternativesHref(a.slug) === path);
  const first: [string, string] = ["Compare", "/compare"];
  if (company) return [first, [`roll vs ${company.name}`, path]];
  if (other) return [first, [`${COMPANIES.find((c) => c.slug === other.slug)!.name} alternatives`, path]];
  return [first];
};

export const compareFamily: Family = {
  title: "roll compared with others",
  pages,
  facts: (path) => ({ "@context": "https://schema.org", "@graph": [breadcrumbs(trail(path))] }),
};
