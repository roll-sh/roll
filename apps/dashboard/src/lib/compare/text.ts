import { SITE } from "../site-family";
import { OTHERS } from "./others";
import { ALTERNATIVES, alternativesHref, COMPANIES, compareHref, type Company } from "./pages";
import { apart, CHECKED_ON, NEEDS, RECORDS, rowsOf, type Step } from "./records";

/** The comparison pages as Markdown, from the records the pages show (`TEXTS`, lib/site-text.ts). Only the server loads it. */

const bold = (lines: { title: string; body: string }[]) => lines.map((l) => `- **${l.title}.** ${l.body}`).join("\n");
const asked = (questions: { q: string; a: string }[]) => `## Questions\n\n${questions.map(({ q, a }) => `### ${q}\n\n${a}`).join("\n\n")}`;
const steps = (all: Step[]) => all.map((s, i) => `${i + 1}. **${s.title}.**${s.body ? ` ${s.body}` : ""}${s.run ? `\n\n   \`\`\`sh\n${s.run.replace(/^/gm, "   ")}\n   \`\`\`` : ""}`).join("\n");
const link = (c: Company) => `[roll vs ${c.name}](${SITE}${compareHref(c.slug)})`;

function versus(company: Company): string {
  const { name, slug } = company;
  const r = RECORDS[slug]!;
  return [
    r.answer,
    `## ${name} and roll side by side`,
    `| | ${name} | roll |\n| --- | --- | --- |\n${rowsOf(company).map((row) => `| ${row.label} | ${row.theirs} | ${row.roll} |`).join("\n")}`,
    `## When ${name} is the better choice`,
    `${name} has these today, and roll doesn’t: ${r.has.join(", ")}.`,
    bold(r.theirs),
    "## When roll is the better choice",
    bold(r.ours),
    `## How to move from ${name} to roll`,
    r.move.lede,
    `**Before you start.** ${r.move.mind}`,
    steps(r.move.steps),
    asked(r.questions),
    `## Where this comes from`,
    `Read on ${name}’s own pages on ${CHECKED_ON}. Prices change, so look there before you decide.`,
    r.sources.map((s) => `- [${s.name}](${s.url})`).join("\n"),
    apart(name),
  ].join("\n\n");
}

function alternatives(slug: string): string {
  const a = OTHERS[slug]!;
  const name = COMPANIES.find((c) => c.slug === slug)!.name;
  return [
    a.answer,
    `| | Who it suits | What it costs |\n| --- | --- | --- |\n${a.others.map((o) => `| ${o.name} | ${o.suits} | ${o.price} |`).join("\n")}`,
    `## Which one has what`,
    a.wants.map((w) => `- **${w.label}:** ${a.others.filter((o) => o.has.includes(w.key)).map((o) => o.name).join(", ")}`).join("\n"),
    `## When to stay with ${name}`,
    a.stay,
    asked(a.questions),
    `## Where this comes from`,
    `Read on each company’s own pages on ${CHECKED_ON}.`,
    a.others.flatMap((o) => (o.source ? [`- [${o.name}](${o.source})`] : [])).join("\n"),
    `More about one of them: ${COMPANIES.filter((c) => c.slug === slug || a.others.some((o) => o.compared === c.slug && o.mark)).map(link).join(", ")}.`,
    apart("any of them"),
  ].join("\n\n");
}

const everything = () =>
  [
    ...NEEDS.flatMap(({ need, title }) => [
      `## ${title}`,
      COMPANIES.filter((c) => c.need === need)
        .map((c) => `- ${link(c)}: ${RECORDS[c.slug]!.short}`)
        .join("\n"),
    ]),
    "## What to take in place of them",
    ALTERNATIVES.map((a) => `- [${a.title}](${SITE}${alternativesHref(a.slug)}): ${a.description}`).join("\n"),
    `Every fact about another company was read on its own pages on ${CHECKED_ON}. ${apart("any of them")}`,
  ].join("\n\n");

export function compareText(path: string): string | undefined {
  if (path === "/compare") return everything();
  const company = COMPANIES.find((c) => compareHref(c.slug) === path);
  if (company) return versus(company);
  const other = ALTERNATIVES.find((a) => alternativesHref(a.slug) === path);
  if (other) return alternatives(other.slug);
}
