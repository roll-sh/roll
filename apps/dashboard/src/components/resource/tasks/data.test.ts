import { beforeEach, expect, it, vi } from "vitest";
import { ApiError, call, callQuiet } from "@/lib/roll-api";
import { change, messageContents, read, unanswered, type Run } from "./data";
import { wentOf, whyOf } from "./words";

vi.mock("@/lib/roll-api", async (whole) => ({ ...(await whole<typeof import("@/lib/roll-api")>()), call: vi.fn(), callQuiet: vi.fn() }));
const answers = (body: unknown) => vi.mocked(callQuiet).mockResolvedValue(body);
// In braces: what a hook answers is called after the test.
beforeEach(() => {
  vi.mocked(callQuiet).mockReset();
});

const held = "card 4242";
const message = {
  id: "msg_1", target: { type: "http", url: `https://a.example.com/${held}/in?key=${held}`, method: "POST", headers: [["authorization", held]] }, lane: "x", state: "failed", due_at: 1, created_at: 1, updated_at: 1, attempts: 4, retries: 3,
  timeout_ms: 1, body_size: 9, last: { at: 1, status: 500, error: held, body: held, duration_ms: 3 }, reason: held, dedup_id: held, group: held, flows: [{ key: held, parallelism: 2 }], callback: `https://b.example.com/${held}`, body: held, attempts_log: [{ message_id: "msg_1", n: 1, at: 1, duration_ms: 3, status: 500, error: held, response: held, redirected_to: `https://c.example.com/${held}` }],
};
const event = { id: "evt_1", name: "order.paid", data: held, user: held, dedup_id: held, ts: 1, runs: ["run_1"] };
const run = {
  id: "run_1", function_id: "send", app_id: "api", status: "failed", events: [event], output: held, error: { message: held }, created_at: 1, invocations: 1, pending: [{ step_id: "wait", op: "wait_for_event", key: held }],
  steps: [{ run_id: "run_1", id: "a", op: "run", data: held, error: held, at: 1, attempts: 4 }], messages: [message],
};
const page = (item: unknown) => ({ items: [item], cursor: null });

it("keeps nothing of what runs, events, messages and schedules hold", async () => {
  const kept: unknown[] = [];
  const ask = async (body: unknown, work: () => Promise<unknown>) => {
    answers(body);
    kept.push(await work());
  };
  await ask(page(run), () => read.runs("", {}));
  await ask(run, () => read.run("", "run_1"));
  await ask(page(event), () => read.events("", {}));
  await ask(page(message), () => read.letters("", {}));
  await ask(page(message), () => read.dead(""));
  await ask(message, () => read.letter("", "msg_1"));
  await ask([{ id: "s", cron: "* * * * *", paused: false, target: { type: "publish", request: { url: `https://a.example.com/${held}`, headers: { a: held }, body: held } } }, { id: "t", cron: "* * * * *", paused: false, target: { type: "event", name: "x", data: held } }], () => read.schedules(""));
  await ask([{ id: "send", triggers: [], paused: false, url: `https://a.example.com/${held}` }], () => read.functions(""));
  expect(kept).toHaveLength(8);
  expect(JSON.stringify(kept)).not.toContain("4242");
});

it("opens a message on a server without `…/contents` too, and nothing else when it's refused", async () => {
  const path = "/v1/tasks/messages/msg_1";
  const older = async (asked: string) => {
    if (asked !== path) throw new ApiError("Not Found", 404);
    return { ...message, queue: "a/b", group: "a/b/42/7" };
  };
  vi.mocked(callQuiet).mockImplementation(older as never);
  expect(await messageContents(path)).toMatchObject({ url: message.target.url, headers: message.target.headers, body: held, reason: held, group: "42/7", attempts: [{ n: 1, error: held, response: held }] });
  vi.mocked(callQuiet).mockReset().mockRejectedValue(new ApiError("not allowed", 403));
  expect(await messageContents(path).catch((e: ApiError) => e.status)).toBe(403);
  expect(callQuiet).toHaveBeenCalledTimes(1);
});

it("a call a release cut didn't fail, and waits until it's sent again", async () => {
  const cut = { ...message, state: "active", last: undefined, attempts: 2, cut: [2], attempts_log: [{ message_id: "msg_1", n: 2, at: 1, duration_ms: 5000, error: "roll moved to another server", next_at: 9, cut: true }] };
  answers(cut);
  const waits = await read.letter("", "msg_1");
  expect([waits.cut, waits.log[0].failed, waits.log[0].cut]).toEqual([true, false, true]);
  // Canceled, it isn't sent again, but that call may go on: sending it by hand asks first.
  answers({ ...cut, state: "canceled" });
  const canceled = await read.letter("", "msg_1");
  expect([canceled.cut, canceled.still]).toEqual([false, 1]);
  answers({ ...cut, attempts: 3 });
  const next = await read.letter("", "msg_1");
  expect([next.cut, next.still]).toEqual([false, undefined]);
});

const runIs = (id: string, more: Partial<Run> = {}): Run => ({ id, fn: "send", app: "api", status: "failed", events: 1, at: 1, waits: [], tries: {}, calls: 1, ...more });

it("a failed run that another took the place of no longer needs anybody", () => {
  expect(unanswered([runIs("run_2"), runIs("run_1", { next: "run_3" })])).toEqual([{ fn: "send", runs: [runIs("run_2")] }]);
});

it("says how the runs that went on did", () => {
  const done = runIs("a", { status: "completed" });
  const again = runIs("b", { stopped: { at: "step", id: "tell-warehouse", tries: 4 } });
  const went = (ids: string[], ...ended: Run[]) => wentOf({ ids, ended: Object.fromEntries(ended.map((r) => [r.id, r])) });
  expect(went(["a", "b"], done)).toBe("1 done, 1 still going");
  expect(went(["a", "b"], done, again)).toBe("1 done, 1 failed again at tell-warehouse");
  expect(went(["b"], again)).toBe("Failed again at tell-warehouse");
  expect(went(["a"], done)).toBe("Went through");
});

it("reads who may open it again once it's protected, and says it when nothing answers", async () => {
  const server = { id: "tsk_1", name: "jobs", protected: false, path: "/t/tsk_1/v1/tasks" };
  const seen: string[] = [];
  const who = async () => void seen.push("who may");
  vi.mocked(call).mockImplementation(async () => (seen.push("saved"), { ...server, protected: true }));
  await change(server, { protected: true }, who);
  expect(seen).toEqual(["saved", "who may"]);
  vi.mocked(call).mockRejectedValue(new ApiError("the store didn't answer", 503));
  const failed = await change(server, { protected: false }, who).catch(whyOf);
  expect(failed).toBe("Its data couldn't be reached, try again in a moment.");
  expect(seen).toHaveLength(2);
});
