import { useEffect, useState } from "react";
import { esJson, type BranchRef } from "@/lib/search-api";
import { PROVIDERS } from "./providers";

/** A model the cluster may use, as it lists them. Its key is never in it. */
export type Endpoint = { inference_id: string; task_type: string; service: string; service_settings?: Record<string, unknown> };

/** The one roll runs itself, in about a hundred languages. Every cluster has it and it needs no key. */
export const E5 = { id: ".multilingual-e5-small-elasticsearch", name: "roll's own", model: ".multilingual-e5-small", dims: 384 };
/** Elastic's own run on machines for machine learning, which roll has none of, but for that one. */
const ELASTICS = ["elasticsearch", "elser"];
const modelOf = (e: Endpoint) => String(e.service_settings?.model_id ?? e.service_settings?.model ?? e.service_settings?.deployment_id ?? "");
export const rolls = (e: Endpoint) => ELASTICS.includes(e.service) && modelOf(e).startsWith(E5.model);
/** Those that run: people's own by name, then roll's. */
export const ours = (all: readonly Endpoint[]) =>
  all.filter((e) => rolls(e) || !ELASTICS.includes(e.service)).sort((a, b) => Number(a.inference_id === E5.id) - Number(b.inference_id === E5.id) || a.inference_id.localeCompare(b.inference_id));
/** Only admins may ask for them. */
export const readModels = async (cluster: string) => ours((await esJson<{ endpoints: Endpoint[] }>(cluster, "GET", "/_inference/_all")).endpoints);
export const calledModel = (id: string) => (id === E5.id ? E5.name : id);
/** The model itself, as its provider calls it. */
export const itsModel = (e: Endpoint) => modelOf(e).replace(/^\./, "").replace(/_linux-x86_64$/, "");

/** Whether what it makes of a text goes with a field's numbers. Where one doesn't say, it may. */
export function fits(e: Endpoint, dims: number | undefined) {
  const own = rolls(e) ? E5.dims : e.service_settings?.dimensions;
  return dims === undefined || typeof own !== "number" || own === dims;
}

type Fields = Record<string, { type?: string; dims?: number; properties?: Fields }>;
/** How many numbers each field that holds them has, of what `GET /<index>` answers. */
export function dimsIn(text: string) {
  const all = new Map<string, number>();
  const walk = (fields: Fields | undefined, before: string) => {
    for (const [name, f] of Object.entries(fields ?? {})) {
      if (f.type === "dense_vector" && f.dims) all.set(before + name, f.dims);
      walk(f.properties, `${before}${name}.`);
    }
  };
  for (const i of Object.values(JSON.parse(text) as Record<string, { mappings?: { properties?: Fields } }>)) walk(i.mappings?.properties, "");
  return all;
}

/** The models a field can be searched by meaning with. Undefined until they're read, which only happens when they're wanted. */
export function useModels(cluster: string, wanted: boolean, all: boolean) {
  const [ids, set] = useState<string[]>();
  useEffect(() => {
    if (!wanted || !all || ids) return;
    let here = true;
    readModels(cluster).then(
      (r) => here && set(r.filter((e) => /^(text|sparse)_embedding$/.test(e.task_type)).map((e) => e.inference_id)),
      () => here && set([E5.id]),
    );
    return () => void (here = false);
  }, [cluster, wanted, all, ids]);
  return all ? ids : [E5.id];
}

/** Who gets what's sent to it: a server of one's own is named by its address, whatever it speaks. */
export function sentTo(e: Endpoint) {
  const url = e.service_settings?.url;
  if (typeof url === "string")
    try {
      const { hostname } = new URL(url);
      if (!/(^|\.)(openai\.com|deepseek\.com|huggingface\.cloud)$/.test(hostname)) return hostname;
    } catch {
      // Not an address: its service is.
    }
  return rolls(e) ? "roll" : (PROVIDERS[e.service]?.name ?? e.service);
}

/** What a provider had against it, of the engine's sentence around it. */
export function refusedBy(name: string, said: string) {
  if (/is a private address/.test(said)) return `${name} is inside a private network, so roll can't get to it. It needs an address that's reachable from the internet.`;
  // Somebody's own server has an address to look at, a provider has not.
  if (/Failed to send request|[Cc]onnection refused|failed to lookup|timed out/.test(said)) return `${name} doesn't answer. ${/[.:]/.test(name) ? "Look whether its address is right and can be reached from the internet." : "Try again in a moment."}`;
  const address = /Invalid url \[(.*?)\]/.exec(said)?.[1];
  if (address !== undefined) return `"${address}" isn't an address. One begins with https://.`;
  const its = /Error message: \[(.*)\]\s*$/s.exec(said)?.[1];
  const what = /authentication error status code/.test(said) ? `${name} doesn't take this key.` : /rate limit status code/.test(said) ? `${name} takes no more questions for now.` : its && `${name} refused.`;
  return what ? `${what}${its ? ` It says: ${its}` : ""}` : said;
}

/** The branches made since a key was given: each has the model with the key it had then, and nothing changes it there. */
export const copiesOf = (branches: readonly BranchRef[], since: number) => branches.filter((b) => (b.parent_at ?? b.created_at) >= Math.floor(since / 1000)).map((b) => b.name);
/** What ends with a model: the answers of apps that ask one of these names. Without a day it was added on, a branch only may have it. */
export function goneSays(id: string, asked: readonly string[], branches: readonly string[], sure: boolean) {
  const names = asked.map((n) => `"${n}"`);
  const ends = names.length ? `Apps that ask ${names.length > 1 ? `${names.slice(0, -1).join(", ")} or ` : ""}${names.at(-1)} get no answer after this.` : "Nothing here uses it.";
  const kept = !branches.length ? "" : sure ? ` Branches made since keep a copy with the key: ${branches.join(", ")}.` : ` Branches made after it was added keep a copy with the key. There are these: ${branches.join(", ")}.`;
  return `Delete ${id}? ${ends}${kept}`;
}

const product = (a: readonly number[], b: readonly number[]) => a.reduce((sum, x, i) => sum + x * (b[i] ?? 0), 0);
type Said = { text_embedding?: { embedding: number[] }[]; sparse_embedding?: { embedding: Record<string, number> }[]; rerank?: { index: number; relevance_score: number }[] };
/** Texts by how well they go with what was asked, the best first. One that makes numbers was sent the question before them. */
export function near(does: string, said: Said): { at: number; score: number }[] {
  if (does === "rerank") return (said.rerank ?? []).map((r) => ({ at: r.index, score: r.relevance_score }));
  let scores: number[];
  if (does === "sparse_embedding") {
    const [asked = {}, ...texts] = (said.sparse_embedding ?? []).map((e) => e.embedding);
    scores = texts.map((t) => Object.entries(asked).reduce((sum, [word, w]) => sum + w * (t[word] ?? 0), 0));
  } else {
    const [asked = [], ...texts] = (said.text_embedding ?? []).map((e) => e.embedding);
    scores = texts.map((t) => product(asked, t) / (Math.sqrt(product(asked, asked) * product(t, t)) || 1));
  }
  return scores.map((score, at) => ({ at, score })).sort((a, b) => b.score - a.score);
}
