// Live's flows against a simulated cluster (arrival times, `search_after` on time and `_doc`, the
// view's `now-15m`, the ahead bound, counts): what a viewer of each stream sees, and what's marked.
// From #1821's second review.
import { expect, it } from "vitest";
import { addGap, gapsAt, hitKey, keepGaps, LIVE_BATCH, LIVE_ROWS, mergeTail, pollTail, type ShownGap, type TailGap, type TailHit } from "./search-tail";

type Doc = TailHit & { t: number; doc: number; at: number };
const TF = "@timestamp";
const view = { query: "", filters: [], range: { last: "15m" } };

function cluster() {
  const docs: Doc[] = [];
  let now = 0;
  let docNo = 0;
  let searches = 0;
  let counts = 0;
  const add = (id: string, t: number, at: number) => docs.push({ _index: "logs-a", _id: id, t, doc: docNo++, at, fields: { [TF]: [String(t)] }, sortText: "" });
  const visible = () => docs.filter((d) => d.at <= now);
  const matches = (text: string, d: Doc) => {
    const gte = /"gte":(\d+)/.exec(text);
    if (gte && d.t < Number(gte[1])) return false;
    const lte = /"lte":(\d+)/.exec(text);
    if (lte && d.t > Number(lte[1])) return false;
    const ahead = /"lte":"now\+(\d+)s"/.exec(text);
    if (ahead && d.t > now + Number(ahead[1]) * 1000) return false;
    if (d.t < now - 15 * 60_000) return false; // the view's now-15m
    return true;
  };
  const search = async (body: Record<string, unknown> | string) => {
    searches++;
    const text = typeof body === "string" ? body : JSON.stringify(body);
    let hs = visible().filter((d) => matches(text, d)).sort((a, b) => b.t - a.t || b.doc - a.doc);
    const after = /"search_after":\[(-?\d+),(-?\d+)\]/.exec(text);
    if (after) {
      const [at, ad] = [Number(after[1]), Number(after[2])];
      hs = hs.filter((d) => d.t < at || (d.t === at && d.doc < ad));
    }
    return hs.slice(0, LIVE_BATCH).map((d) => ({ ...d, sortText: `[${d.t},${d.doc}]` }));
  };
  const count = async (body: Record<string, unknown>) => {
    counts++;
    return visible().filter((d) => matches(JSON.stringify(body), d)).length;
  };
  return { docs, add, search, count, setNow: (n: number) => (now = n), stats: () => ({ searches, counts }) };
}

/** Live's loop as the hook runs it (no holds): polls at `polls`; what was ever shown, and the gaps. */
async function follow(c: ReturnType<typeof cluster>, polls: number[]) {
  let rows: Doc[] = [];
  let gaps: ShownGap[] = [];
  const ever = new Set<string>();
  const allGaps: TailGap[] = [];
  let dupRows = 0;
  let maxShown = 0;
  let id = 0;
  // Live starts with the range's newest page: lines already there and older than it are history.
  let start = -Infinity;
  for (const p of polls) {
    c.setNow(p);
    const r = await pollTail(view, TF, rows, false, c.search, c.count);
    rows = mergeTail(rows, r.hits as Doc[], TF, LIVE_ROWS).rows;
    if (p === polls[0]) start = rows.reduce((n, h) => Math.min(n, h.t), Infinity);
    if (new Set(rows.map(hitKey)).size !== rows.length) dupRows++;
    for (const h of rows) ever.add(hitKey(h));
    if (r.gap) allGaps.push(r.gap);
    gaps = keepGaps(r.gap ? addGap(gaps, r.gap, `g${++id}`) : gaps, rows, TF);
    maxShown = Math.max(maxShown, [...gapsAt(rows, gaps, TF).values()].reduce((n, v) => n + v.length, 0));
  }
  const inGap = (d: Doc) => allGaps.some((g) => d.t >= g.from && d.t <= g.to);
  const relevant = c.docs.filter((d) => d.at <= polls.at(-1)! && d.t > polls[0] - 15 * 60_000 && (d.t >= start || d.at > polls[0]));
  const lost = relevant.filter((d) => !ever.has(hitKey(d)) && !inGap(d));
  const gapReport = allGaps.map((g) => ({ ...g, reallyMissing: c.docs.filter((d) => d.t >= g.from && d.t <= g.to && d.at <= polls.at(-1)! && !ever.has(hitKey(d))).length }));
  return { ever, lost, gapReport, dupRows, maxShown, rows };
}

