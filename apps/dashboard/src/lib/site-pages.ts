import { compareFamily } from "./compare/pages";
import { COMPANY, LEGAL, legalHref, legalPage } from "./company";
import { DOCS_FAMILY } from "./docs";
import { CARD, pageHead, titled } from "./head";
import { AGENT_PROMPT, MCP_URL, PRODUCTS, productHref } from "./marketing";
import { GITHUB_REPO } from "./own-stars";
import { QUESTIONS, WHAT_IS_ROLL } from "./questions";
import { breadcrumbs, faqPage, HOME_PICTURE, organization, SITE, textHref, type Family, type SitePage } from "./site-family";

/**
 * What the public pages say about themselves to search engines, AI assistants and whoever gets a
 * link to one: a title that says what it is, a description in plain words, a picture, the page's
 * one address, and the facts as data. `public/sitemap.xml` and `public/llms.txt` are made from it
 * (site-pages.test.ts). It loads with a page, never with the entry (docs/marketing.md, "Links, search and assistants").
 */
export { SITE };

/** The families of pages beside the products. A new one adds its pages here and its text to `TEXTS` (lib/site-text.ts). */
export const FAMILIES: Family[] = [DOCS_FAMILY, compareFamily];

/** A product's title and description, without "not open yet": that comes from its `status`. */
const ABOUT: Record<string, { title: string; description: string; alt: string }> = {
  postgres: {
    title: "Serverless Postgres with a copy for every agent",
    description: "A Postgres database that sleeps when nobody is connected. Every agent can have its own copy of the data, and you can go back to any minute of the last week.",
    alt: "The database behind your app. A table of orders, and a bot with its own copy.",
  },
  redis: {
    title: "Serverless Redis that sleeps when idle",
    description: "Redis for your app. It works with the Redis clients you have, keeps your data when it restarts, and costs only its storage while nobody uses it.",
    alt: "Remembers things, very fast. A counter of visits, plugged in.",
  },
  nosql: {
    title: "Serverless Cassandra and DynamoDB tables",
    description: "For the things you have millions of, like messages and clicks. It works like Cassandra and ScyllaDB and takes the DynamoDB SDKs too.",
    alt: "Holds millions of rows. A grid that goes on to the horizon.",
  },
  search: {
    title: "Serverless search that works like Elasticsearch",
    description: "A search box for your shop, app or docs that understands typos. The Elasticsearch and OpenSearch clients work, and it sleeps when nobody searches.",
    alt: "Finds it, typos and all. Someone looks for a yelow lmap, and the yellow lamp lights up.",
  },
  storage: {
    title: "S3-compatible storage with an undo button",
    description: "Keeps your photos and files. Your S3 tools work as they are, and a file you deleted or overwrote can be brought back for seven days.",
    alt: "Keeps your photos and files. A photo of a cat in a bin, on its way back out.",
  },
  streams: {
    title: "Serverless event streams that work like Kafka",
    description: "Write down what happened once, and every service reads it at its own pace. The clients and tools made for Kafka connect as they are.",
    alt: "Tells everyone what happened. A megaphone, and three bots who heard it.",
  },
  queues: {
    title: "Serverless queues that work like RabbitMQ",
    description: "Keeps your jobs in line and gives each one to a single worker. If a worker stops halfway, another one gets it. Code for RabbitMQ only needs a new address.",
    alt: "Lines up the work. Parcels on a belt, and two bots who take them.",
  },
  tasks: {
    title: "Background jobs, cron and workflows over HTTP",
    description: "Say when a job should run and roll calls your address then. It tries again when that fails, and a workflow goes on where it stopped.",
    alt: "Does the job every morning. A bot asleep at three, with the week’s jobs ticked off.",
  },
  apps: {
    title: "App hosting that sleeps when nobody visits",
    description: "Puts your website, API or worker online with one command, from a folder, a repository or a Dockerfile. An app nobody visits costs nothing.",
    alt: "Puts your website online. A gelato shop with a queue in front of it.",
  },
  previews: {
    title: "Preview environments with a copy of your data",
    description: "Every pull request gets your app at its own address, with the change in it and a copy of your data. People leave notes on the page and sign it off.",
    alt: "Shows a change before it’s live. A cinema poster, before and after.",
  },
  code: {
    title: "Git hosting with a merge queue for coding agents",
    description: "Git hosting for dozens of agents at once. Changes land one after another, only once they’re tested, and everything can be mirrored to GitHub.",
    alt: "The home of your code. Three bots stack their changes onto your app.",
  },
  agents: {
    title: "Run Claude Code and Codex in cloud sandboxes",
    description: "Run Claude Code, Codex and other coding agents in cloud sandboxes or on your own computers, with the plans you have, and watch them from one place.",
    alt: "Bots that write your code. A house at night with a bot at work in every lit window.",
  },
  secrets: {
    title: "Secrets and environment variables for your apps",
    description: "Keys and environment variables in one place, for each environment. You choose who may see them, every look is written down, and no .env file goes around.",
    alt: "Keeps passwords and keys safe. A bot holds on to a padlock.",
  },
  access: {
    title: "MCP server and permissions for coding agents",
    description: "Connect Claude Code, Cursor, Codex or any MCP client with one yes. Let it work alone, ask you before the big things, or only look.",
    alt: "You say what agents may do. A corridor of doors, and one of them is open for a bot.",
  },
  gateway: {
    title: "One AI gateway for your Claude and ChatGPT plans",
    description: "Put your Claude, ChatGPT and other AI plans in one place and point every coding agent at it. When one plan hits its limit, the next takes over.",
    alt: "One AI plan is empty? On to the next. A bot beside three batteries.",
  },
};

