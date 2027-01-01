import { CI_MINUTE } from "./ci-ran";
import { APP_HOUR, APP_RATES, APPS_FREE_USD, productBySlug, PRODUCTS, SANDBOX_RATE } from "./marketing";
import { CI_OPEN, FREE_SANDBOX_HOURS, PLAN, planOffers, PLANS, PLANS_OPEN, SANDBOXES_TODAY, type Plan } from "./plans";
import { demoSandboxPrice, HOURS_A_MONTH, MACHINE_RATES, WORK_HOURS_A_MONTH } from "./sandbox-sizes";
import { breadcrumbs, faqPage, organization, SITE, type Family } from "./site-family";
import { TEAM_MAIL } from "./team-mail";

/** What roll costs, for /pricing and its Markdown (pricing-text.ts): every number in both is from here. */


export const money = (usd: number) => `$${usd.toLocaleString("en-US", usd % 1 ? { minimumFractionDigits: 2, maximumFractionDigits: 2 } : {})}`;
/** To the cent, as on a bill. */
export const cents = (usd: number) => `$${usd.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
export const count = (n: number) => n.toLocaleString("en-US");
export const power = ([vcpus, gb]: readonly [number, number]) => `${vcpus} vCPUs, ${gb} GB`;

/** A GB of a sleeping sandbox's disk for a month, past the plan's free ones. */
export const ASLEEP_GB = (SANDBOX_RATE.stopped.price_usd / 8) * HOURS_A_MONTH;

/** The sizes of a sandbox (`machines_sizes`, crates/code-control/src/agents/sandbox/mod.rs; `roll sandbox sizes`). */
const size = (id: "standard" | "large" | "xlarge", name: string, vcpus: number, memory: number, disk: number, own: boolean) => {
  const hour = demoSandboxPrice("shared", vcpus, memory, disk).running.price_usd;
  return {
    id, name, vcpus, memory, disk, hour,
    month: hour * HOURS_A_MONTH,
    work: hour * WORK_HOURS_A_MONTH,
    /** Running all month on a machine of its own. */
    dedicated: own ? demoSandboxPrice("vm", vcpus, memory, disk).running.price_usd * HOURS_A_MONTH : undefined,
  };
};
export const SIZES = [size("standard", "Standard", 2, 4, 8, true), size("large", "Large", 4, 8, 16, true), size("xlarge", "X-large", 4, 16, 32, false)];
export type SizeId = (typeof SIZES)[number]["id"];
/** Team and Scale may have larger ones than the list above offers yet. */
export const LARGEST_TODAY = "The largest to pick today are X-large and, dedicated, Large.";

/** What somebody would run in a month. */
export interface Month {
  bots: number;
  /** Hours each of them is awake. */
  hours: number;
  size: SizeId;
  visits: number;
  /** CI minutes of a job with 2 vCPUs. */
  ci: number;
}

/** What a visit to the website sends, in MB, and how long the app waits for the next one before it sleeps. */
export const VISIT_MB = 1;
export const LINGERS = 10;

/** Hours a month the website is awake: how often somebody came in the last ten minutes, when visits come at any moment of the month. */
export const webHours = (visits: number) => HOURS_A_MONTH * (1 - Math.exp(-(visits * LINGERS) / (HOURS_A_MONTH * 60)));

/** What a month uses at list prices, on a plan: its free sleeping disk and CI minutes are taken off. */
export function usage(m: Month, plan: Plan) {
  const s = SIZES.find((x) => x.id === m.size)!;
  const asleepGb = m.bots * s.disk * (1 - m.hours / HOURS_A_MONTH);
  const sandboxes = m.bots * m.hours * s.hour;
  const asleep = Math.max(0, asleepGb - plan.asleepGb) * ASLEEP_GB;
  const web = webHours(m.visits) * APP_HOUR;
  const sent = ((m.visits * VISIT_MB) / 1_000) * APP_RATES.sentGb;
  const ci = Math.max(0, m.ci - plan.ciMinutes) * CI_MINUTE;
  return { sandboxes, asleep, web, sent, ci, all: sandboxes + asleep + web + sent + ci };
}

export interface Bill {
  plan: Plan;
  uses: ReturnType<typeof usage>;
  /** The plan's price, and what it used past it. */
  usd: number;
  over: number;
  /** Why the plan doesn't hold this month. */
  no?: string;
}

export function billOn(plan: Plan, m: Month): Bill {
  const uses = usage(m, plan);
  const over = plan.usd ? Math.max(0, uses.all - plan.usd) : 0;
  return { plan, uses, over, usd: plan.usd + over, no: whyNot(plan, m, uses) };
}

/** Free stops at what it has; a paid plan only has limits. */
function whyNot(plan: Plan, m: Month, uses: ReturnType<typeof usage>): string | undefined {
  const s = SIZES.find((x) => x.id === m.size)!;
  if (m.bots > 0 && m.hours > 0) {
    if (m.bots > plan.awake) return `${plan.awake === 1 ? "One sandbox" : `${count(plan.awake)} sandboxes`} awake at once`;
    if (s.vcpus > plan.largest[0] || s.memory > plan.largest[1]) return "Standard sandboxes only";
    if (!plan.usd && m.hours > FREE_SANDBOX_HOURS) return `${FREE_SANDBOX_HOURS} hours of a sandbox`;
  }
  if (m.bots > plan.sandboxes) return `${count(plan.sandboxes)} sandboxes in all`;
  if (plan.usd) return;
  if (uses.asleep > 0) return `${plan.asleepGb} GB of sleeping disk`;
  if (uses.web + uses.sent > APPS_FREE_USD) return `$${APPS_FREE_USD} of apps`;
  if (uses.ci > 0) return `${count(plan.ciMinutes)} CI minutes`;
}

/** The month on every plan, and the one that costs least of those that hold it: the larger one when two cost the same, for what it has beside. */
export function bills(m: Month): { all: Bill[]; best?: Bill } {
  const all = PLANS.map((p) => billOn(p, m));
  return { all, best: all.filter((b) => !b.no).sort((a, b) => Math.round((a.usd - b.usd) * 100) || b.plan.usd - a.plan.usd)[0] };
}

/** The most a month can cost on a plan, with its own cap or another. */
export const mostOn = (plan: Plan, cap = plan.cap) => plan.usd + cap;

const named = (names: string[]) => `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;
export const NOT_OPEN = named([...PRODUCTS.filter((p) => p.status).map((p) => p.name)]);

