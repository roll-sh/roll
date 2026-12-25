import { esJson, esStream, type Method } from "@/lib/search-api";
import { buildPrompt, chatEvents, chatRequest, MAX_CONTEXT_TOKENS, MAX_OUTPUT_TOKENS, MAX_SOURCES, newBoundary, sourcesOf, sseReader, type ChatHit, type Message, type Source, type SourceFields, type Turn } from "@/lib/search-chat";
import { buildRequest, needsEmbedding, type Config, type Offer } from "@/lib/search-playground";
import { onlySearch, type Embed } from "./compare";

export type Settings = { model: string; instructions: string; cfg: Config };
/** Documents looked at for one question. The best of them that fit go to the model. */
export const LOOKS = 8;

const NAME = /(^|\.)(title|name|subject|headline)$/i;
const LINK = /^(url|link|href|permalink)$/i;
/** What stands for a document: what it's called, and what it says. */
export function saysOf(cfg: Config, offer: Offer): SourceFields {
  const words = cfg.mode === "raw" || !cfg.fields.length ? offer.text : cfg.fields;
  const title = words.find((f) => NAME.test(f)) ?? offer.text.find((f) => NAME.test(f)) ?? words[0] ?? null;
  return { title, text: [...words.filter((f) => f !== title), ...(cfg.semantic?.kind === "semantic" ? [cfg.semantic.field] : [])] };
}

export type Told =
  | { found: Source[]; /** Found, and didn't fit. */ left: number; prompt?: Message[] }
  | { text: string }
  | { end: string; tokens?: number };

/** One question: the documents that fit are found, and the model answers from them. It's told as it comes. */
export async function answer(p: { cluster: string; index: string; settings: Settings; says: SourceFields; before: Turn[]; question: string; embed: Embed; signal: AbortSignal }, tell: (t: Told) => void) {
  const { cfg, model, instructions } = p.settings;
  const id = needsEmbedding(cfg);
  const built = buildRequest(cfg, p.index, { query: p.question, size: LOOKS, vectors: id ? { [id]: await p.embed(id, p.question) } : {} });
  if (!built.ok) throw new Error(built.reason);
  onlySearch(built.request);
  const r = await esJson<{ hits?: { hits?: ChatHit[] } }>(p.cluster, built.request.method as Method, built.request.path, built.request.body);
  p.signal.throwIfAborted();
  const { sources, omitted } = sourcesOf(r.hits?.hits ?? [], p.says);
  // Without a document the model could only make something up.
  if (!sources.length) return tell({ end: "nothing" });
  const prompt = buildPrompt({ instructions, history: p.before, sources, question: p.question, boundary: newBoundary() });
  tell({ found: sources, left: omitted.length, prompt });

  await writes(p.cluster, model, prompt, p.signal, tell);
}

/** What a model writes, as it comes. */
export async function writes(cluster: string, model: string, prompt: Message[], signal: AbortSignal, tell: (t: { text: string } | { end: string; tokens?: number }) => void) {
  const over = new AbortController();
  const stop = () => over.abort();
  signal.addEventListener("abort", stop);
  let end: string | undefined;
  let tokens: number | undefined;
  let done = false;
  const read = sseReader();
  const take = (events: ReturnType<typeof read>) => {
    for (const e of events.flatMap(chatEvents)) {
      if (e.kind === "delta") tell({ text: e.text });
      else if (e.kind === "finish") end = e.reason;
      else if (e.kind === "usage") tokens = e.prompt + e.completion;
      else if (e.kind === "error") throw new Error(e.reason);
      else done = true;
    }
    // Nothing comes after it, also when the connection stays open.
    if (done) stop();
  };
  try {
    await esStream(cluster, chatRequest(model, prompt), (text) => !done && take(read(text)), over.signal);
    if (!done) take(read("", true));
  } catch (e) {
    if (!done) throw e;
  } finally {
    signal.removeEventListener("abort", stop);
    // Whatever went wrong, the model stops writing for nobody.
    stop();
  }
  signal.throwIfAborted();
  if (!done && !end) throw new Error("The answer broke off in the middle.");
  tell({ end: end ?? "stop", tokens });
}

/** Settings saved under a name, for apps to ask (`/_roll/chat`). */
export type Kept = { name: string; index?: string; search_application?: string; inference_id: string; instructions?: string; query_fields?: string[]; context?: Record<string, unknown>; max_tokens_per_day?: number | "unlimited"; updated_at_millis?: number; [more: string]: unknown };

/** The fields an app's question is looked for in, which also say how: a field that keeps meanings is searched by meaning. Left out where only this page can search like that. */
export function lookedIn({ mode, fields, semantic, fusion }: Config, offer: Offer): string[] | undefined {
  if (mode === "keyword") return fields;
  if (semantic?.kind !== "semantic" || mode === "raw") return;
  if (mode === "semantic") return [semantic.field];
  if (fusion !== "rrf") return;
  return offer.semanticText.includes(semantic.field) ? [semantic.field, ...fields] : undefined;
}

const every = (offer: Offer) => [...offer.semanticText, ...offer.text];
const same = (a: readonly string[], b: readonly string[]) => a.length === b.length && a.every((x) => b.includes(x));

/** What differs between what's saved and what's on screen. */
export function differs(was: Kept, now: Settings, offer: Offer) {
  const fields = lookedIn(now.cfg, offer);
  return [
    was.inference_id !== now.model && "the model",
    (was.instructions ?? "").trim() !== now.instructions.trim() && "the instructions",
    !(fields && same(was.query_fields?.length ? was.query_fields : every(offer), fields)) && "how it searches",
  ].filter((x) => x !== false);
}

/** What's saved. Limits somebody set elsewhere stay as they are. */
export function kept(index: string, now: Settings, offer: Offer, names: readonly string[], was?: Kept): Record<string, unknown> {
  const { name: _, updated_at_millis: __, query_fields: ___, ...rest } = was ?? {};
  const fields = lookedIn(now.cfg, offer)!;
  const { title } = saysOf(now.cfg, offer);
  return {
    context: { fields: [...(title ? [title] : []), ...names.filter((n) => LINK.test(n))], max_sources: MAX_SOURCES, max_context_tokens: MAX_CONTEXT_TOKENS },
    max_output_tokens: MAX_OUTPUT_TOKENS,
    ...rest,
    index,
    inference_id: now.model,
    instructions: now.instructions.trim(),
    ...(!same(fields, every(offer)) && { query_fields: fields }),
  };
}

/** The way that's saved, as this page's choices. */
export function wayOf(was: Kept, cfg: Config, offer: Offer): Config {
  const on = was.query_fields?.length ? was.query_fields : every(offer);
  const field = offer.semanticText.find((f) => on.includes(f));
  const fields = offer.text.filter((f) => on.includes(f));
  return { ...cfg, mode: field ? (fields.length ? "hybrid" : "semantic") : "keyword", fusion: "rrf", fields: fields.length ? fields : cfg.fields, semantic: field ? { kind: "semantic", field } : cfg.semantic };
}

/** What went into an ended answer that isn't in its text. */
export const ENDS: Record<string, string> = {
  nothing: "No document fits this question, so the model wasn't asked. Try other words, or another way of searching.",
  length: "It got too long, so the end is missing.",
  refusal: "The model wouldn't answer this.",
  content_filter: "The model's provider held the answer back.",
};
