/**
 * A tiny search over a handful of things, with the rules of the real one: a word of three to five
 * letters may have one mistake and a longer one two (`"fuzziness": "AUTO"`, two letters swapped are
 * one), its first letter has to be right, the last word may still be being typed, a word in the
 * name counts three times one in the text, and a word somebody taught it is as good as its own.
 */

export interface Doc<Id extends string = string> {
  id: Id;
  name: string;
  about: string;
}
export type How = "same" | "taught" | "start" | "swap" | "missing" | "extra" | "wrong" | "two";
export interface Hit<Id extends string = string> {
  id: Id;
  score: number;
  /** The words of its name and text that matched. */
  words: ReadonlySet<string>;
}
export interface Found<Id extends string = string> {
  hits: Hit<Id>[];
  /** What the best hit has for the first word that wasn't typed the way it's written, or for the first word. */
  why: { typed: string; word: string; how: How; about: boolean } | null;
}

/** Words that say nothing about what's wanted, as Elasticsearch's English analyzer leaves out. */
const SKIP = new Set(["a", "an", "and", "at", "for", "in", "it", "of", "on", "or", "the", "to", "with"]);
export const words = (text: string) => text.toLowerCase().split(/[^a-z0-9]+/).filter((w) => w && !SKIP.has(w));

/** How many letters to change, add, drop or swap to get from `a` to `b`. */
export function edits(a: string, b: string): number {
  const d = Array.from({ length: a.length + 1 }, (_, i) => Array.from({ length: b.length + 1 }, (_, j) => (i ? (j ? 0 : i) : j)));
  for (let i = 1; i <= a.length; i++)
    for (let j = 1; j <= b.length; j++) {
      d[i][j] = Math.min(d[i - 1][j] + 1, d[i][j - 1] + 1, d[i - 1][j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
      if (i > 1 && j > 1 && a[i - 1] === b[j - 2] && a[i - 2] === b[j - 1]) d[i][j] = Math.min(d[i][j], d[i - 2][j - 2] + 1);
    }
  return d[a.length][b.length];
}

const mistakes = (typed: string) => (typed.length < 3 ? 0 : typed.length < 6 ? 1 : 2);

function match(typed: string, word: string, last: boolean): { how: How; worth: number } | null {
  if (typed === word) return { how: "same", worth: 1 };
  if (last && word.startsWith(typed)) return { how: "start", worth: 0.8 };
  if (typed[0] !== word[0] || Math.abs(typed.length - word.length) > mistakes(typed)) return null;
  const n = edits(typed, word);
  if (n > mistakes(typed)) return null;
  if (n === 2) return { how: "two", worth: 0.45 };
  return { how: typed.length < word.length ? "missing" : typed.length > word.length ? "extra" : [...typed].sort().join() === [...word].sort().join() ? "swap" : "wrong", worth: 0.6 };
}

/** `docs` for what somebody typed, best first. `taught` is the words it was told mean the same: `{ brolly: "umbrella" }`. */
export function search<Id extends string>(docs: readonly Doc<Id>[], query: string, taught: Readonly<Record<string, string>> = {}): Found<Id> {
  const typed = words(query);
  const all = docs.map((doc) => {
    const seen = new Set<string>();
    const whys: NonNullable<Found["why"]>[] = [];
    let score = 0;
    typed.forEach((t, i) => {
      let best: { how: How; worth: number; word: string; about: boolean } | null = null;
      for (const about of [false, true])
        for (const word of words(about ? doc.about : doc.name)) {
          const m = taught[t] === word ? { how: "taught" as const, worth: 1 } : match(t, word, i === typed.length - 1);
          if (!m) continue;
          seen.add(word);
          const worth = m.worth * (about ? 1 : 3);
          if (!best || worth > best.worth) best = { how: m.how, worth, word, about };
        }
      if (!best) return;
      score += best.worth;
      whys.push({ typed: t, word: best.word, how: best.how, about: best.about });
    });
    // Of two that match as well, the one with the shorter name is more about it.
    return { id: doc.id, score: score && score - words(doc.name).length * 0.05, words: seen, whys };
  });
  const hits = all.filter((h) => h.score > 0).sort((a, b) => b.score - a.score);
  const why = hits[0]?.whys.find((w) => w.how !== "same") ?? hits[0]?.whys[0] ?? null;
  return { hits: hits.map(({ id, score, words: w }) => ({ id, score, words: w })), why };
}

const HOW: Record<Exclude<How, "same" | "taught">, (typed: string, word: string) => string> = {
  start: (t, w) => `“${t}” is how ${w} starts.`,
  swap: (t, w) => `“${t}” is ${w} with two letters swapped.`,
  missing: (t, w) => `“${t}” is ${w} with a letter missing.`,
  extra: (t, w) => `“${t}” is ${w} with a letter too many.`,
  wrong: (t, w) => `“${t}” is ${w} with one letter wrong.`,
  two: (t, w) => `“${t}” is ${w} with two mistakes.`,
};

/** Why the first one is first, in words. */
export function because({ why }: Found): string {
  if (!why) return "";
  const { typed, word, how, about } = why;
  if (how === "taught") return `You taught it that ${typed} means ${word}.`;
  if (how !== "same") return HOW[how](typed, word);
  return about ? `“${typed}” is in what’s written about it.` : `“${typed}” is in its name.`;
}