const polls = (n: number, first = 1_500) => Array.from({ length: n }, (_, i) => first + i * 1_500);

it("A: a steady 100 lines/s, up to 1 s late: every line shown, no gap row", async () => {
  const c = cluster();
  let id = 0;
  for (let t = 0; t < 61_000; t += 10) c.add(`a${id++}`, t, t + ((id * 7919) % 1000));
  const r = await follow(c, polls(40));
  expect({ lost: r.lost.length, gaps: r.gapReport.length, dupRows: r.dupRows }).toEqual({ lost: 0, gaps: 0, dupRows: 0 });
});

it("B: 2.5 lines/s, paused 10 min, resumed: one gap, counting only lines not shown", async () => {
  const c = cluster();
  let id = 0;
  for (let t = 0; t < 640_000; t += 400) c.add(`b${id++}`, t, t + 200);
  const r = await follow(c, [...polls(20), 630_000, 631_500, 633_000]);
  expect(r.lost).toHaveLength(0);
  expect(r.gapReport).toHaveLength(1);
  expect(r.gapReport[0].count).toBe(r.gapReport[0].reallyMissing);
  expect(r.dupRows).toBe(0);
});

it("C2: the same burst inside steady traffic: nothing lost, one gap row at most", async () => {
  const c = cluster();
  for (let t = 0; t < 20_000; t += 100) c.add(`s${t}`, t, t);
  for (let i = 0; i < 1000; i++) c.add(`c${i}`, 15_050, 15_100);
  const r = await follow(c, polls(10, 10_500));
  expect(r.lost).toHaveLength(0);
  expect(r.maxShown).toBeLessThanOrEqual(1);
});

it("D: 20 lines/s with every 5th line 5 s late: only lines later than the 10 s overlap are lost", async () => {
  const c = cluster();
  let id = 0;
  for (let t = 0; t < 61_000; t += 50) {
    const late = id % 5 === 0 ? 5_000 : id % 97 === 0 ? 15_000 : 100;
    c.add(`d${id++}`, t, t + late);
  }
  const r = await follow(c, polls(40));
  expect(r.lost.filter((d) => d.at - d.t !== 15_000)).toHaveLength(0);
  expect(r.gapReport).toHaveLength(0);
});

it("F: 3 lines a millisecond in a 1,500-line burst: nothing lost at the gap's edge", async () => {
  const c = cluster();
  let id = 0;
  for (let t = 0; t < 20_000; t += 33) c.add(`f${id++}`, t, t + 50);
  for (let t = 20_000; t < 20_500; t++) for (let k = 0; k < 3; k++) c.add(`b${id++}`, t, 20_600);
  const r = await follow(c, [10_000, 11_500, 13_000, 14_500, 16_000, 17_500, 19_000, 21_000]);
  expect(r.lost).toHaveLength(0);
  for (const g of r.gapReport) expect(g.count).toBe(g.reallyMissing);
});

it("S: one host 20 s fast doesn't hide the others' lines", async () => {
  const c = cluster();
  let id = 0;
  for (let t = 0; t < 61_000; t += 100) c.add(`ok${id++}`, t, t + 50);
  for (let t = 0; t < 61_000; t += 1000) c.add(`fast${id++}`, t + 20_000, t + 50);
  const r = await follow(c, polls(38));
  expect(r.lost.filter((d) => d._id.startsWith("ok"))).toHaveLength(0);
});
