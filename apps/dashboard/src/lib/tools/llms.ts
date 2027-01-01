/** An llms.txt written and checked as https://llmstxt.org says, version 2.1 (November 2026). */
export const SPEC = { url: "https://llmstxt.org", version: "2.1", read: "1 January 2027" };

export interface LlmsLink {
  name: string;
  url: string;
  note: string;
}
export interface Llms {
  name: string;
  summary: string;
  details: string;
  sections: { title: string; links: LlmsLink[] }[];
}

const one = (s: string) => s.replace(/\s+/g, " ").trim();

export function writeLlms(f: Llms): string {
  const out = [`# ${one(f.name) || "Your site"}`];
  if (f.summary.trim()) out.push(`> ${one(f.summary)}`);
  // # and ## are the file's own, so a heading in the details goes a step down.
  if (f.details.trim()) out.push(f.details.trim().replace(/^#{1,2}\s+/gm, "### "));
  for (const s of f.sections) {
    const links = s.links.filter((l) => l.url.trim());
    if (!links.length) continue;
    out.push(`## ${one(s.title) || "Docs"}\n\n${links.map((l) => `- [${one(l.name).replace(/[[\]]/g, "") || one(l.url)}](${one(l.url).replace(/ /g, "%20").replace(/\)/g, "%29")})${l.note.trim() ? `: ${one(l.note)}` : ""}`).join("\n")}`);
  }
  return `${out.join("\n\n")}\n`;
}

export interface LlmsCheck {
  /** `bad` breaks the format, `warn` weakens it. */
  findings: { line: number; level: "bad" | "warn"; text: string }[];
  name: string;
  summary: string;
  sections: { title: string; links: LlmsLink[] }[];
}

const LINK = /^[-*+]\s+\[([^\]]*)\]\(([^)\s]*)\)\s*(.*)$/;

export function checkLlms(text: string): LlmsCheck {
  const out: LlmsCheck = { findings: [], name: "", summary: "", sections: [] };
  const add = (line: number, level: "bad" | "warn", t: string) => out.findings.push({ line, level, text: t });
  const lines = text.replace(/^\uFEFF/, "").split(/\r\n?|\n/);
  let section: LlmsCheck["sections"][number] | null = null;
  let titled = 0;
  let fence = false;
  let content = false;
  const empty = (line: number) => section && !section.links.length && add(line, "warn", `“${section.title}” has no links. A section is a list of them.`);
  let sectionLine = 0;
  const urls = new Map<string, number>();
  if (/^\s*<(!doctype|html)/i.test(text)) add(1, "bad", "This is a web page. The address probably answers with the site’s own 404 or home page.");

  for (const [i, raw] of lines.entries()) {
    const line = i + 1;
    const s = raw.trim();
    if (/^(```|~~~)/.test(s)) fence = !fence;
    if (!s || fence) continue;
    const h = /^(#{1,6})(\s*)(.*)$/.exec(s);
    if (h && h[1]!.length <= 2) {
      if (!h[2]) add(line, "bad", `A heading needs a space after ${h[1]}.`);
      if (h[1] === "#") {
        if (titled) add(line, "bad", `There’s already a # title on line ${titled}. Only one is allowed.`);
        else {
          if (content) add(line, "bad", "The title has to be the first thing in the file.");
          titled = line;
          out.name = h[3]!;
          if (!h[3]) add(line, "bad", "The title is empty. Put the name of the site or project there.");
        }
      } else {
        if (!titled) add(line, "bad", "A section stands before the # title.");
        empty(sectionLine);
        section = { title: h[3]!, links: [] };
        sectionLine = line;
        out.sections.push(section);
        if (/^optional$/i.test(h[3]!)) add(line, "warn", "“Optional” lost its special meaning in version 2. Name the section after what’s in it.");
      }
      content = true;
      continue;
    }
    if (s.startsWith(">") && !section) {
      if (!out.summary) out.summary = s.replace(/^>\s*/, "");
      content = true;
      continue;
    }
    const link = LINK.exec(s);
    if (link && section) {
      const [, name, url, rest] = link as unknown as [string, string, string, string];
      section.links.push({ name, url, note: rest.replace(/^:\s*/, "") });
      if (!name) add(line, "bad", "The link has no name.");
      if (!url) add(line, "bad", "The link has no address.");
      else if (/^http:\/\//i.test(url)) add(line, "warn", "The address is http. Assistants may refuse it, so use https.");
      const before = urls.get(url);
      if (url && before) add(line, "warn", `The same address is on line ${before}.`);
      else urls.set(url, line);
      if (rest && !rest.startsWith(":")) add(line, "bad", "A note goes after a colon: [name](address): what’s there.");
      else if (!rest) add(line, "warn", "No note. A few words after a colon tell an assistant whether it’s worth opening.");
    } else if (section && /^[-*+]\s/.test(s)) add(line, "bad", "A list item in a section has to start with a link: - [name](address): note.");
    content = true;
  }
  empty(sectionLine);
  if (!text.trim()) add(1, "bad", "The file is empty.");
  else if (!titled) add(1, "bad", "There’s no # title. It’s the one thing the format requires.");
  if (titled && !out.summary) add(titled, "warn", "No summary under the title. Add a line that starts with > and says what this is.");
  if (titled && !out.sections.length) add(titled, "warn", "No ## sections, so there’s nothing to follow. Add a list of your most useful pages.");
  const size = new TextEncoder().encode(text).length;
  if (size > 100_000) add(1, "warn", `It’s ${Math.round(size / 1024)} KB. An assistant reads it in one go, so keep the long texts behind its links.`);
  out.findings.sort((a, b) => a.line - b.line);
  return out;
}

export const EXAMPLE_LLMS: Llms = {
  name: "Harbor Books",
  summary: "An independent bookshop in Lisbon. Order online, or pick up the same day.",
  details: "Prices are in euros and include VAT. Opening hours change in August.",
  sections: [
    {
      title: "Shop",
      links: [
        { name: "New this week", url: "https://harborbooks.example/new.md", note: "Every title that arrived in the last seven days" },
        { name: "Delivery and returns", url: "https://harborbooks.example/delivery.md", note: "Costs by country, and 30 days to send a book back" },
      ],
    },
    { title: "Visit", links: [{ name: "Opening hours", url: "https://harborbooks.example/hours.md", note: "This month, holidays included" }] },
  ],
};
