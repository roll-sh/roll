import { esJson, perIndexRoute, type Method } from "@/lib/search-api";
import { buildRequest, explainQueries, explanationOf, needsEmbedding, type Config, type Explanation, type Inputs, type Movement, type PlaygroundRequest } from "@/lib/search-playground";
import { E5 } from "./models";

export type Hit = { _index: string; _id: string; _score: number | null; _source?: Record<string, unknown>; highlight?: Record<string, string[]> };
export type Answered = { hits: Hit[]; total: number; atLeast: boolean; took: number; cfg: Config; inputs: Inputs };
type Answer = { took?: number; hits?: { total?: { value: number; relation: string } | number; hits?: Hit[] } };

/** What's written by hand is a search as well, and nothing else is sent from here. */
export function onlySearch({ method, path }: Pick<PlaygroundRequest, "method" | "path">) {
  const route = perIndexRoute(method, path);
  if (route?.method === "POST" && /\/search(\?|$)/.test(route.path)) return;
  throw new Error("Only a search of one index can be compared. It begins like POST /products/_search. Anything else is for Console.");
}

/** What a side's words are turned into where it searches by meaning in numbers. Each is asked for once. */
export type Embed = (endpoint: string, query: string) => Promise<number[]>;
export const embedder = (cluster: string): Embed => {
  const known = new Map<string, Promise<number[]>>();
  return (id, query) => {
    const key = `${id}\n${query}`;
    const has = known.get(key);
    if (has) return has;
    const asked = esJson<{ text_embedding?: { embedding: number[] }[] }>(cluster, "POST", `/_inference/text_embedding/${encodeURIComponent(id)}`, { input: query, ...(id === E5.id && { input_type: "search" }) }).then((r) => {
      const v = r.text_embedding?.[0]?.embedding;
      if (!v) throw new Error(`${id} answered without numbers for these words`);
      return v;
    });
    asked.catch(() => known.delete(key));
    known.set(key, asked);
    return asked;
  };
};

export async function answered(cluster: string, index: string, cfg: Config, query: string, size: number, embed: Embed): Promise<Answered> {
  if (cfg.mode === "raw") {
    const [method = "", path = ""] = cfg.raw.trim().split(/\s+/);
    onlySearch({ method: method.toUpperCase(), path });
  }
  const id = needsEmbedding(cfg);
  const inputs: Inputs = { query, size, vectors: id ? { [id]: await embed(id, query) } : {} };
  const built = buildRequest(cfg, index, inputs);
  if (!built.ok) throw new Error(built.reason);
  onlySearch(built.request);
  const r = await esJson<Answer>(cluster, built.request.method as Method, built.request.path, built.request.body);
  const total = r.hits?.total;
  const hits = r.hits?.hits ?? [];
  return { hits, total: typeof total === "number" ? total : total?.value ?? hits.length, atLeast: typeof total === "object" && total.relation === "gte", took: r.took ?? 0, cfg, inputs };
}

/** One word that brought a document here, and what it counted for. */
export type Counted = { word: string; field: string; counts: number };
/** Of the engine's own account, the words that counted. Where only the best field does, the others are left out. */
export function counted(e: Explanation): Counted[] {
  const weight = /^weight\((.+) in \d+\)/s.exec(e.description);
  if (weight) {
    const terms = [...weight[1].replace(/^Synonym\((.+)\)$/s, "$1").matchAll(/([^\s:]+):("[^"]*"|\S+)/g)].map((m) => [m[1], m[2].replace(/^"|"$/g, "")]);
    return terms.length ? [{ field: terms[0][0], word: [...new Set(terms.map(([, w]) => w))].join(" or "), counts: e.value }] : [];
  }
  const parts = e.details ?? [];
  if (/^max of:/.test(e.description)) return parts.length ? counted(parts.reduce((a, b) => (b.value > a.value ? b : a))) : [];
  return /^(sum of:|max plus)/.test(e.description) || parts.length === 1 ? parts.flatMap(counted) : [];
}

/** Where something is instead, as the end of a sentence. Two sides that search alike have no name of their own. */
export const elsewhere = (other: Config["mode"], here: Config["mode"]) => (other === here ? undefined : ({ keyword: "by words", semantic: "by meaning", hybrid: "by both", raw: undefined } as const)[other]);
/** How a document's place differs from the other side's, short and as a sentence. */
export function moved(m: Movement | undefined, here: Answered, other: Answered): [short: string, says: string] | undefined {
  if (!m || m.kind === "same") return;
  const by = elsewhere(other.cfg.mode, here.cfg.mode);
  if (m.kind === "up" || m.kind === "down") return [`${m.kind === "up" ? "↑" : "↓"} ${m.by}`, `${m.by} ${m.by === 1 ? "place" : "places"} ${m.kind === "up" ? "higher" : "lower"} than ${by ?? "on the other side"}`];
  // Fewer than were asked for are all there are. Otherwise it can still come further down.
  const { size } = other.inputs;
  return ["Only here", `Not ${other.hits.length < size ? "found" : `in the first ${size}`} ${by ?? "on the other side"}`];
}

export type Reason = { part: string | null; e: Explanation | null };
/** Why one document stands where it does, a part of the search at a time. It's asked as a search, which whoever may read the documents may send. */
export async function reasons(cluster: string, hit: Hit, cfg: Config, inputs: Inputs): Promise<Reason[]> {
  const queries = explainQueries(cfg, inputs);
  if (typeof queries === "string") throw new Error("This request has no query of its own, so there's nothing to explain.");
  return Promise.all(
    queries.map(async (q) => ({
      part: q.label,
      e: explanationOf(await esJson(cluster, "POST", `/${encodeURIComponent(hit._index)}/_search`, { size: 1, explain: true, _source: false, query: { bool: { must: [q.query], filter: [{ ids: { values: [hit._id] } }] } } })),
    })),
  );
}

const at = (source: Record<string, unknown> | undefined, field: string) => {
  const v = field in (source ?? {}) ? source![field] : field.split(".").reduce<unknown>((o, k) => (o && typeof o === "object" ? (o as Record<string, unknown>)[k] : undefined), source);
  return typeof v === "string" ? v : typeof (v as { text?: unknown } | undefined)?.text === "string" ? (v as { text: string }).text : undefined;
};
/** What a document is called and what it says, by the fields that were searched. */
export function shown(hit: Hit, searched: readonly string[]) {
  const all = searched.length ? searched : Object.keys(hit._source ?? {});
  // Its name, also when that isn't what was searched.
  const title = [...all, ...Object.keys(hit._source ?? {})].find((f) => /(^|\.)(title|name|subject|headline)$/i.test(f) && at(hit._source, f)) ?? all.find((f) => at(hit._source, f));
  const found = Object.entries(hit.highlight ?? {}).flatMap(([field, texts]) => texts.slice(0, 2).map((text) => ({ field, text })));
  const marked = found.find((f) => f.field === title && f.text.replace(/<\/?em>/g, "") === at(hit._source, title!));
  const says = found.filter((f) => f !== marked);
  const other = all.filter((f) => f !== title).map((f) => at(hit._source, f)).find(Boolean);
  return { title: marked?.text ?? (title ? at(hit._source, title) : undefined), says: says.length ? says.slice(0, 3) : other ? [{ field: "", text: other }] : [] };
}