/** What the page says above the plans while nobody can buy one. */
export const TODAY = PLANS_OPEN
  ? undefined
  : `roll is in beta. Paid plans can’t be bought yet, and nobody is charged for anything. The limits below start with paid plans. Until then an account can have ${SANDBOXES_TODAY} sandboxes and use $${APPS_FREE_USD} of apps a month.`;

export interface Price {
  /** The product's page, if it has one. */
  slug?: string;
  name: string;
  price: string;
  how: string;
}
const of = (slug: string, price: string, how: string): Price => ({ slug, name: productBySlug(slug)!.name, price, how });

/** Everything but the sandboxes' sizes, which have a table of their own. */
export const PRICES: Price[] = [
  of("apps", `${cents(APP_HOUR * HOURS_A_MONTH)} a month if it never sleeps`, `For half a vCPU and 512 MB of memory, the size an app starts with. An app sleeps ${LINGERS} minutes after its last visitor and costs nothing until the next one. Sending data costs ${cents(APP_RATES.sentGb)} a GB. Requests are free. Free has $${APPS_FREE_USD} of them a month, and past that they’re paused until the next one. On a paid plan they come out of what the plan includes.`),
  { name: "CI", price: `${cents(CI_MINUTE * 1_000)} for 1,000 minutes`, how: `For jobs with 2 vCPUs and 8 GB of memory, after your plan’s free minutes. A job with 4 vCPUs uses them twice as fast. Starting a job is free, and so is waiting for a machine.${CI_OPEN ? "" : " CI on roll isn’t open to everyone yet."}` },
  of("redis", "No charge today", "Redis has no price yet. It sleeps when nobody uses it and keeps your data."),
  of("search", "No charge today", "Search has no price yet. It sleeps when nobody searches and keeps your data."),
  of("previews", "No charge today", "Previews have no price of their own. Each one shows what it uses, and you can give a project a monthly budget."),
  of("gateway", "The computer it runs on", "Run it on a computer of yours for nothing, or on a sandbox at a sandbox’s price. Your AI plans stay between you and the companies that sell them."),
  of("agents", "The sandbox they work in", "On your own computer agents cost nothing here. In a sandbox you pay for the sandbox. They use the AI plan or key you already have."),
  of("code", "No charge", "Repositories, pull requests and the merge queue have no price."),
  of("secrets", "No charge", "Secrets have no price."),
  of("access", "No charge", "Connecting agents and choosing what they may do has no price."),
  { name: "Packages", price: "Not open yet", how: "An image registry. Its list prices are $0.023 for a GB stored for a month and $0.09 for a GB downloaded. What roll’s own apps download is free." },
];

