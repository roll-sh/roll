import { breadcrumbs, SITE, type Family } from "../site-family";

/**
 * The free tools at `/tools`: which there are, and what each says of itself to a search engine. What
 * a tool does is a module beside this one, its words are in `words/`, and both load only on its page.
 */
export interface Tool {
  slug: string;
  name: string;
  /** What it does, in the few words the bench at `/tools` has for it. */
  does: string;
  title: string;
  description: string;
}

export const TOOLS = [
  {
    slug: "mcp-config",
    name: "MCP config",
    does: "One server, written for every client.",
    title: "MCP config generator for every client",
    description: "Write the MCP config for Claude Code, Claude Desktop, Cursor, VS Code, Codex, Windsurf or Zed, with the file it goes in. Paste one client’s config to get another’s.",
  },
  {
    slug: "github-actions-cost",
    name: "GitHub Actions cost",
    does: "What a workflow costs in a month.",
    title: "GitHub Actions cost calculator",
    description: "Paste a workflow and see the month’s bill: every job rounded up to a minute, the matrix counted, and your plan’s included usage taken off.",
  },
  {
    slug: "cron",
    name: "Cron expressions",
    does: "Cron in plain words, and back.",
    title: "Cron expression explainer and generator",
    description: "Read a cron expression in plain words, with its next ten runs in any time zone and what happens when the clocks change. Or write one from a sentence.",
  },
  {
    slug: "env-checker",
    name: ".env checker",
    does: "Finds what’s wrong in a .env.",
    title: ".env file checker and .env.example maker",
    description: "Finds duplicates, broken quotes, missing values and live keys in a .env file, and writes a safe .env.example. It runs in your browser and sends nothing.",
  },
  {
    slug: "secret-generator",
    name: "Secret generator",
    does: "Passwords, keys and UUIDs.",
    title: "Secret key, password and UUID generator",
    description: "Make passwords, hex and base64 keys, and UUIDs v4 and v7 in your browser, each with how strong it is and the command that makes one in a terminal.",
  },
  {
    slug: "jwt-decoder",
    name: "JWT decoder",
    does: "What’s in a token, and until when.",
    title: "JWT decoder and signature checker",
    description: "Decode a JSON Web Token, see what each claim means and when it expires, and check its signature with a secret or a public key. The token stays in your browser.",
  },
  {
    slug: "ai-crawlers",
    name: "AI crawlers",
    does: "Who robots.txt lets in.",
    title: "robots.txt for AI crawlers: check and write",
    description: "See which AI crawlers your robots.txt lets in, and write one that allows search and answers, training, or neither. Each crawler as its owner describes it.",
  },
  {
    slug: "llms-txt",
    name: "llms.txt",
    does: "Writes and checks an llms.txt.",
    title: "llms.txt generator and checker",
    description: "Write an llms.txt for your site from a few fields, or paste the one you have and check it line by line against llmstxt.org, version 2.1.",
  },
  {
    slug: "dockerfile",
    name: "Dockerfile",
    does: "A small, safe one for your app.",
    title: "Dockerfile generator: Node, Python, Go and more",
    description: "A small Dockerfile that doesn’t run as root, for Node, Next.js, Python, Go, Rust, Ruby, PHP or a static site, with its .dockerignore and every line explained.",
  },
  {
    slug: "redis-memory",
    name: "Redis memory",
    does: "What your keys take in memory.",
    title: "Redis memory calculator",
    description: "How much memory your Redis keys take, overhead included, for strings, hashes, lists, sets and sorted sets. Checked against Redis 7.2 and Valkey 9.2.",
  },
] as const satisfies readonly Tool[];

export type ToolSlug = (typeof TOOLS)[number]["slug"];

export const toolHref = (slug: string) => `/tools/${slug}`;
export const toolBySlug = (slug: string): Tool | undefined => TOOLS.find((t) => t.slug === slug);

export const TOOLS_INTRO = {
  h1: "Ten small tools, free",
  lead: "For people who build and run software. There’s no account, and everything happens in your browser: what you paste in is never sent anywhere.",
};

const picture = { picture: "tools", alt: "Ten small tools, free. A clock, a receipt, and a fence with the bots it lets in." };

export const TOOLS_FAMILY: Family = {
  title: "Free tools",
  pages: {
    "/tools": {
      title: "Free tools for developers, in your browser",
      description: "MCP configs, GitHub Actions bills, cron, .env files, secrets, JWTs, robots.txt for AI crawlers, llms.txt, Dockerfiles and Redis memory. Free, no account.",
      ...picture,
    },
    ...Object.fromEntries(TOOLS.map(({ slug, title, description }) => [toolHref(slug), { title, description, ...picture }])),
  },
  facts: (path) => {
    const tool = TOOLS.find((t) => toolHref(t.slug) === path);
    return {
      "@context": "https://schema.org",
      "@graph": tool
        ? [
            {
              "@type": "WebApplication",
              name: tool.name,
              url: SITE + path,
              description: tool.description,
              applicationCategory: "DeveloperApplication",
              operatingSystem: "Any",
              browserRequirements: "Requires JavaScript",
              isAccessibleForFree: true,
              offers: { "@type": "Offer", price: 0, priceCurrency: "USD" },
              publisher: { "@id": `${SITE}/#roll` },
            },
            breadcrumbs([["Free tools", "/tools"], [tool.name, path]]),
          ]
        : [
            { "@type": "ItemList", name: "Free tools", itemListElement: TOOLS.map((t, i) => ({ "@type": "ListItem", position: i + 1, name: t.name, url: SITE + toolHref(t.slug) })) },
            breadcrumbs([["Free tools", "/tools"]]),
          ],
    };
  },
};
