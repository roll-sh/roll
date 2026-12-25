import { afterEach, expect, it, vi } from "vitest";
import { defaultConfig, type Offer } from "@/lib/search-playground";
import { answer, differs, kept, saysOf, wayOf, type Kept, type Settings, type Told } from "./ask";

const offer: Offer = { text: ["name", "body"], semanticText: ["about"], denseVector: [] };
const about = { kind: "semantic" as const, field: "about" };
const settings = (mode: "keyword" | "semantic" | "hybrid" | "raw" = "keyword"): Settings => ({ model: "gpt", instructions: "Be brief", cfg: defaultConfig(mode, offer, [about]) });

afterEach(() => vi.unstubAllGlobals());
function server(hits: unknown[], stream: string[]) {
  const asked: string[] = [];
  vi.stubGlobal("fetch", async (_: string, init: RequestInit) => {
    const { path } = JSON.parse(String(init.body ?? "{}")) as { path?: string };
    asked.push(path ?? _);
    if (path?.includes("_inference")) {
      // It stays open after its last word, as some providers' do.
      const body = new ReadableStream({ start: (c) => (stream.forEach((s) => c.enqueue(new TextEncoder().encode(s))), init.signal!.addEventListener("abort", () => c.error(new DOMException("aborted", "AbortError")))) });
      return new Response(body, { headers: { "content-type": "text/event-stream" } });
    }
    return Response.json({ took: 1, hits: { hits } });
  });
  return asked;
}
const ask = async () => {
  const told: Told[] = [];
  const s = settings();
  await answer({ cluster: "c", index: "help", settings: s, says: saysOf(s.cfg, offer), before: [], question: "how long?", embed: async () => [], signal: new AbortController().signal }, (t) => told.push(t));
  return told;
};
const hit = { _index: "help", _id: "1", _score: 1, _source: { name: "Returns", body: "Within 30 days" } };
const says = (content: string) => `data: ${JSON.stringify({ choices: [{ delta: { content } }] })}\n\n`;

it("shows the documents before the answer, and ends with the model's last word", async () => {
  server([hit], [says("30 "), says("days [1]"), "data: [DONE]\n\n"]);
  const told = await ask();
  expect(told[0]).toMatchObject({ found: [{ n: 1, id: "1", title: "Returns" }], left: 0 });
  expect(told.slice(1)).toEqual([{ text: "30 " }, { text: "days [1]" }, { end: "stop", tokens: undefined }]);
});

it("asks no model when no document was found", async () => {
  const asked = server([], []);
  expect(await ask()).toEqual([{ end: "nothing" }]);
  expect(asked.some((p) => p.includes("_inference"))).toBe(false);
});

it("says what the provider says when it fails in the middle", async () => {
  server([hit], [says("30"), 'event: error\ndata: {"error":{"message":"quota used up"}}\n\n']);
  await expect(ask()).rejects.toThrow("quota used up");
});

it("saves how it was tried, and leaves limits alone that were set elsewhere", () => {
  const was: Kept = { name: "help", index: "help", inference_id: "old", instructions: "", max_tokens_per_day: 5000, context: { fields: ["name"], max_sources: 3 }, updated_at_millis: 1 };
  const body = kept("help", settings("keyword"), offer, ["url"], was);
  expect(body).toEqual({ index: "help", inference_id: "gpt", instructions: "Be brief", query_fields: ["name", "body"], max_tokens_per_day: 5000, context: { fields: ["name"], max_sources: 3 }, max_output_tokens: 1024 });
  expect(kept("help", settings("semantic"), offer, ["url", "price"])).toMatchObject({ query_fields: ["about"], context: { fields: ["name", "url"] } });
  // By both in every field is what's searched when no field is named.
  expect(kept("help", settings("hybrid"), offer, [])).not.toHaveProperty("query_fields");
  expect(differs(was, settings("hybrid"), offer)).toEqual(["the model", "the instructions"]);
  expect(differs(was, settings("raw"), offer)).toContain("how it searches");
  for (const mode of ["keyword", "semantic", "hybrid"] as const) expect(differs({ ...kept("help", settings(mode), offer, []), name: "x" } as Kept, { ...settings(), cfg: wayOf({ ...kept("help", settings(mode), offer, []), name: "x" } as Kept, settings().cfg, offer) }, offer), mode).toEqual([]);
});