/** What the prices above are made of, for who has to work out a size of their own. */
const { shared, vm } = MACHINE_RATES;
export const RATES: { what: string; price: string; each: string }[] = [
  { what: "Sandbox, vCPU", price: `$${shared.vcpu}`, each: "an hour awake" },
  { what: "Sandbox, memory", price: `$${shared.memoryGb}`, each: "a GB, an hour awake" },
  { what: "Dedicated sandbox, vCPU", price: `$${vm.vcpu}`, each: "an hour awake" },
  { what: "Dedicated sandbox, memory", price: `$${vm.memoryGb}`, each: "a GB, an hour awake" },
  { what: "Any sandbox, disk", price: `$${shared.diskGb}`, each: `a GB, an hour (${cents(ASLEEP_GB)} a month)` },
  { what: "App, vCPU", price: `$${APP_RATES.vcpuSecond.toFixed(6)}`, each: "a second awake" },
  { what: "App, memory", price: `$${APP_RATES.gbSecond.toFixed(6)}`, each: "a GB, a second awake" },
  { what: "App, data sent", price: cents(APP_RATES.sentGb), each: "a GB" },
  { what: "App, build", price: `$${APP_RATES.buildMinute}`, each: "a minute, twice that on a medium builder and four times on a large one" },
  { what: "App, kept logs and caches", price: cents(APP_RATES.storedGb), each: "a GB for a month. Logs of the last week are free" },
  { what: "CI, vCPU", price: `$${CI_MINUTE / 2}`, each: "a minute, with 4 GB of memory" },
];
/** What the table of those leaves out. */
export const RATES_NOTE = "Time is counted by the millisecond for sandboxes and CI, and by the second for apps. vCPU and memory cost 5% more on a sandbox with more than 32 GB, and a dedicated one with 64 GB pays for at least 10 minutes each time it starts.";

/** What the spend cap does (docs/billing.md, "Spend cap"; crates/roll-billing/src/lib.rs). */
export const CAP_FACTS: { title: string; body: string }[] = [
  { title: "You choose the cap.", body: `It’s the most a month may cost past your plan’s price. It starts at twice the price, so ${named(PLANS.filter((p) => p.cap).map((p) => `${money(p.cap)} on ${p.name}`))}. An owner or admin can set any other amount, $0 included.` },
  { title: "At the cap, things go to sleep.", body: "Your sandboxes sleep, no new one starts and CI takes no new jobs. Nothing is deleted." },
  { title: "You never pay past it.", body: "If something still ran in the moments before it slept, roll pays for that." },
  { title: "It ends when you say so.", body: "Raise the cap, or wait for the first of the month, and everything can run again." },
];

