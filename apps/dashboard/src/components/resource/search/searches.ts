import type { AnalyticsList, QueryRow, SearchAnalytics } from "@/lib/search-analytics";

/** What people search for, as the page shows it: no React, nothing asked for. */
export const LISTS: readonly (readonly [AnalyticsList, string])[] = [["no_results", "Found nothing"], ["top", "Most searched"], ["low_ctr", "Rarely picked"]];
export const RANGES = [["24h", "Last 24 hours"], ["7d", "Last 7 days"], ["30d", "Last 30 days"]] as const;

type Row = Partial<QueryRow> & Pick<QueryRow, "searches" | "no_hits">;
/** Why somebody would look at it, in a sentence. `fixed`: it finds something since a meaning was saved here. */
export function because(r: Row, clicks: boolean, fixed = false): string {
  if (r.no_hits === r.searches && fixed) return "Every search for it found nothing until now.";
  if (r.no_hits === r.searches) return "Every search for it found nothing. If you have it under another name, say which.";
  if (r.no_hits) return "It finds something at times and nothing at others, so what it depends on came or went, or the app asks in two ways.";
  if (clicks && (r.ctr ?? 1) < 0.2) return "People see what it finds and pick little of it. What they mean may be further down, or missing.";
  return "";
}

/** One word or a few, as a list of synonyms takes them: a comma in it isn't the next one. */
const term = (t: string) => t.trim().replace(/\\/g, "\\\\").replace(/,/g, "\\,").replace(/=>/g, "\\=>");
/** "raincoat" and what somebody says it means, "rain jacket, anorak", as one rule. Nothing when nothing was said. */
export function ruleOf(word: string, means: string): string {
  const said = means.split(",").map(term).filter(Boolean);
  return said.length ? [term(word), ...said].join(", ") : "";
}

type Analysis = { filter?: Record<string, { synonyms_set?: string }>; analyzer?: Record<string, { filter?: string | string[] }> };
type Field = { type?: string; analyzer?: string; search_analyzer?: string; enabled?: boolean; properties?: Record<string, Field> };
/** Of what `GET /<index>` answers, the index that's written to now. */
function last(text: string) {
  const said = JSON.parse(text) as Record<string, { settings?: { index?: { analysis?: Analysis } }; mappings?: { properties?: Record<string, Field> }; data_stream?: string }>;
  return said[Object.keys(said).sort().at(-1)!] ?? {};
}
/** The lists of synonyms its searches read. */
export function setsOf(text: string): string[] {
  const { filter = {}, analyzer = {} } = last(text).settings?.index?.analysis ?? {};
  const used = new Set(Object.values(analyzer).flatMap((a) => a.filter ?? []));
  return [...new Set(Object.entries(filter).flatMap(([name, f]) => (f.synonyms_set && used.has(name) ? [f.synonyms_set] : [])))];
}

/** What was saved, in words: "raincoat means rain jacket or anorak." */
export function meansSaid(word: string, means: string, also: boolean): string {
  const said = means.split(",").map((t) => t.trim()).filter(Boolean);
  return `${word} ${also ? "also means" : "means"} ${new Intl.ListFormat("en", { type: "disjunction" }).format(said)}.`;
}

/** A name for an index's first list: its own, or the next one that's free. */
export function freeSet(index: string, taken: readonly string[]): string {
  let set = index;
  for (let n = 2; taken.includes(set); n++) set = `${index}-${n}`;
  return set;
}

