/** The docs' search, in the browser: what there is to find is asked for once, when somebody opens it. */

/** A heading of a page with what's under it; the page's own first lines have no anchor. */
export interface Findable {
  path: string;
  /** The page's title. */
  page: string;
  section: string;
  heading?: string;
  id?: string;
  text: string;
}

const words = (s: string): string[] => s.toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? [];
const starts = (all: string[], word: string) => all.some((w) => w.startsWith(word));

/** The places that have every word of `query`, the ones named so first. */
export function findDocs(all: Findable[], query: string, most = 12): Findable[] {
  const asked = words(query);
  if (!asked.length) return [];
  const phrase = asked.join(" ");
  const found: { f: Findable; score: number }[] = [];
  for (const f of all) {
    const name = words(f.heading ?? f.page);
    const page = words(`${f.page} ${f.section}`);
    const text = words(f.text);
    let score = 0;
    for (const w of asked) {
      const here = (name.includes(w) ? 12 : starts(name, w) ? 9 : 0) + (starts(page, w) ? 4 : 0) + (text.includes(w) ? 2 : starts(text, w) ? 1 : 0);
      if (!here) {
        score = 0;
        break;
      }
      score += here;
    }
    if (!score) continue;
    if (name.join(" ").includes(phrase)) score += 10;
    // A page before the parts of it, and a guide before a command's options.
    if (!f.heading) score += 3;
    if (f.path.startsWith("/docs/cli/") && asked[0] !== "roll") score -= 5;
    found.push({ f, score });
  }
  return found
    .sort((a, b) => b.score - a.score)
    .slice(0, most)
    .map((x) => x.f);
}

/** The words around the first one that was asked for, for a result's second line. */
export function around(text: string, query: string, most = 110): string {
  const first = words(query).map((w) => text.toLowerCase().indexOf(w)).filter((i) => i >= 0).sort((a, b) => a - b)[0] ?? 0;
  const from = first < most * 0.6 ? 0 : text.lastIndexOf(" ", first - 24) + 1;
  const cut = text.slice(from, from + most);
  return `${from ? "…" : ""}${cut.length < text.length - from ? `${cut.slice(0, cut.lastIndexOf(" "))}…` : cut}`;
}