export const QUESTIONS: { q: string; a: string }[] = [
  { q: "Is there a free plan?", a: `Yes. Free costs $0 and needs no card. Every month it has ${FREE_SANDBOX_HOURS} hours of a sandbox, $${APPS_FREE_USD} of apps, ${count(PLAN.free.ciMinutes)} CI minutes and ${PLAN.free.asleepGb} GB of disk for sandboxes that sleep.` },
  ...(PLANS_OPEN ? [{ q: "Who can buy a paid plan?", a: "Anyone who uses roll for their business or work. Paid plans aren’t for private use. You buy one on your billing page, by card, Apple Pay, Google Pay, Link or Amazon Pay." }] : [{ q: "Can I buy a paid plan today?", a: "Not yet. roll is in beta: anyone can ask to join by signing in, and nobody is charged. Paid plans are for businesses, not for private use." }]),
  { q: "What happens when I reach the limit?", a: "On Free, a product stops when what it includes is used up, and goes on next month. On a paid plan you first use up the plan’s price, then you pay for what’s above it, until your spend cap. At the cap your sandboxes go to sleep. Nothing is deleted on any plan." },
  { q: "When am I charged?", a: "When you buy a plan you pay for the days left of the month, and you get that back as usage. After that the plan renews on the 1st. Usage past it is charged during the month, each time it reaches the plan’s price or $100, whichever is less. What’s left is charged when the month ends." },
  { q: "Do I pay while things sleep?", a: `An app that sleeps costs nothing. A sleeping sandbox only has its disk, and that’s free up to ${PLAN.free.asleepGb} GB on Free and ${PLAN.pro.asleepGb} GB on Pro. Past that it’s ${cents(ASLEEP_GB)} a GB a month.` },
  { q: "Do I pay for each person?", a: "No. A plan is for one account, yours or your organization’s, and its price is the same however many people are in it." },
  { q: "Is VAT included?", a: "No. Prices are in US dollars, without VAT or similar taxes. Where we have to charge tax, we add it and show it before you pay." },
  { q: "Can I get a refund?", a: "We don’t refund a month that has started or usage you didn’t use, except where the law or our terms say we must. Usage that’s left at the end of a month doesn’t move to the next one." },
  { q: "How do I cancel?", a: "On your billing page, at any time. The plan runs to the end of the month you’ve paid for and isn’t charged again." },
  { q: "What if a payment fails?", a: "Your account has the limits of Free until it’s paid, and what’s running past them stops. Nothing is deleted. We try the payment again, and your plan is back as soon as it’s paid." },
  { q: "Are AI models included?", a: "No. Your agents use the Claude, ChatGPT or other plan you already have, or your own key. roll adds nothing to what those cost." },
];

/** Who to write to for more than Scale. */
export const ENTERPRISE = { text: "Need more than Scale? Enterprise has a price and limits of its own.", mail: TEAM_MAIL };

const PATH = "/pricing";
export const PRICING: Family = {
  title: "Pricing",
  pages: {
    [PATH]: {
      title: "Pricing: plans, sandboxes, apps and CI",
      description: "Start for free. Pro is $20 a month, and you get it back as usage. What sandboxes, apps, CI and the rest cost, and how the spend cap works.",
      picture: "pricing",
      alt: "What roll costs. Three bots and a website on a shop’s scale.",
    },
  },
  facts: () => ({
    "@context": "https://schema.org",
    "@graph": [
      breadcrumbs([["Pricing", PATH]]),
      { "@type": "SoftwareApplication", name: "roll", url: `${SITE}/`, applicationCategory: "DeveloperApplication", operatingSystem: "Web", publisher: organization, offers: planOffers() },
      faqPage(QUESTIONS),
    ],
  }),
};
