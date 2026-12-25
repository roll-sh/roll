// Live's flows against a simulated cluster: arrival times (a line is searchable from `at`), the
// view's `now-15m`, the ahead bound, `must_not: ids`, per-shard `_doc` and `size: 0` counts. What a
// viewer of each stream sees, what's marked, and what each poll costs. From #1821's reviews.
import { expect, it } from "vitest";
import { addGap, gapsAt, hitKey, keepGaps, LIVE_BATCH, LIVE_ROWS, mergeTail, pollTail, recountGaps, type ShownGap, type TailGap, type TailHit } from "./search-tail";

type Doc = TailHit & { t: number; doc: number; at: number; shard: number };
const TF = "@timestamp";
const view = { query: "", filters: [], range: { last: "15m" } };

function cluster(shards = 1) {
  const docs: Doc[] = [];
  let now = 0;
  const next = Array(shards).fill(0);
  let searches = 0;
  let counts = 0;
  let bytes = 0;
  // Newest first, as the searches read them (sorted again only after an add).
  let sorted: Doc[] | null = null;
  const add = (id: string, t: number, at: number, shard = 0, index = "logs-a", routing?: string) => {
    docs.push({ _index: index, _id: id, _routing: routing, t, doc: next[shard]++, shard, at, fields: { [TF]: [String(t)] } });
    sorted = null;
  };
  /** The body's bounds, read once a request: numeric `gte`/`lte`, the ahead bound, the view's now-15m. */
  const bounds = (text: string) => {
    let lo = now - 15 * 60_000;
    let hi = Infinity;
    for (const m of text.matchAll(/"gte":(\d+)/g)) lo = Math.max(lo, Number(m[1]));
    for (const m of text.matchAll(/"lte":(\d+)/g)) hi = Math.min(hi, Number(m[1]));
    const ahead = /"lte":"now\+(\d+)s"/.exec(text);
    if (ahead) hi = Math.min(hi, now + Number(ahead[1]) * 1000);
    return (d: Doc) => d.at <= now && d.t >= lo && d.t <= hi;
  };
  const search = async (body: Record<string, unknown> | string) => {
    searches++;
    const text = typeof body === "string" ? body : JSON.stringify(body);
    bytes = Math.max(bytes, text.length);
    // `must_not`: per index and routing, its `_index`, `_routing` and `ids`. Without a routing it's every
    // document of those ids; an `ids` clause of its own matches every index.
    const out = new Set<string>([...text.matchAll(/\{"term":\{"_index":"([^"]+)"\}\},(?:\{"term":\{"_routing":"([^"]+)"\}\},)?\{"ids":\{"values":(\[[^\]]*\])\}\}/g)].flatMap((m) => (JSON.parse(m[3]) as string[]).map((id) => `${m[1]}/${m[2] ?? "*"}/${id}`)));
    const isOut = (d: Doc) => out.has(`${d._index}/*/${d._id}`) || out.has(`${d._index}/${d._routing}/${d._id}`);
    const anyIndex = new Set<string>([...text.matchAll(/"must_not":\[\{"ids":\{"values":(\[[^\]]*\])\}\}\]/g)].flatMap((m) => JSON.parse(m[1]) as string[]));
    const ok = bounds(text);
    sorted ??= [...docs].sort((a, b) => b.t - a.t || b.doc - a.doc || a.shard - b.shard);
    const hs: Doc[] = [];
    for (const d of sorted) if (ok(d) && !isOut(d) && !anyIndex.has(d._id) && hs.push(d) >= LIVE_BATCH) break;
    return hs;
  };
  const count = async (body: Record<string, unknown>) => {
    counts++;
    const ok = bounds(JSON.stringify(body));
    return docs.reduce((n, d) => (ok(d) ? n + 1 : n), 0);
  };
  return { docs, add, search, count, setNow: (n: number) => (now = n), stats: () => ({ searches, counts, maxBody: bytes }) };
}

