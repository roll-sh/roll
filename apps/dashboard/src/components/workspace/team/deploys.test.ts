import { expect, it, vi } from "vitest";
import { appsApi, type AppEvent, type Service } from "@/lib/apps-api";
import { doorsOf, giveBack, haltOf, openOf, setterOf, stopOf, stopped, stopsOf, type One } from "./deploys";

const weekly = { windows: [{ from: "fri 17:00", to: "mon 09:00" }], timezone: "Europe/Berlin", reason: "No Friday deploys" };

it("adds a stop to an app's weekly times and takes only that away again", () => {
  const until = Date.now() + 3_600_000;
  const both = stopOf(weekly, until, "Release")!;
  expect(both).toEqual({ ...weekly, until });
  expect(openOf(both)).toEqual(weekly);
  expect(stopOf(weekly, undefined, "Release")).toBeUndefined();
  expect(stopOf(undefined, undefined, "Release")).toEqual({ reason: "Release" });
  expect([stopped({ freeze: weekly }), stopped({ freeze: both }), stopped({ freeze: {} }), stopped({ freeze: { until: 1 } })]).toEqual([false, true, true, false]);
});

it("names what goes live by itself, and nothing that waits for somebody", () => {
  const app = (name: string, env: object) => ({ id: name, name, code: true, waits: true, env: { branch: "main", ...env } }) as unknown as One;
  expect(doorsOf([app("api", { hook: true }), app("web", {}), app("shop", { approvals: 1 }), app("old", { frozen: {} }), app("docs", { branch: null })])).toEqual([
    ["A push to main", ["api", "web"]],
    ["A deploy link", ["api"]],
  ]);
});

it("names an app made after the stop, and who stopped the others", () => {
  const app = (id: string, born: number, freeze?: object) => ({ id, name: id, born, env: { freeze } }) as unknown as One;
  const log = [
    { service: "api", environment: "production", at: 300, data: { actor: "usr_2", changes: [{ key: "freeze.windows" }] } },
    { service: "api", environment: "production", at: 200, data: { actor: "usr_1", changes: [{ key: "freeze.reason" }] } },
    { service: "web", environment: "staging", at: 190, data: { actor: "usr_3", changes: [{ key: "freeze" }] } },
  ] as unknown as AppEvent[];
  const at = (id: string) => setterOf(log, id, "freeze");
  expect(at("api")).toEqual({ who: "usr_1", at: 200 });
  expect(at("web")).toBeUndefined();
  const { stops, late, open } = stopsOf([app("api", 1, { reason: "Launch" }), app("web", 1), app("docs", 250)], at);
  expect([stops.map((s) => s.map((a) => a.id)), late.map((a) => a.id), open.map((a) => a.id)]).toEqual([[["api"]], ["docs"], ["web"]]);
});

it("gives an app back what it had, and leaves what somebody changed since", async () => {
  const now: Record<string, object> = { api: { freeze: { reason: "Launch" } }, web: { freeze: { reason: "Not yet, says iris" } } };
  vi.spyOn(appsApi, "environment").mockImplementation(async (id) => now[id] as never);
  const put = vi.spyOn(appsApi, "putEnvironment").mockImplementation(async (id, _env, to) => (now[id] = to) as never);
  const app = (id: string) => ({ id, name: id, env: {} }) as unknown as One;
  const left = JSON.stringify({ freeze: { reason: "Launch" } });
  const { theirs, failed } = await giveBack([app("api"), app("web")].map((a) => ({ app: a, to: { freeze: null }, left })), () => {});
  expect([theirs.map((a) => a.id), failed, put.mock.calls]).toEqual([["web"], [], [["api", "production", { freeze: null }]]]);
});

it("says in the header which apps' deploys to Production are stopped, and when and why only where that's the same for all", () => {
  const app = (name: string, frozen?: object, env = "production") => ({ name, environments: [{ name: env, frozen }] }) as unknown as Service;
  const [until, now] = [2000, 1000];
  expect(haltOf([app("api"), app("web", { until: 900 }, "production"), app("docs", {}, "staging")], now)).toBeNull();
  expect(haltOf([app("api", { until, reason: "Release" }), app("web"), app("docs", undefined, "staging")], now)).toEqual({ says: "api's deploys stopped", until, why: "Release" });
  expect(haltOf([app("api", { until, reason: "Release" }), app("web", { reason: "Release" })], now)).toEqual({ says: "Deploys stopped", until: undefined, why: "Release" });
});
