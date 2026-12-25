import { expect, it } from "vitest";
import type { AppEvent } from "@/lib/apps-api";
import type { WorkspaceEvent } from "@/lib/workspace-api";
import { newsOf, ofAudit, ofEvents } from "./did";
import { restOf, said } from "./said";
import { visited } from "./visit";

const audit = (seq: number, at: number, kind: string, actor: string, service = "svc_1") => ofAudit({ seq, at, kind, service, environment: "production", deployment: null, data: { actor } } as AppEvent);
const event = (seq: number, at: number, kind: string, data: object) => ({ seq, at, kind, data: { actor: "usr_2", ...data } }) as unknown as WorkspaceEvent;

it("what's new is what others changed since, a row a card, the newest first", () => {
  const news = newsOf([audit(1, 10, "audit.settings", "usr_2"), audit(2, 30, "audit.settings", "usr_2"), audit(3, 40, "audit.settings", "usr_1"), audit(4, 50, "audit.variables.revealed", "usr_2"), audit(5, 60, "audit.variables", "usr_3", "svc_2")], 20, "usr_1");
  expect(news.map(([card, all]) => [card, all.map((d) => d.id)])).toEqual([["service:svc_2", ["a5"]], ["service:svc_1", ["a2"]]]);
});

it("a card moved about on the canvas isn't something that happened, one that came from elsewhere is", () => {
  const at = 1_000_000;
  const all = ofEvents([event(1, at, "resource.placed", { kind: "redis", ref: "r1", added_at: at }), event(2, at + 40, "resource.placed", { kind: "redis", ref: "r1", added_at: at }), event(3, at, "resource.placed", { kind: "redis", ref: "r2", added_at: 5, moved: true }), event(4, at, "project.updated", { secrets_at: { x: 1, y: 2 } })]);
  expect(all.map((d) => d.id)).toEqual(["e1", "e3"]);
});

it("a reload goes on with the same visit, coming back later begins one, and the first has nothing new", () => {
  const first = visited(null, 1000);
  expect(first.since).toBeUndefined();
  expect(visited({ since: 5, last: 1000 }, 61_000)).toEqual({ since: 5, last: 61_000 });
  expect(visited({ since: 5, last: 1000, looked: 9 }, 10_000_000)).toEqual({ since: 1000, last: 10_000_000 });
});

it("a long entry keeps what its line leaves out: every setting and name, and what a setting was and became", () => {
  const did = (kind: string, data: object) => ofAudit({ seq: 1, at: 1, kind, service: "svc_1", environment: "production", deployment: null, data: { actor: "usr_2", ...data } } as unknown as AppEvent);
  const settings = did("audit.settings", { changes: [{ key: "headers", before: null, after: { "x-a": "1" } }, ...["memory_mb", "port", "cpu", "timeout_s"].map((key) => ({ key: `run.${key}`, before: 1, after: 2 })), { key: "run.command" }] });
  expect(said(settings, new Map()).line).toMatch(/and 2 more$/);
  const { more, rest } = restOf(settings);
  expect([more, rest.length]).toEqual([2, 3]);
  expect(rest[0]).toMatchObject({ from: "none", to: '{"x-a":"1"}' });
  expect(rest[1].name).toMatch(/ from 1 to 2$/);
  const names = Array.from({ length: 14 }, (_, i) => `NAME_${i}`);
  expect(restOf(did("audit.variables", { set: names, unset: ["OLD"] })).rest.map((r) => r.name)).toEqual(names.slice(8));
  expect(said(did("audit.link.added", { kind: "redis", ref: "rdb_1" }), new Map(), new Map([["redis:rdb_1", { name: "cache" }]])).line).toMatch(/: cache$/);
  expect(restOf(did("audit.settings", { changes: [{ key: "run.memory_mb", before: 512, after: 1024 }] }))).toEqual({ more: 0, rest: [] });
});
