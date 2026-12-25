import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { resourceKey, type ResourceView } from "@/lib/workspace-resources";
import { lookOf } from "../resource/nosql/look";
import { saysOf } from "./canvas/facts";
import { toAsk, useLooks, withLook } from "./looks";

vi.mock("@/lib/roll-api", async (whole) => ({ ...(await whole<typeof import("@/lib/roll-api")>()), callQuiet: vi.fn() }));

const view = (kind: string, ref: string, over: Partial<ResourceView> = {}) => ({ kind, ref, name: ref, sub: "", state: "online", stateLabel: "Running", meta: "", stats: [["queues", "2"]], facts: [], ...over }) as unknown as ResourceView;
const queue = (name: string, ready: number, consumers: number) => ({ name, type: "quorum", exclusive: false, arguments: {}, messages_ready: ready, consumers, rates: { publish: 1, deliver: 0 }, dead_letter_exchange: null, is_dlq: false });
const host = (ref: string, sleeping: boolean) => ({ ref, name: ref, sleeping, amqp_url: "", rates: { publish: 0, deliver: 0 } });
/** An hour of a hundred reads a second, with this many that failed in each of its minutes. */
const hour = (failed: number) => ({ range: "1h", step_s: 60, from: 0, to: 3600, awake: [], totals: {}, series: { reads: Array(60).fill(100), read_errors: Array(60).fill(failed) } }) as Parameters<typeof lookOf>[0];
const answers: Record<string, unknown> = {
  "/v1/queues/vhosts": [host("receipts", false), host("naps", true)],
  "/v1/queues/vhosts/receipts/queues": [queue("mail", 3, 2), queue("receipt.pdf", 500, 0)],
  "/v1/queues/vhosts/receipts/queues/receipt.pdf/rates?seconds=300": { points: Array.from({ length: 60 }, (_, i) => ({ t: i * 5, publish: 1, deliver: 0, ack: 0, ready: 500 })) },
  "/v1/streams/orders/groups": [],
  "/v1/code/repos/acme/shop": { full_name: "acme/shop", head: "cs_1", default_branch: "main" },
  "/v1/code/repos/acme/shop/work?label=broken-main&state=open,claimed,review&limit=20": [{ id: "wi_1", number: 1, title: "main is broken (test)", body: "", created_at: 1 }],
};

function Cards({ views }: { views: ResourceView[] }) {
  const looks = useLooks(toAsk(views), undefined);
  return views.map((v) => {
    const s = saysOf({ type: "placed", key: resourceKey(v), x: 0, y: 0, view: withLook(v, looks)! }, null)!;
    return <p key={s.key}>{[s.name, s.state, s.tone, s.why].filter(Boolean).join(", ")}</p>;
  });
}

it("says on a card what its page says, and in words when it can't say how it is", async () => {
  vi.mocked(callQuiet).mockImplementation(async (path) => {
    if (path in answers) return answers[path];
    if (path.includes("parcels")) throw new Error("the connection broke");
    throw new ApiError("no", 403);
  });
  const naps = view("queue", "naps");
  render(<Cards views={[view("queue", "receipts"), naps, view("stream", "orders"), view("stream", "parcels"), view("nosql", "carts"), view("repo", "acme/shop", { stateLabel: "main" }), view("redis", "cache")]} />);
  // Not green: their lists don't say whether anything is wrong. Redis' does.
  expect(screen.getByText("receipts, Running, idle")).toBeTruthy();
  expect(screen.getByText("cache, Running, ok")).toBeTruthy();
  expect(await screen.findByText("receipts, 1 queue stuck, bad, Nobody reads receipt.pdf")).toBeTruthy();
  expect(await screen.findByText("orders, Ready, ok")).toBeTruthy();
  expect(await screen.findByText("acme/shop, main is red, bad")).toBeTruthy();
  expect(await screen.findByText("parcels, Running, idle, roll couldn't check it")).toBeTruthy();
  // Whoever hasn't got the right to know isn't told that on every card.
  expect(await screen.findByText("carts, idle")).toBeTruthy();
  // It went to sleep since the list was read, and asking for its queues would wake it.
  expect(screen.getByText("naps, Running, idle")).toBeTruthy();
  expect(vi.mocked(callQuiet).mock.calls.some(([path]) => path.includes("naps"))).toBe(false);
});

it("asks for a few of a kind, however many there are, and says that nobody looked at the rest", () => {
  const all = Array.from({ length: 100 }, (_, i) => view("stream", `st_${i}`));
  const keys = toAsk(all).split("\n");
  expect(keys).toHaveLength(6);
  expect(all.filter((v) => withLook(v, new Map(keys.map((k) => [k, undefined])))!.look?.why)).toHaveLength(94);
});

it("calls a database broken for one failure of a hundred, not for a few of thousands", () => {
  expect(lookOf(hour(1))).toEqual({ says: "Running", tone: "good" });
  expect(lookOf(hour(300))).toEqual({ says: "Some reads fail", tone: "bad" });
});
