import { expect, it } from "vitest";
import type { ChangesetSummary, FileDiff } from "@/lib/code-api";
import type { App, Deploy, Pull } from "./data";
import { laneOf, landingsOf, mainIs, redFrom } from "./landings";
import { inTheWay } from "./revert";

const cs = (n: number, message: string, author: string, time: number, more?: Partial<ChangesetSummary>): ChangesetSummary => ({
  id: "cs_" + n,
  git_commit: String(n).repeat(40).slice(0, 40),
  generation: n,
  parents: ["cs_" + (n - 1)],
  author: { name: author, email: "", time },
  message,
  files_changed: 1,
  ...more,
});
const pull = (number: number, landed_as: string | null, ended_at: number, more?: Partial<Pull>) =>
  ({ id: "chg_" + number, number, title: "Pull " + number, author: "maya", landed_as, ended_at, base: "cs_0", land_method: "squash", github_pr: null, ...more }) as Pull;

it("a pull request that landed as several commits is one landing, and a push stands for itself", () => {
  const log = [cs(5, "second half", "maya", 100), cs(4, "first half", "maya", 90), cs(3, "typo", "jonas", 80), cs(2, "Squashed (#7)", "lee", 10)];
  const all = landingsOf(log, [pull(9, "cs_5", 500, { land_method: "rebase", base: "cs_3" }), pull(7, "cs_2", 60, { author: "lee" })]);
  expect(all.map((l) => [l.pull?.number, l.who, l.at, l.commits.length])).toEqual([
    [9, "maya", 500, 2],
    [undefined, "jonas", 80, 1],
    [7, "lee", 60, 1],
  ]);
});

it("a push by a roll person is theirs, whatever name git wrote", () => {
  expect(landingsOf([cs(3, "typo", "Maya M", 80, { author: { name: "Maya M", email: "", time: 80, handle: "maya" } })], []).map((l) => l.who)).toEqual(["maya"]);
});

it("a push written days ago still stands after what was there, and its time isn't told", () => {
  const all = landingsOf([cs(5, "Squashed (#9)", "maya", 100), cs(4, "typo", "jonas", 20), cs(3, "Squashed (#7)", "lee", 10)], [pull(9, "cs_5", 500), pull(7, "cs_3", 300)]);
  expect(all.map((l) => [l.at, l.exact])).toEqual([
    [500, true],
    [300, false],
    [300, true],
  ]);
  const broken = { id: "wi_1", number: 1, checks: ["test"], since: 900 };
  expect(redFrom([{ ...broken, at: "cs_5", traced: "cs_3" }], all)).toEqual({ at: 300, id: "cs_3" });
  expect(redFrom([{ ...broken, at: "cs_5" }], all)).toEqual({ at: 500, id: undefined });
});

it("a revert is in the way of what changed the same lines later, and of nothing else", () => {
  const file = (path: string, patch: string | null) => ({ path, old_path: null, change: "modified", patch }) as FileDiff;
  const landed = [file("a.ts", "@@ -10,3 +10,4 @@\n x\n-old\n+new\n+more\n y\n"), file("b.png", null)];
  expect(inTheWay(landed, [file("a.ts", "@@ -11,2 +11,2 @@\n new\n-more\n+less\n")])).toEqual(["a.ts"]);
  expect(inTheWay(landed, [file("a.ts", "@@ -30,2 +30,3 @@\n z\n+far away\n w\n"), file("c.ts", "@@ -1 +1 @@\n-a\n+b\n")])).toEqual([]);
  expect(inTheWay(landed, [file("b.png", null)])).toEqual(["b.png"]);
});

it("an app's runs end where the next one began, and a rollback isn't a landing's own deploy", () => {
  const landings = landingsOf([cs(5, "b", "maya", 100), cs(4, "a", "maya", 50)], []);
  const deploy = (id: string, n: number, at: number, more?: Partial<Deploy>): Deploy => ({ id, status: "inactive", revision: String(n).repeat(40).slice(0, 40), created_at: at * 1000, finished_at: at * 1000, trigger: "push", ...more });
  const app = { id: "svc_1", name: "web", env: "production", live: "d3" } as App;
  const lane = laneOf(app, [deploy("d4", 5, 140, { status: "failed" }), deploy("d3", 4, 130, { status: "active", trigger: "rollback" }), deploy("d2", 5, 102), deploy("d1", 4, 52)], landings);
  expect(lane.runs.map((r) => [r.id, r.from, r.to, r.landing?.title, r.straight])).toEqual([
    ["d3", 130, null, "a", false],
    ["d2", 102, 130, "b", true],
    ["d1", 52, 102, "a", true],
  ]);
  expect(lane.failed.map((f) => f.landing?.title)).toEqual(["b"]);
});

it("main is only called green when every check passed on what's there now", () => {
  expect(mainIs("cs_5", [], [])).toBeUndefined();
  expect(mainIs("cs_5", undefined, ["cs_5"])).toBeUndefined();
  expect(mainIs("cs_5", [], ["cs_5", "cs_4"])).toBeUndefined();
  expect(mainIs("cs_5", [], ["cs_5"])).toBe("green");
  expect(mainIs("cs_5", [{ id: "wi_1", number: 1, checks: ["test"], since: 0 }], ["cs_5"])).toBe("red");
});
