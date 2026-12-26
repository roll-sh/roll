import { renderHook, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { cardAsks } from "@/lib/first-asks";
import { askAhead } from "@/lib/roll-api";
import { useApp } from "./data";

let state = "deploying";
let feed: ReadableStreamDefaultController<Uint8Array>;
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it.each([
  ["while the page's code came", 2_000],
  ["right after", 0],
])("shows a deploy that ended %s, though the page starts with what was asked for before", async (_, ago) => {
  const id = `svc_${ago}`;
  state = "deploying";
  vi.stubGlobal("fetch", async (url: string) => {
    if (url.endsWith("/changes")) return new Response(new ReadableStream({ start: (c) => void (feed = c) }));
    if (url.endsWith(`/services/${id}`)) return json({ id, name: "shop", run: { type: "web" }, environments: [{ name: "production", state }] });
    if (url.endsWith("/environments/production")) return json({ name: "production", state, instances: [], domains: [] });
    if (/\/(deploys|activity\?all=1|alerts)$/.test(url)) return json([]);
    return json({}, 404);
  });
  askAhead(...cardAsks("service", id));
  await new Promise((go) => setTimeout(go));
  // Its feed tells a page only what comes after it opened.
  if (ago) state = "running";
  vi.setSystemTime(Date.now() + ago);
  const seen: (string | undefined)[] = [];
  renderHook(() => void seen.push(useApp(id, undefined, "prj_1").env.value?.state));
  await waitFor(() => expect(seen).toContain("deploying"));
  if (!ago) {
    state = "running";
    feed.enqueue(new TextEncoder().encode("event: changed\ndata: {}\n\n"));
  }
  await waitFor(() => expect(seen.at(-1)).toBe("running"));
});