export const SITE_PAGES: Record<string, SitePage> = {
  "/": {
    title: "Cloud for coding agents: sandboxes and hosting",
    shared: "roll · The cloud your agents ship to",
    description: "Your coding agents build it, roll runs it: sandboxes, app hosting, Redis, search and more. Apps and sandboxes nobody uses go to sleep, and sleep is free.",
    ...HOME_PICTURE,
  },
  "/products": {
    title: "All products: hosting, databases and agents",
    shared: "The full serverless stack",
    description: "Everything roll has: app hosting, databases, files, search, git, coding agents, secrets and more. See what each one is for, or say what you need.",
    picture: "products",
    alt: "The full serverless stack. Everything roll has, on three shelves.",
  },
  ...Object.fromEntries(
    PRODUCTS.map((p) => {
      const { title, description, alt } = ABOUT[p.slug]!;
      return [productHref(p.slug), { title, description: p.status ? `${description} Not open yet.` : description, picture: p.slug, alt }];
    }),
  ),
  "/download": { title: "Desktop app for macOS, Windows and Linux", description: "Your projects and your coding agents in an app of their own. It tells you when an agent needs you.", ...HOME_PICTURE },
  "/brand": { title: "Logo and brand", description: "roll’s logo, Horizon, as files to download, and how it’s used.", ...HOME_PICTURE },
  ...Object.fromEntries([undefined, ...LEGAL.map((l) => l.slug)].map((slug) => {
    const { title, description } = legalPage(slug)!;
    return [slug ? legalHref(slug) : "/legal", { title, description, ...HOME_PICTURE }];
  })),
  ...Object.assign({}, ...FAMILIES.map((f) => f.pages)),
};

const developer = { applicationCategory: "DeveloperApplication", operatingSystem: "Web" };

/** The facts of a page as schema.org has them: who roll is and what it costs, or which product a page is about. */
function facts(path: string, page: SitePage): object | undefined {
  const url = SITE + path;
  if (path === "/")
    return {
      "@context": "https://schema.org",
      "@graph": [
        organization,
        { "@type": "WebSite", "@id": `${SITE}/#site`, name: "roll", url, publisher: { "@id": organization["@id"] } },
        {
          "@type": "SoftwareApplication",
          name: "roll",
          url,
          description: WHAT_IS_ROLL,
          ...developer,
          publisher: { "@id": organization["@id"] },
          // docs/billing.md, "Plans".
          offers: [["Free", 0], ["Pro", 20], ["Team", 100], ["Scale", 500]].map(([name, price]) => ({ "@type": "Offer", name, price, priceCurrency: "USD", description: "a month" })),
        },
        faqPage([{ q: "What is roll?", a: WHAT_IS_ROLL }, ...QUESTIONS]),
      ],
    };
  const family = FAMILIES.find((f) => path in f.pages);
  if (family) return family.facts?.(path);
  const product = PRODUCTS.find((p) => productHref(p.slug) === path);
  return (
    product && {
      "@context": "https://schema.org",
      "@graph": [
        { "@type": "SoftwareApplication", name: `roll ${product.name}`, url, description: page.description, ...developer, publisher: organization },
        breadcrumbs([["Products", "/products"], [product.name, path]]),
      ],
    }
  );
}

