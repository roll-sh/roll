import { AGENT_PROMPT, APPS_FREE_USD, ASLEEP_FREE_GB, PRODUCTS, SANDBOX_RATE } from "./marketing";
import { PLANS_OPEN } from "./plans";
import { formatMonthly } from "./sandbox-sizes";

const list = (names: string[]) => `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;

/**
 * What roll is, and what people ask about it, each with its whole answer in two or three sentences
 * that make sense on their own: the home page shows them, and search engines and AI assistants
 * quote them (lib/site-pages.ts). Every number is the one the rest of the site uses.
 */
export const WHAT_IS_ROLL =
  "roll is a cloud for software that coding agents write. Each agent gets a sandbox to work in, a computer of its own, and what it builds runs on roll too: websites and apps, Redis, search and secrets. People can do all of it by hand as well.";

export const QUESTIONS: { q: string; a: string }[] = [
  {
    q: "What does roll cost?",
    // docs/billing.md, "Plans": free has 20 awake hours of this size a month.
    a: `You can start for free, with 20 hours of a sandbox and $${APPS_FREE_USD} of apps every month. Pro is $20 a month, and you get that $20 back as usage. On Pro, a sandbox with 2 vCPUs and 4 GB of memory costs ${formatMonthly(SANDBOX_RATE.running.price_usd)} a month if it never sleeps.${PLANS_OPEN ? "" : " While roll is in beta nobody is charged."} Every price is at roll.sh/pricing.`,
  },
  {
    q: "What happens when nobody uses it?",
    // Apps: lib/marketing.ts; sandboxes: docs/billing.md, "Free while asleep"; Redis and search: an idle one is its storage.
    a: `It goes to sleep, and the next visit wakes it up. An app costs nothing while it sleeps. A sleeping sandbox is free up to ${ASLEEP_FREE_GB[0].gb} GB of disk on the free plan and ${ASLEEP_FREE_GB[1].gb} GB on Pro. Redis and search keep your data, and there’s no charge for either yet.`,
  },
  {
    q: "Which coding agents work with roll?",
    a: "Claude Code, Codex, Cursor and any other agent that can run commands or connect over MCP. In a sandbox on roll you can run Claude Code and Codex with the plan you already pay for.",
  },
  {
    q: "What can I use today?",
    a: `${list(PRODUCTS.filter((p) => !p.status).map((p) => p.name))}. ${list(PRODUCTS.filter((p) => p.status).map((p) => p.name))} aren’t open yet: we’re trying them out ourselves first.`,
  },
  {
    q: "Is roll open source?",
    a: "Yes. All of its code is on GitHub at github.com/roll-sh/roll, under the Apache 2.0 license.",
  },
  {
    q: "How do I start?",
    a: `Paste this into your coding agent: “${AGENT_PROMPT}” It gives you a link to sign in or sign up, asks what you want and builds it. Or sign in at roll.sh and do it yourself.`,
  },
];
