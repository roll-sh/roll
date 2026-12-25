import { expect, test } from "vitest";
import { farOf, lookedAt, RUNNING, runningIn, stateOf, type Row } from "./copying";

const task = (description: string, created: number) => ({ description, status: { total: 100, created } });
const list = { nodes: { n: { tasks: { "n:1": task("reindex from [scheme=https host=es.acme.dev port=9243][logs] to [logs-2]", 40), "n:2": task("reindex from [products] to [products-2]", 5), "n:3": task("reindex from [algolia B1G2 (catch up)][shop] to [shop]", 1) } } } };

test("copies from elsewhere that run already are found, and those within the cluster aren't", () => {
  expect(runningIn(list).map((r) => [r.from, r.row.index, r.row.dest, r.row.task, r.row.at?.fraction])).toEqual([
    ["es.acme.dev", "logs", "logs-2", "n:1", 0.4],
    ["algolia B1G2", "shop", "shop", "n:3", 0.01],
  ]);
});

test("one question tells of all that run, and only one that's not among them is asked for", async () => {
  const asked: string[] = [];
  const rows: Row[] = [{ index: "logs", dest: "logs-2", task: "n:1" }, { index: "old", dest: "old", task: "n:9" }, { index: "gone", dest: "gone", task: "n:8" }, { index: "later", dest: "later", queued: true }];
  const at = await lookedAt(rows, async (path) => {
    asked.push(path);
    if (path === RUNNING) return { status: 200, body: JSON.stringify(list) };
    return path.endsWith("9") ? { status: 200, body: JSON.stringify({ completed: true, response: { total: 7, created: 7, failures: [] } }) } : { status: 404, body: "{}" };
  });
  expect(asked).toEqual([RUNNING, "/_tasks/n%3A9", "/_tasks/n%3A8"]);
  const now = rows.map((r) => ({ ...r, at: at.get(r.task ?? "") }));
  expect(now.map(stateOf)).toEqual(["running", "done", "lost", "waiting"]);
  expect([farOf(now), farOf(now.slice(0, 2))]).toEqual([undefined, 47 / 107]);
});
