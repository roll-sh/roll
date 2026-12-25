import { madePath, engine } from "./data";

/** A piece of a text, as the engine keeps it. */
export type Token = { token: string; start_offset: number; end_offset: number; type: string; position: number };
/** One of its places in the text, with everything that's kept there: synonyms share one. */
export type Spot = { at: number; tokens: Token[] };
/** A field whose text can be tried. `searched` is what cuts what's typed, where that's told apart. */
export type Tried = { name: string; whole: boolean; searched?: string };

type Def = { type?: string; search_analyzer?: string; index?: boolean; properties?: Record<string, Def>; fields?: Record<string, Def> };
type Entry = { mappings?: { properties?: Record<string, Def> }; settings?: { index?: { analysis?: { analyzer?: Record<string, unknown> } } } };

/** The fields people search in by words or by the whole value, and the ways of cutting the index has of its own. */
export function cutsOf(text: string, index: string | undefined): { fields: Tried[]; own: string[] } {
  const said = JSON.parse(text) as Record<string, Entry>;
  const { mappings, settings } = said[index ?? ""] ?? Object.values(said)[0] ?? {};
  const own = Object.keys(settings?.index?.analysis?.analyzer ?? {});
  const usual = own.includes("default_search") ? "default_search" : undefined;
  const fields: Tried[] = [];
  const walk = (all: Record<string, Def> | undefined, before: string) => {
    for (const [key, def] of Object.entries(all ?? {})) {
      const name = before + key;
      if (def.index !== false && /^(text|match_only_text|search_as_you_type)$/.test(def.type ?? "")) fields.push({ name, whole: false, searched: def.search_analyzer ?? usual });
      if (def.index !== false && def.type === "keyword") fields.push({ name, whole: true });
      walk(def.properties, name + ".");
      walk(def.fields, name + ".");
    }
  };
  walk(mappings?.properties, "");
  // Those cut into words first: they're why somebody tries one.
  return { fields: fields.sort((a, b) => Number(a.whole) - Number(b.whole)), own: own.sort() };
}

export const cut = async (cluster: string, index: string, by: { field: string } | { analyzer: string }, text: string) => spotsOf((await engine<{ tokens?: Token[] }>("POST", `${madePath(cluster, index)}/analyze`, { ...by, text })).tokens ?? []);

export function spotsOf(tokens: readonly Token[]): Spot[] {
  const at = new Map<number, Token[]>();
  for (const t of tokens) at.set(t.position, [...(at.get(t.position) ?? []), t]);
  return [...at].sort(([a], [b]) => a - b).map(([at, tokens]) => ({ at, tokens }));
}

/** One begins with the other, and has only an ending more. */
const alike = (a: string, b: string) => {
  const [short, long] = a.length < b.length ? [a, b] : [b, a];
  return short.length > 2 && long.length - short.length < 4 && long.startsWith(short);
};

/** What a search for one finds in the other, in words. */
export function verdict(kept: readonly Spot[], typed: readonly Spot[], whole: boolean): { found: boolean; says: string } | undefined {
  if (!typed.length) return { found: false, says: "Nothing is left to search for. This field leaves out everything that was typed." };
  const words = new Set(kept.flatMap((s) => s.tokens.map((t) => t.token)));
  const hits = typed.filter((s) => s.tokens.some((t) => words.has(t.token))).length;
  if (whole) {
    if (hits) return { found: true, says: "Found. The value is exactly the same." };
    const cased = typed.some((s) => s.tokens.some((t) => [...words].some((w) => w.toLowerCase() === t.token.toLowerCase())));
    return { found: false, says: cased ? "Not found. Only upper and lower case differ, and to this field that's another value." : "Not found. This field only matches the whole value, just as it's written." };
  }
  // Another form of the same word is what people miss most.
  const near = !hits && typed.flatMap((s) => s.tokens.map((t) => [t.token, [...words].find((w) => alike(w, t.token))])).find(([, w]) => w);
  if (near) return { found: false, says: `Not found. The text says ${near[1]}, and here that isn't the same word as ${near[0]}. A field that knows its language finds both.` };
  if (!hits) return { found: false, says: typed.length === 1 ? "Not found. The text doesn't have this word." : "Not found. The text has none of these words." };
  if (hits === typed.length) return { found: true, says: typed.length === 1 ? "Found. The text has this word." : "Found. The text has every word." };
  return { found: true, says: `The text has ${hits} of ${typed.length} words. A search for any of them finds it, a search for all of them doesn't.` };
}