type Flat = Record<string, string | boolean | string[] | null>;
/** What makes searches in an index follow a list. `back` takes the settings out again. */
export type Giving = { /** The fields that follow it. */ fields: string[]; settings: Flat; back: Flat; mapping: { properties: Record<string, Field> } };
/** Every field that's cut up as text is when nobody says how, with `analyzer` for what's searched in it. */
function following(all: Record<string, Field>, analyzer: string, names: string[], at = ""): Record<string, Field> {
  return Object.fromEntries(
    Object.entries(all).flatMap(([name, f]): [string, Field][] => {
      if (f.properties) {
        const properties = f.enabled === false ? {} : following(f.properties, analyzer, names, `${at}${name}.`);
        return Object.keys(properties).length ? [[name, { ...f, properties }]] : [];
      }
      if (f.type !== "text" || f.search_analyzer || (f.analyzer && !/^(default|standard)$/.test(f.analyzer))) return [];
      names.push(at + name);
      return [[name, { ...f, search_analyzer: analyzer }]];
    }),
  );
}
/** That for a list and what `GET /<index>` answers, or why it can't be done. Nothing that's stored is written again: only what's searched for is looked up in the list. */
export function givingOf(index: string, text: string, set: string): Giving | { no: string } {
  const { settings, mappings, data_stream } = last(text);
  if (data_stream) return { no: `${index} is a data stream. Each new part of it is made from its template, so that's where a list belongs.` };
  const { filter = {}, analyzer = {} } = settings?.index?.analysis ?? {};
  const own = { no: `The text in ${index} is split in a way of its own, so its synonyms have to be set up to fit that.` };
  if (analyzer.default || analyzer.default_search) return own;
  const plain = set.replace(/[^\w-]/g, "_");
  let name = plain;
  for (let n = 2; filter[`${name}_same`] || analyzer[`${name}_search`]; n++) name = `${plain}-${n}`;
  const fields: string[] = [];
  const properties = following(mappings?.properties ?? {}, `${name}_search`, fields);
  if (!fields.length) {
    const sets = setsOf(text);
    if (sets.length) return { no: `Searches in ${index} follow ${sets.join(" and ")} already, so the words belong there.` };
    return /"type"\s*:\s*"text"/.test(text) ? own : { no: `${index} has no text yet that somebody could search, so there's nothing to find under another name.` };
  }
  const [f, a] = [`index.analysis.filter.${name}_same.`, `index.analysis.analyzer.${name}_search.`];
  const made: Flat = { [f + "type"]: "synonym_graph", [f + "synonyms_set"]: set, [f + "updateable"]: true, [a + "type"]: "custom", [a + "tokenizer"]: "standard", [a + "filter"]: ["lowercase", `${name}_same`] };
  return { fields, settings: made, back: Object.fromEntries(Object.keys(made).map((k) => [k, null])), mapping: { properties } };
}
/** "searches in name and description", or how many when it's more than a few. */
export const inFields = (fields: readonly string[]) => `searches in ${fields.length > 3 ? `its ${fields.length} text fields` : new Intl.ListFormat("en").format(fields)}`;

/** Looks for it in every field and counts. As a filter, so that it isn't kept as something people searched for. */
export const countOf = (word: string) => ({ size: 0, track_total_hits: true, query: { bool: { filter: [{ multi_match: { query: word, fields: ["*"], lenient: true } }] } } });
/** The same search with what it finds, for the console. */
export const searchFor = (index: string, word: string) => `GET /${encodeURIComponent(index)}/_search\n${JSON.stringify({ query: { multi_match: { query: word, fields: ["*"], lenient: true } } }, null, 2)}\n`;

/** What an empty list says. */
export function emptyOf(list: AnalyticsList, a: SearchAnalytics): string {
  if (!a.totals.searches) return "Nobody searched for anything in this time.";
  if (list === "no_results") return "Every search found something.";
  if (list === "low_ctr") return a.totals.clicks ? "Of everything that's searched for, people pick something at least one time in five." : "Nothing says yet what people pick. It shows here once your app sends it.";
  return "Nobody searched for anything in this time.";
}
/** What an app sends when somebody picks something it found. */
export const PICKED = (index: string) => `PUT /_application/analytics/shop

POST /_application/analytics/shop/event/search_click
${JSON.stringify({ session: { id: "one per visit" }, user: { id: "one per visitor" }, page: { url: "https://example.com/search" }, search: { query: "what they typed", results: { items: [{ document: { id: "p-1", index } }] } }, document: { id: "p-1", index } }, null, 2)}
`;

const everywhere = (word: string) => ({ multi_match: { query: word, fields: ["*"], lenient: true } });
/** The same, best first. What puts them in order stands apart from the search, so this isn't kept as something people searched for either. */
export const bestOf = (word: string, size: number) => ({ size, ...(word.trim() ? { query: { bool: { filter: [everywhere(word)] } }, rescore: { window_size: 50, query: { rescore_query: everywhere(word) } } } : { query: { match_all: {} } }) });
/** The same as an app that follows a set of rules would have it. */
export const byRules = (ruleset: string, criteria: Record<string, string>, word: string, size: number) => {
  const found = { standard: { query: word.trim() ? { bool: { filter: [everywhere(word)] } } : { match_all: {} } } };
  return { size, retriever: { rule: { ruleset_ids: [ruleset], match_criteria: criteria, rank_window_size: 50, retriever: word.trim() ? { rescorer: { retriever: found, rescore: { window_size: 50, query: { rescore_query: everywhere(word) } } } } : found } } };
};
