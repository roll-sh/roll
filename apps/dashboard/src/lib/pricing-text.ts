import { APPS_FREE_USD, productHref } from "./marketing";
import { FREE_SANDBOX_HOURS, PLANS, type Plan } from "./plans";
import { ASLEEP_GB, billOn, bills, CAP_FACTS, cents, count, ENTERPRISE, LARGEST_TODAY, money, mostOn, NOT_OPEN, power, PRICES, QUESTIONS, RATES, RATES_NOTE, SIZES, TODAY, type Month } from "./pricing";
import { SITE } from "./site-family";

/** /pricing as Markdown (site-text.ts), from the same data as the page. */

const table = (head: string[], rows: string[][]) => [head, head.map(() => "---"), ...rows].map((r) => `| ${r.join(" | ")} |`).join("\n");
const row = (what: string, of: (p: Plan) => string) => [what, ...PLANS.map(of)];

const plans = () =>
  table(["", ...PLANS.map((p) => p.name)], [
    row("A month", (p) => money(p.usd)),
    row("Comes back as usage", (p) => (p.usd ? money(p.usd) : `${FREE_SANDBOX_HOURS} hours of a standard sandbox and $${APPS_FREE_USD} of apps`)),
    row("Sandboxes awake at once", (p) => count(p.awake)),
    row("Sandboxes in all", (p) => count(p.sandboxes)),
    row("Largest sandbox", (p) => power(p.largest)),
    row("Largest dedicated sandbox", (p) => (p.dedicated ? power(p.dedicated) : "none")),
    row("Largest disk", (p) => `${p.disk} GB`),
    row("Free disk for sleeping sandboxes", (p) => `${count(p.asleepGb)} GB`),
    row("Free CI minutes a month (2 vCPUs)", (p) => count(p.ciMinutes)),
    row("CI jobs at once", (p) => (p.ciVcpus ? `${p.ciVcpus / 2} with 2 vCPUs` : "no limit")),
    row("Spend cap past the price, until you change it", (p) => (p.cap ? money(p.cap) : "none: it stops at what it includes")),
    row("The most a month costs with that cap", (p) => money(mostOn(p))),
  ]);

const EXAMPLES: { what: string; m: Month }[] = [
  { what: "One agent in a standard sandbox, 20 hours a month", m: { bots: 1, hours: 20, size: "standard", visits: 0, ci: 0 } },
  { what: "A website with 10,000 visits a month", m: { bots: 0, hours: 0, size: "standard", visits: 10_000, ci: 0 } },
  { what: "Three agents in standard sandboxes, 174 hours each (a 40-hour week)", m: { bots: 3, hours: 174, size: "standard", visits: 0, ci: 0 } },
  { what: "Those three agents, that website and 3,000 CI minutes", m: { bots: 3, hours: 174, size: "standard", visits: 10_000, ci: 3_000 } },
  { what: "Ten agents in large sandboxes that never sleep", m: { bots: 10, hours: 730, size: "large", visits: 0, ci: 0 } },
];
const examples = () =>
  table(["What runs", "Plan that fits for the least", "Usage at list price", "You pay a month"], EXAMPLES.map(({ what, m }) => {
    const best = bills(m).best!;
    return [what, best.plan.name, cents(billOn(best.plan, m).uses.all), cents(best.usd)];
  }));

export const pricingText = (path: string): string | undefined =>
  path !== "/pricing"
    ? undefined
    : [
        "roll is free to start. Pro is $20 a month, Team $100 and Scale $500, and the price comes back as usage: on Pro the first $20 of what you use is already paid. Past that you pay list price, up to a spend cap you choose.",
        TODAY,
        `## Plans\n\n${plans()}`,
        `A dedicated sandbox is a virtual machine of its own. One with 64 GB needs a paid invoice first. ${LARGEST_TODAY} ${ENTERPRISE.text} Write to ${ENTERPRISE.mail}.`,
        `## What sandboxes cost\n\nYou pay while a sandbox is awake. Asleep it's free up to your plan's free disk, and ${cents(ASLEEP_GB)} a GB a month past it.`,
        table(["Size", "What's in it", "Awake 174 hours (a 40-hour week)", "Awake all month", "Dedicated, awake all month", "An hour"], SIZES.map((s) => [s.name, `${s.vcpus} vCPUs, ${s.memory} GB of memory, ${s.disk} GB of disk`, cents(s.work), cents(s.month), s.dedicated ? cents(s.dedicated) : "not offered", `$${s.hour}`])),
        `## What everything else costs\n\n${table(["Product", "Price", "How it's counted"], PRICES.map((p) => [p.slug ? `[${p.name}](${SITE}${productHref(p.slug)})` : p.name, p.price, p.how]))}`,
        `${NOT_OPEN} aren't open yet and have no price here.`,
        `## Examples\n\n${examples()}`,
        "The website is an app with half a vCPU and 512 MB that sends 1 MB a visit. Its visits are spread over the whole month, which costs the most.",
        `## Rates\n\n${table(["What", "Price", "For"], RATES.map((r) => [r.what, r.price, r.each]))}\n\n${RATES_NOTE}`,
        `## The spend cap\n\n${CAP_FACTS.map((f) => `- **${f.title}** ${f.body}`).join("\n")}`,
        `## Questions\n\n${QUESTIONS.map(({ q, a }) => `### ${q}\n\n${a}`).join("\n\n")}`,
      ].filter(Boolean).join("\n\n");