async function follow(c: ReturnType<typeof cluster>, polls: number[], hooks: { beforePoll?: (p: number) => void } = {}) {
  let rows: Doc[] = [];
  let gaps: ShownGap[] = [];
  const ever = new Set<string>();
  const allGaps: TailGap[] = [];
  let id = 0;
  let start = Infinity;
  let maxShown = 0;
  let dupRows = 0;
  const cost: number[] = [];
  const oldestAt: [number, number][] = [];
  for (const p of polls) {
    c.setNow(p);
    hooks.beforePoll?.(p);
    const b = c.stats();
    const r = await pollTail(view, TF, rows, false, c.search, c.count);
    const m = mergeTail(rows, r.hits as Doc[], TF, LIVE_ROWS);
    rows = m.rows;
    if (p === polls[0]) start = rows.reduce((n, h) => Math.min(n, h.t), Infinity);
    if (new Set(rows.map(hitKey)).size !== rows.length) dupRows++;
    for (const h of rows) ever.add(hitKey(h));
    oldestAt.push([p, rows.length >= LIVE_ROWS ? rows.reduce((n, h) => Math.min(n, h.t), Infinity) : -Infinity]);
    if (r.gap) allGaps.push(r.gap);
    gaps = await recountGaps(keepGaps(r.gap ? addGap(gaps, r.gap, `g${++id}`) : gaps, rows, TF), rows, m.fresh, view, TF, c.count);
    maxShown = Math.max(maxShown, [...gapsAt(rows, gaps, TF).values()].reduce((n, v) => n + v.length, 0));
    const a = c.stats();
    cost.push(a.searches - b.searches + a.counts - b.counts);
  }
  const last = polls.at(-1)!;
  const inGap = (d: Doc) => allGaps.some((g) => d.t >= g.from && d.t <= g.to);
  const relevant = c.docs.filter((d) => d.at <= last && d.t <= last + 5000 && d.t > polls[0] - 15 * 60_000 && (d.t >= start || d.at > polls[0]));
  const lost = relevant.filter((d) => !ever.has(hitKey(d)) && !inGap(d));
  // Showable: newer than the oldest kept row at the first poll that could see it (older ones go with the cap).
  const showable = lost.filter((d) => {
    const q = oldestAt.find(([p]) => p >= d.at);
    return q !== undefined && d.t > q[1];
  });
  // Shown gaps at the end: claimed vs really missing.
  const shownGaps = gaps.map((g) => ({ claimed: g.count, missing: c.docs.filter((d) => d.t >= g.from && d.t <= g.to && d.at <= last && !ever.has(hitKey(d))).length }));
  const avg = (xs: number[]) => (xs.length ? +(xs.reduce((s, x) => s + x, 0) / xs.length).toFixed(1) : 0);
  return { rows, lost, showableLost: showable.length, gapsMade: allGaps.length, maxShown, shownGaps, dupRows, reqPerPoll: avg(cost.slice(2)), ...c.stats() };
}
const polls = (n: number, first = 1_500) => Array.from({ length: n }, (_, i) => first + i * 1_500);

it("A: a steady 100 lines/s, up to 1 s late: every line shown, no gap row, two searches a poll", async () => {
  const c = cluster();
  let id = 0;
  for (let t = 0; t < 61_000; t += 10) c.add(`a${id++}`, t, t + ((id * 7919) % 1000));
  const r = await follow(c, polls(40));
  expect({ lost: r.lost.length, gaps: r.gapsMade, dupRows: r.dupRows, reqPerPoll: r.reqPerPoll }).toEqual({ lost: 0, gaps: 0, dupRows: 0, reqPerPoll: 2 });
});

it("B: 2.5 lines/s, paused 10 min, resumed: one gap, counting only lines not shown", async () => {
  const c = cluster();
  let id = 0;
  for (let t = 0; t < 640_000; t += 400) c.add(`b${id++}`, t, t + 200);
  const r = await follow(c, [...polls(20), 630_000, 631_500, 633_000]);
  expect(r.lost).toHaveLength(0);
  expect(r.gapsMade).toBe(1);
  expect(r.shownGaps).toHaveLength(1);
  expect(r.shownGaps[0].claimed).toBe(r.shownGaps[0].missing);
});

