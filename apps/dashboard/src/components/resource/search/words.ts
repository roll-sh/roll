import { CRITERIA_WORDS, ruleShape, splitList, type CriteriaType, type QueryRule, type RuleDraft } from "@/lib/search-relevance";
import { SUGGEST } from "@/lib/search-suggestions";

/** Synonyms, rules and suggestions as their page shows them: no React, nothing asked for. */
export type FlatSettings = Record<string, { settings?: Record<string, unknown> }>;
export type Reads = { index: string; sets: string[]; /** It keeps what people search for. */ keeps: boolean; suggests: boolean };

const on = (v: unknown) => String(v ?? "false") === "true";
/** What each index has to do with them, by its settings: those roll or the engine made are left out. */
export function readsOf(all: FlatSettings): Reads[] {
  return Object.entries(all)
    .filter(([index, { settings: s = {} }]) => !index.startsWith(".") && s["index.roll.suggestions.source"] === undefined)
    .map(([index, { settings: s = {} }]) => ({
      index,
      sets: [...new Set(Object.entries(s).flatMap(([k, v]) => (/^index\.analysis\.filter\..+\.synonyms_set$/.test(k) ? [String(v)] : [])))],
      keeps: on(s["index.roll.analytics.enabled"]),
      suggests: on(s[SUGGEST.enabled]),
    }))
    .sort((a, b) => a.index.localeCompare(b.index));
}
export const readersOf = (all: readonly Reads[] | undefined, set: string) => (all ?? []).filter((r) => r.sets.includes(set)).map((r) => r.index);

export const listed = (all: readonly string[]) => (all.length < 2 ? all.join("") : `${all.slice(0, -1).join(", ")} and ${all.at(-1)}`);

const bare = (t: string) => t.replace(/\\(.)/g, "$1");
/** "tee, t-shirt" as two words, or "tv => television" as what becomes what. */
export function sides(text: string): { from: string[]; to?: string[] } {
  const s = ruleShape(text);
  return s.kind === "equivalent" ? { from: s.terms.map(bare) } : { from: s.from.map(bare), to: s.to.map(bare) };
}

/** What a list or a set of rules may be called here: it's part of an address that apps write. */
export function nameProblem(name: string, taken: readonly string[]): string | undefined {
  if (!/^[a-z0-9][a-z0-9_-]{0,62}$/.test(name)) return "Small letters, digits, dashes and underscores, beginning with a letter or a digit.";
  if (taken.includes(name)) return `There's already one called ${name}.`;
}

/** The part of a search that rules ask about when nothing else is said. */
export const TYPED = "query_string";
/** Which searches a rule is for: "raincoat", "begins with rain", "anything". */
export function whenOf(rule: Pick<QueryRule, "criteria">): string {
  const real = rule.criteria.filter((c) => c.type !== "always");
  if (!real.length) return "Every search";
  return real
    .map((c) => {
      const values = (c.values ?? []).join(" or ");
      if (c.metadata === TYPED || !c.metadata) return c.type === "exact" ? values : `${CRITERIA_WORDS[c.type] ?? c.type} ${values}`;
      return `${c.metadata} ${CRITERIA_WORDS[c.type] ?? c.type} ${values}`;
    })
    .join(", and ");
}
export function doesOf(rule: Pick<QueryRule, "type" | "actions">): string {
  const n = rule.actions.ids?.length ?? rule.actions.docs?.length ?? 0;
  return rule.type === "exclude" ? (n === 1 ? "Leaves one out" : `Leaves ${n} out`) : n === 1 ? "One comes first" : `${n} come first`;
}

/** Why a rule can't be saved as it is. */
export function missing(d: RuleDraft): string | undefined {
  for (const c of d.criteria) {
    if (c.type === "always") continue;
    if (!c.metadata.trim()) return "Say what your app calls the other thing it sends.";
    if (!splitList(c.values).length) return c.metadata === TYPED ? "Say what somebody searches for." : `Say what ${c.metadata} has to be.`;
    if (/^[lg]te?$/.test(c.type) && splitList(c.values).some((v) => !Number.isFinite(Number(v)))) return "More and less are for numbers.";
  }
  if (!(d.mode === "ids" ? splitList(d.ids) : d.docs.filter((x) => x._id)).length) return d.type === "exclude" ? "Choose what to leave out." : "Choose what comes first.";
}
export const HOW: readonly (readonly [CriteriaType, string])[] = [
  ["exact", "exactly"],
  ["fuzzy", "about, also mistyped"],
  ["contains", "anything with"],
  ["prefix", "what begins with"],
  ["suffix", "what ends with"],
  ["always", "anything at all"],
];
export const HOW_MUCH: readonly (readonly [CriteriaType, string])[] = [
  ["exact", "is"],
  ["contains", "has in it"],
  ["prefix", "begins with"],
  ["suffix", "ends with"],
  ["gt", "is more than"],
  ["gte", "is at least"],
  ["lt", "is less than"],
  ["lte", "is at most"],
  ["fuzzy", "is about"],
];

/** The list with one rule new or changed. A new one goes last, also where the others have places. */
export function withRule(all: readonly QueryRule[], rule: QueryRule): QueryRule[] {
  if (all.some((r) => r.rule_id === rule.rule_id)) return all.map((r) => (r.rule_id === rule.rule_id ? { ...rule, ...(r.priority !== undefined && { priority: r.priority }) } : r));
  const last = Math.max(-1, ...all.map((r) => r.priority ?? -1));
  return [...all, last < 0 ? rule : { ...rule, priority: last + 1 }];
}

/** What an app sends so that its searches follow the rules. */
export const followsRules = (index: string, ruleset: string, more: readonly string[] = []) => `POST /${encodeURIComponent(index)}/_search
${JSON.stringify(
  {
    retriever: {
      rule: {
        ruleset_ids: [ruleset],
        match_criteria: { [TYPED]: "what they typed", ...Object.fromEntries(more.map((k) => [k, "…"])) },
        retriever: { standard: { query: { multi_match: { query: "what they typed", fields: ["*"], lenient: true } } } },
      },
    },
  },
  null,
  2,
)}
`;
/** What an app sends at each letter. */
export const asksFor = (alias: string) => `POST /${encodeURIComponent(alias)}/_search
${JSON.stringify({ _source: false, suggest: { q: { prefix: "what they typed so far", completion: { field: "suggest", size: 8, skip_duplicates: true } } } }, null, 2)}
`;
