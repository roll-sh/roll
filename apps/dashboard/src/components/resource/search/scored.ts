import type { Comparison, ExperimentResult } from "@/lib/search-analytics";
import { MAX_QUERIES, MAX_RATINGS, parseConfiguration, parseJudgments, type EvalConfiguration, type Evaluation, type Judgment, type JudgmentList, type Rating } from "@/lib/search-evaluate";
import { buildRequest, QUERY_TOKEN, type Config } from "@/lib/search-playground";

/** Rated searches and A/B tests as their pages say them: no React, nothing asked for. */

/** What a score is about, by the metrics every engine has. */
export const METRICS = {
  ndcg: { says: "Right ones on top", more: "The best ones first, as people read a list (nDCG@10)", metric: { dcg: { k: 10, normalize: true } } },
  first: { says: "First right one", more: "How far up the first right one is (MRR@10)", metric: { mean_reciprocal_rank: { k: 10, relevant_rating_threshold: 1 } } },
  precision: { says: "Few wrong ones", more: "How many of the first 10 are right (precision@10)", metric: { precision: { k: 10, relevant_rating_threshold: 1 } } },
  recall: { says: "None missed", more: "How many of all right ones are in the first 10 (recall@10)", metric: { recall: { k: 10, relevant_rating_threshold: 1 } } },
  err: { says: "Soon satisfied", more: "How soon somebody has found enough to stop reading (ERR@10)", metric: { expected_reciprocal_rank: { k: 10, maximum_relevance: 3 } } },
} as const;
export type Metric = keyof typeof METRICS;

/** How somebody rates one document for a search, as the number that's kept. */
export const RATES = [
  ["3", "Right"],
  ["1", "Fine"],
  ["0", "Wrong"],
] as const;

/** Parts of a search that have nothing to do with the order, and that scoring refuses. */
const BESIDES = ["highlight", "aggs", "aggregations", "suggest", "explain", "profile", "size", "from"];
/** A way of searching as it's scored: the search it sends, with a place for each rated search. Throws with what's in the way. */
export function configurationOf(name: string, cfg: Config, index: string): EvalConfiguration {
  // A template kept in the cluster, or a search application's own.
  if (cfg.mode === "raw" && cfg.raw.trim().startsWith("{")) return parseConfiguration(name, cfg.raw);
  if ((cfg.mode === "semantic" || cfg.mode === "hybrid") && cfg.semantic?.kind === "knn") throw new Error(`Your app turns each search into numbers before it asks ${cfg.semantic.field}, so it can't be scored here. A field that does that by itself can be.`);
  const built = buildRequest(cfg, index, { query: QUERY_TOKEN, size: 10 });
  if (!built.ok) throw new Error(built.reason);
  const request = JSON.parse(built.request.body) as Record<string, unknown>;
  for (const k of BESIDES) delete request[k];
  if (!JSON.stringify(request).includes(QUERY_TOKEN)) throw new Error(`It needs ${QUERY_TOKEN} where the search goes, or every search finds the same.`);
  return { name, request };
}

const tenth = (v: number) => Math.round(v * 1000) / 10;
/** From 0 to 100, since nobody thinks in 0.8241. */
export const scoreOf = (v: number | null | undefined) => (v == null ? "None" : tenth(v).toFixed(1));
/** By how much, with its sign. */
export function byOf(v: number) {
  const n = tenth(v);
  return n === 0 ? "0.0" : `${n > 0 ? "+" : "−"}${Math.abs(n).toFixed(1)}`;
}
/** Which of the two found more of what's right, in a sentence. */
export function outcome(c: NonNullable<Evaluation["comparison"]>): string {
  const d = c.difference === null ? null : tenth(c.difference);
  if (d === null) return "They can't be compared: one of them has no score.";
  if (d === 0) return c.better || c.worse ? "Even on the whole. Some searches are better, others worse." : "Both find the same.";
  return d > 0 ? `The change is better by ${d.toFixed(1)}.` : `The change is worse by ${Math.abs(d).toFixed(1)}.`;
}

/** What's pasted, or in a file, as rated searches. Throws with what's wrong with it. */
export function ratedIn(text: string): Judgment[] {
  const all = parseJudgments(text);
  if (!all.length) throw new Error("Nothing is rated in it.");
  if (all.length > MAX_QUERIES) throw new Error(`It has ${all.length} searches. A list holds ${MAX_QUERIES}.`);
  const wide = all.find((j) => (j?.ratings?.length ?? 0) > MAX_RATINGS);
  if (wide) throw new Error(`"${wide.query}" has ${wide.ratings.length} rated documents. A search can have ${MAX_RATINGS}.`);
  return all;
}
/** A list with one search's new ratings in it: they count over what was said of the same documents, and the others stay. */
export function withRated(all: readonly Judgment[], query: string, now: readonly Rating[]): Judgment[] {
  const q = query.trim();
  const was = all.find((j) => j.query === q);
  const next = { query: q, ratings: [...(was?.ratings ?? []).filter((r) => !now.some((n) => n._id === r._id)), ...now] };
  return was ? all.map((j) => (j === was ? next : j)) : [...all, next];
}

const DAY = 86_400_000;
/** What a list was made of, and the day it's gone if it doesn't stay. */
export function madeFrom(l: JudgmentList): { says: string; until?: number } {
  if (l.source !== "clicks") return { says: l.source === "import" ? "From a file" : "Rated by hand" };
  return { says: l.clicks?.index ? `From clicks in ${l.clicks.index}` : "From clicks", until: l.built_at && l.built_at + 30 * DAY };
}

/** What a test says about one of its ways so far, against the one it's compared with. */
export function verdict(c: Comparison | undefined, does: string): { says: string; sure?: "more" | "fewer" } {
  if (!c || c.state === "not_enough_data") return { says: "Too few searches to tell" };
  if (c.state !== "significant" || !c.difference) return { says: "No clear difference yet" };
  return c.difference > 0 ? { says: `More ${does}`, sure: "more" } : { says: `Fewer ${does}`, sure: "fewer" };
}
/** "9.1 to 14.6%": where a share really is, as far as so few searches can say. */
export const between = (i: readonly [number, number] | null | undefined) => (i ? `${tenth(i[0]).toFixed(1)} to ${tenth(i[1]).toFixed(1)}%` : "");
/** Only what this test counted has a column. */
export const counts = (x: ExperimentResult) => ({ goals: x.variants.some((v) => v.conversions > 0), worth: x.variants.some((v) => v.value > 0) });

/** A search application with a test on it, as a console sends it. Its name is a new one: this would replace one that's there. */
export const startOfTest = (index: string, fields: readonly string[]) =>
  `PUT /_application/search_application/${index}-test\n${JSON.stringify(
    {
      indices: [index],
      template: { script: { source: { query: { multi_match: { query: "{{q}}", fields, minimum_should_match: "{{must}}" } } }, params: { q: "", must: "1" } } },
      experiments: [
        {
          id: "every-word",
          variants: [
            { name: "control", weight: 50 },
            { name: "all-words-must-fit", weight: 50, params: { must: "100%" } },
          ],
        },
      ],
    },
    null,
    2,
  )}`;