it("C2: 1,000 lines of one millisecond inside steady traffic: nothing lost, one gap row at most, gone once read", async () => {
  const c = cluster();
  for (let t = 0; t < 20_000; t += 100) c.add(`s${t}`, t, t);
  for (let i = 0; i < 1000; i++) c.add(`c${i}`, 15_050, 15_100);
  const r = await follow(c, polls(10, 10_500));
  expect(r.lost).toHaveLength(0);
  expect(r.maxShown).toBeLessThanOrEqual(1);
  expect(r.shownGaps).toEqual([]);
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
  expect(r.gapsMade).toBe(0);
});

it("F: 3 lines a millisecond in a 1,500-line burst: nothing lost at the gap's edge, its count exact", async () => {
  const c = cluster();
  let id = 0;
  for (let t = 0; t < 20_000; t += 33) c.add(`f${id++}`, t, t + 50);
  for (let t = 20_000; t < 20_500; t++) for (let k = 0; k < 3; k++) c.add(`b${id++}`, t, 20_600);
  const r = await follow(c, [10_000, 11_500, 13_000, 14_500, 16_000, 17_500, 19_000, 21_000]);
  expect(r.lost).toHaveLength(0);
  for (const g of r.shownGaps) expect(g.claimed).toBe(g.missing);
});

it("S: one host 20 s fast doesn't hide the others' lines", async () => {
  const c = cluster();
  let id = 0;
  for (let t = 0; t < 61_000; t += 100) c.add(`ok${id++}`, t, t + 50);
  for (let t = 0; t < 61_000; t += 1000) c.add(`fast${id++}`, t + 20_000, t + 50);
  const r = await follow(c, polls(38));
  expect(r.lost.filter((d) => d._id.startsWith("ok"))).toHaveLength(0);
});

it("a drain's traffic, 4 instances × 50 lines/s batched each second: every line shown, no gap, at most 4 searches a poll", async () => {
  const c = cluster();
  let id = 0;
  for (let k = 0; k < 4; k++) {
    // Each instance's batch goes at its own linger edge and is seen at the next 1 s refresh.
    const phase = (k * 379) % 1000;
    for (let t = 0; t < 61_000; t += 20) {
      const tt = Math.floor(t + k);
      c.add(`i${k}-${id++}`, tt, Math.ceil((Math.ceil((tt - phase) / 1000) * 1000 + phase) / 1000) * 1000 + 1);
    }
  }
  const r = await follow(c, polls(40));
  expect({ showableLost: r.showableLost, gaps: r.gapsMade }).toEqual({ showableLost: 0, gaps: 0 });
  expect(r.reqPerPoll).toBeLessThanOrEqual(4);
  // 500 shown ids and up to 300 read in the poll: about 20 KB with real ids, well under the
  // node's 100 MB body limit and the 10,000 ids an index's `max_result_window` allows by default.
  expect(r.maxBody).toBeLessThan(20_000);
}, 20_000);

it("an id that repeats in another of the view's indices is another line: both show", async () => {
  const c = cluster();
  for (let i = 0; i < 200; i++) {
    c.add(String(i), 1_000 + i * 50, 1_000 + i * 50 + 100, 0, "orders-a");
    c.add(String(i), 1_000 + i * 50 + 25, 1_000 + i * 50 + 125, 0, "orders-b");
  }
  const r = await follow(c, polls(8));
  expect({ lost: r.lost.length, gaps: r.gapsMade }).toEqual({ lost: 0, gaps: 0 });
});

it("an id that repeats under another routing is another line: both show", async () => {
  const c = cluster();
  for (let i = 0; i < 200; i++) for (const [n, r] of ["north", "south"].entries()) c.add(String(i), 1_000 + i * 50 + n * 25, 1_000 + i * 50 + n * 2_000, n, "orders", r);
  const r = await follow(c, polls(10));
  // Told apart by hand: that's what's under test.
  const seen = new Set(r.rows.map((d) => `${d._id} ${d._routing}`));
  expect(c.docs.filter((d) => !seen.has(`${d._id} ${d._routing}`))).toEqual([]);
  expect({ gaps: r.gapsMade, dupRows: r.dupRows }).toEqual({ gaps: 0, dupRows: 0 });
});