/** Whether a page is there as text too: all but the legal pages, which are what they are, and the logo's. */
export const hasText = (path: string) => path in SITE_PAGES && path !== "/brand" && !path.startsWith("/legal");

/** A page's whole head, for its route (lib/product-route.ts). */
export function siteHead(path: string) {
  const page = SITE_PAGES[path]!;
  const { title, description, picture, alt, shared = title } = page;
  const url = SITE + path;
  const head = pageHead({
    title,
    description,
    canonical: url,
    og: { title: shared, description, url, type: "website", image: { url: `${SITE}/opengraph-image/${picture}.png`, ...CARD, alt } },
  });
  // The same page as text, for an agent that reads the page (lib/site-text.ts).
  if (hasText(path)) head.links?.push({ rel: "alternate", type: "text/markdown", href: SITE + textHref(path) });
  const data = facts(path, page);
  return data ? { ...head, meta: [...head.meta, { "script:ld+json": data }] } : head;
}

/** `public/sitemap.xml`: every page above, and Explore, which leads to the public repositories. */
export const sitemap = () =>
  `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${[...Object.keys(SITE_PAGES), "/explore"].map((path) => `  <url><loc>${SITE}${path}</loc></url>`).join("\n")}\n</urlset>\n`;

/** `public/llms.txt` (llmstxt.org): roll in a page, for an AI assistant that was asked about it. */
export function llms(): string {
  const line = (path: string) => `- [${titled(SITE_PAGES[path]!.title)}](${SITE}${path}): ${SITE_PAGES[path]!.description}`;
  const products = (open: boolean) =>
    PRODUCTS.filter((p) => !p.status === open)
      .map((p) => `- [${p.name}](${SITE}${productHref(p.slug)}): ${ABOUT[p.slug]!.description} Works with: ${p.compat}. Used instead of: ${p.insteadOf}.`)
      .join("\n");
  return [
    "# roll",
    `> ${WHAT_IS_ROLL}`,
    `The name is written roll, in lowercase. Its website is ${SITE}, and it's made by ${COMPANY.name}.`,
    `Every page below but the legal ones is there as plain text too: add .md to its address (${SITE}/products/redis.md), or ask for it with "Accept: text/markdown". All of them in one file: ${SITE}/llms-full.txt`,
    "## Set somebody up",
    `- [SKILL.md](${SITE}/SKILL.md): the steps for a coding agent, signing up included. The sentence to give one: "${AGENT_PROMPT}"\n- MCP server, with sign-in in the browser: ${MCP_URL}\n- Source code: https://github.com/${GITHUB_REPO}`,
    "## Questions",
    ...QUESTIONS.map(({ q, a }) => `### ${q}\n\n${a}`),
    "## Products you can use",
    products(true),
    "## Products that aren't open yet",
    products(false),
    ...FAMILIES.flatMap((f) => [`## ${f.title}`, f.listing?.() ?? Object.keys(f.pages).map(line).join("\n")]),
    "## More",
    ["/products", "/download", ...LEGAL.map((l) => legalHref(l.slug))].map(line).join("\n"),
  ].join("\n\n") + "\n";
}

/** `public/.well-known/agent-skills/index.json` (agentskills.io, discovery 0.2.0): the skills an agent finds on roll.sh by itself. */
export function skillsIndex(skill: string, digest: string): string {
  const said = (key: string) => skill.match(new RegExp(`^${key}: (.*)$`, "m"))![1]!;
  return `${JSON.stringify({ $schema: "https://schemas.agentskills.io/discovery/0.2.0/schema.json", skills: [{ name: said("name"), type: "skill-md", description: said("description"), url: "/SKILL.md", digest: `sha256:${digest}` }] }, null, 2)}\n`;
}

/** `public/.well-known/ai-catalog.json`: where roll's MCP server says what it is (crates/roll-mcp/src/card.rs has the API's own). */
export const aiCatalog = () =>
  `${JSON.stringify({ specVersion: "1.0", entries: [{ identifier: "urn:air:roll.sh:mcp:roll", type: "application/mcp-server-card+json", url: `${new URL(MCP_URL).origin}/v1/mcp/server-card` }] }, null, 2)}\n`;
