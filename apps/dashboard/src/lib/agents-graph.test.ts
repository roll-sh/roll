import { describe, expect, it } from "vitest";
import { absorbChildren, deriveGraph, foldQuiet, groupByStatus, keyOf, sharedProjectEdges, SHOWN_THREADS } from "./agents-graph";
import { rolling } from "./agents-rolling";
import { arrange, bounds, dropIndex, fitPlan, fitView, fitZoom, layoutCanvas, mergeOrder, moveTo, nextCard, NO_WRAPS, planWraps, roomFor, ROOTS, withOrder, workFirst, zoomAt, type Level, type Point, type Rect, type Room, type Size, type Wraps } from "./agents-layout";
import { applyDisplay, applyView, focusOn } from "./agents-views";
import { applyEvents, emptyData, follow, stranded } from "./agents-store";
import { inbox } from "./agents-inbox";
import { threadPill } from "@/components/agents/thread-status";
import { approval, ev, machine, node, project, run, terminal, thread } from "@/test/agents";
import { EMPTY_INBOX, type Thread } from "./agents-api";

function sample() {
  let d = follow(emptyData(), ["thr_1"]);
  d = applyEvents(d, [
    { type: "machine", cursor: 1, machine: machine() },
    { type: "machine", cursor: 2, machine: machine({ id: "mch_2", name: "build-box", online: false }) },
    ev("project", project(), 3),
    ev("project", project({ id: "prj_2", name: "web" }), 4, "mch_2"),
    ev("thread", thread({ status: "running", active_run: "run_1", created_at: 10 }), 5),
    ev("thread", thread({ id: "thr_2", title: "Fork", created_at: 20, lineage: { parent: "thr_1", relation: "fork", root: "thr_1", from_run: "run_1" } }), 6),
    ev("thread", thread({ id: "thr_3", title: "Docs", created_at: 30 }), 7),
    ev("thread", thread({ id: "thr_old", title: "Archived", archived_at: 5 }), 8),
    ev("run", run(), 9),
    ev("node", node({ type: "subagent", agent: "Explore", prompt: "find callers", child: null, result: null }, { id: "nod_s" }), 10),
    ev("node", node({ type: "subagent", agent: "Delegated", prompt: "x", child: "thr_2", result: null }, { id: "nod_d", ordinal: 2 }), 11),
    ev("request", approval(), 12),
    ev("terminal", terminal(), 13),
    ev("terminal", terminal({ id: "trm_login", project: null, title: "codex login" }), 14),
  ]);
  return d;
}

describe("agents graph", () => {
  it("hangs projects off machines, threads off projects, forks off their parent", () => {
    const g = deriveGraph(sample());
    expect(g.roots).toEqual(["m:mch_1", "m:mch_2"]); // by name: ada-mbp, build-box
    const kids = (k: string) => g.nodes.get(k)!.children;
    expect(kids("m:mch_1")).toEqual(["p:prj_1", "x:trm_login"]);
    expect(kids("p:prj_1")).toEqual(["t:thr_3", "t:thr_1", "x:trm_1"]);
    // The fork is a thread under thr_1; the delegated subagent node is drawn as that thread, not twice.
    expect(kids("t:thr_1")).toEqual(["t:thr_2", "s:nod_s", "r:req_1"]);
    expect(g.nodes.has("t:thr_old")).toBe(false);
    expect(g.edges.find((e) => e.to === "t:thr_2")).toMatchObject({ dashed: true, busy: false });
  });

  it("leaves a thread's terminals to its drawer and its requests to its conversation while that is open beside the canvas", () => {
    const d = applyEvents(sample(), [ev("terminal", terminal({ id: "trm_t", thread: "thr_1", title: "pnpm dev" }), 20)]);
    expect(deriveGraph(d).nodes.get("t:thr_1")!.children).toContain("x:trm_t");
    const docked = deriveGraph(d, { docked: "thr_1" });
    expect(docked.nodes.has("x:trm_t")).toBe(false);
    // Only that thread's: the project's and the machine's stay.
    expect(docked.nodes.has("x:trm_1") && docked.nodes.has("x:trm_login")).toBe(true);
    expect(deriveGraph(d, { docked: "thr_3" }).nodes.has("x:trm_t")).toBe(true);
    // Its requests are answered in the conversation: no second copy beside the card (it ran off the canvas, under the panel).
    expect(docked.nodes.has("r:req_1")).toBe(false);
    expect(deriveGraph(d, { docked: "thr_3" }).nodes.has("r:req_1")).toBe(true);
  });

  it("a login on the machine that finished cleanly leaves the canvas; a failed one stays", () => {
    const done = (code: number) => applyEvents(sample(), [ev("terminal", terminal({ id: "trm_login", project: null, title: "codex login", status: "exited", exit_code: code }), 20)]);
    expect(deriveGraph(done(0)).nodes.has("x:trm_login")).toBe(false);
    expect(deriveGraph(done(1)).nodes.has("x:trm_login")).toBe(true);
    // A project's terminal that exited stays (its output is what you look at).
    const d = applyEvents(sample(), [ev("terminal", terminal({ status: "exited", exit_code: 0 }), 20)]);
    expect(deriveGraph(d).nodes.has("x:trm_1")).toBe(true);
  });

  it("lets finished subagents go: a done subagent node and a delegated thread that's done leave the canvas", () => {
    const d = applyEvents(sample(), [
      ev("node", node({ type: "subagent", agent: "Explore", prompt: "find callers", child: null, result: "3 callers" }, { id: "nod_s", status: "completed" }), 30),
      ev("thread", thread({ id: "thr_d", title: "Delegated", created_at: 40, lineage: { parent: "thr_1", relation: "subagent", root: "thr_1", from_run: "run_1" } }), 31),
      ev("thread", thread({ id: "thr_w", title: "Delegated, working", status: "running", created_at: 41, lineage: { parent: "thr_1", relation: "subagent", root: "thr_1", from_run: "run_1" } }), 32),
    ]);
    const g = deriveGraph(d);
    expect(g.nodes.has("s:nod_s")).toBe(false);
    expect(g.nodes.has("t:thr_d")).toBe(false);
    expect(g.nodes.has("t:thr_w")).toBe(true);
    // A fork stays: it's the user's own thread.
    expect(g.nodes.has("t:thr_2")).toBe(true);
  });

  it("settled and snoozed threads leave the canvas; their active forks hang off the project", () => {
    const inbox = (over: Partial<Thread["inbox"]>) => ({ ...EMPTY_INBOX, ...over });
    const d = applyEvents(sample(), [
      ev("thread", thread({ id: "thr_3", title: "Docs", created_at: 30, inbox: inbox({ settle: { state: "settled", at: 40, by: "inactivity" } }) }), 30),
      ev("thread", thread({ id: "thr_s", title: "Later", created_at: 31, inbox: inbox({ snooze: { until: Date.now() + 60_000, at: 31 } }) }), 31),
      ev("thread", thread({ id: "thr_k", title: "Kept", created_at: 32, inbox: inbox({ settle: { state: "active", at: 40 } }) }), 32),
      ev("thread", thread({ id: "thr_f", title: "Fork of docs", created_at: 33, lineage: { parent: "thr_3", relation: "fork", root: "thr_3", from_run: null } }), 33),
    ]);
    const g = deriveGraph(d);
    expect(g.nodes.has("t:thr_3")).toBe(false);
    expect(g.nodes.has("t:thr_s")).toBe(false);
    expect(g.nodes.has("t:thr_k")).toBe(true);
    expect(g.nodes.get("t:thr_f")!.parent).toBe("p:prj_1");
  });

  it("moves an open thread's requests into the session and shows archived threads on request", () => {
    const g = deriveGraph(sample(), { expanded: new Set(["thr_1"]), showArchived: true });
    expect(g.nodes.has(keyOf.request("req_1"))).toBe(false);
    expect(g.nodes.has("t:thr_old")).toBe(true);
  });

  it("lists what's rolling", () => {
    const r = rolling(sample());
    expect(r.busy.map((t) => t.id)).toEqual(["thr_1"]);
    expect(r.requests.map((q) => q.id)).toEqual(["req_1"]);
  });

  /** A machine that goes away mid-run leaves its thread saying "running" until it's back: it isn't
   *  counted as working or waiting on you, and every place that says a thread's state says offline. */
  it("doesn't count a thread whose machine went offline mid-work", () => {
    const d = applyEvents(sample(), [{ type: "machine", cursor: 15, machine: machine({ online: false }) }]);
    expect(rolling(d)).toEqual({ busy: [], requests: [] });
    const t = d.threads.get("thr_1")!.value;
    expect(threadPill(t, [...d.requests.values()].map((r) => r.value), undefined, false, stranded(d, t.id))?.label).toBe("Offline · was working");
    expect(inbox(d, 100).flatMap((g) => g.active).find((r) => r.thread.id === "thr_1")?.status).toBe("offline");
  });
});

describe("agents layout", () => {
  // Machines lay out lanes (projects), projects items (threads); anything under a thread stacks in its cell.
  const level = (k: string): Level | null => (k.startsWith("m") ? "lanes" : k.startsWith("p") ? "items" : null);

  it("never overlaps; a thread's requests stay in its cell; a fold card is its project's last", () => {
    // Two machines with projects, threads of all sizes, requests, a pinned card and a terminal.
    const nodes = new Map<string, { children: string[] }>();
    const sizes = new Map<string, Size>();
    const add = (k: string, s: Size, kids: string[] = []) => {
      nodes.set(k, { children: kids });
      sizes.set(k, s);
    };
    add("m1", { w: 272, h: 120 }, ["p1", "p2", "x1"]);
    add("m2", { w: 272, h: 180 }, ["p3"]);
    add("m3", { w: 272, h: 90 });
    // p1 is busy: enough threads that they wrap into a grid, its fold card after them.
    const many = Array.from({ length: 9 }, (_, i) => `q${i}`);
    add("p1", { w: 272, h: 64 }, ["t1", "t2", "t3", ...many, "f1"]);
    for (const q of many) add(q, { w: 296, h: 152 });
    add("f1", { w: 296, h: 152 });
    add("p2", { w: 272, h: 110 }, []);
    add("p3", { w: 272, h: 64 }, ["t4"]);
    add("x1", { w: 620, h: 380 });
    add("t1", { w: 296, h: 152 }, ["pc1", "r1"]);
    add("t2", { w: 296, h: 152 });
    add("t3", { w: 296, h: 152 });
    add("t4", { w: 296, h: 152 }, ["r2"]);
    add("pc1", { w: 520, h: 600 });
    add("r1", { w: 296, h: 150 });
    add("r2", { w: 296, h: 210 });
    const sz = (k: string) => sizes.get(k)!;
    const orders = [{}, withOrder(withOrder({}, ROOTS, ["m2", "m1"]), "p1", ["q3", "t1"])];
    const wrapsAll: Wraps[] = [NO_WRAPS, { lines: 4, lanes: 0, roots: 0 }, { lines: 2, lanes: 1, roots: 1 }, { lines: 2, lanes: 0, roots: 0, flow: 1500 }];
    for (const direction of ["horizontal", "vertical"] as const)
      for (const wraps of wrapsAll)
        for (const order of orders) {
          const tree = arrange({ roots: ["m1", "m2", "m3"], nodes }, order);
          const at = `${direction} ${JSON.stringify(wraps)}`;
          const { positions: p } = layoutCanvas(tree, sz, { direction, level }, wraps);
          expect(p.size, at).toBe(nodes.size);
          const keys = [...p.keys()];
          for (const a of keys)
            for (const b of keys) {
              if (a >= b) continue;
              const [pa, pb, sa, sb] = [p.get(a)!, p.get(b)!, sz(a), sz(b)];
              const apart = pa.x + sa.w <= pb.x || pb.x + sb.w <= pa.x || pa.y + sa.h <= pb.y || pb.y + sb.h <= pa.y;
              expect(apart, `${at}: ${a} and ${b} overlap`).toBe(true);
            }
          // A thread's request and pinned card sit under it, in its cell (its column, before the next row).
          for (const [t, kid] of [["t1", "r1"], ["t1", "pc1"], ["t4", "r2"]]) {
            expect(p.get(kid)!.x, `${at}: ${kid} in ${t}'s cell`).toBe(p.get(t)!.x);
            expect(p.get(kid)!.y, `${at}: ${kid} under ${t}`).toBeGreaterThan(p.get(t)!.y + sz(t).h);
          }
          // Projects are past their machine the way the tree grows.
          for (const [m, kid] of [["m1", "p1"], ["m2", "p3"]])
            if (direction === "horizontal") expect(p.get(kid)!.x, at).toBeGreaterThan(p.get(m)!.x + sz(m).w);
            else expect(p.get(kid)!.y, at).toBeGreaterThan(p.get(m)!.y + sz(m).h);
          // The fold card is the last cell, in reading order.
          const members = tree.nodes.get("p1")!.children.filter((c) => c !== "f1");
          const last = Math.max(...members.map((t) => p.get(t)!.y));
          const f = p.get("f1")!;
          expect(f.y, at).toBeGreaterThanOrEqual(last);
          if (f.y === last) expect(f.x, at).toBeGreaterThan(Math.max(...members.filter((t) => p.get(t)!.y === last).map((t) => p.get(t)!.x)));
        }
  });

  it("plans for the screen at the zoom Fit uses: everything if it reads, else whole columns", () => {
    const tree = (threads: number[]) => {
      const nodes = new Map<string, { children: string[] }>([["m", { children: threads.map((_, p) => `p${p}`) }]]);
      threads.forEach((n, p) => {
        const kids = Array.from({ length: n }, (_, i) => `t${p}.${i}`);
        nodes.set(`p${p}`, { children: kids });
        for (const k of kids) nodes.set(k, { children: [] });
      });
      return { roots: ["m"], nodes };
    };
    const sz = (k: string) => (k.startsWith("t") ? { w: 296, h: 152 } : { w: 272, h: 120 });
    const room = (w: number, h: number): Room => roomFor(w, h);
    for (const direction of ["horizontal", "vertical"] as const) {
      const shape = { direction, level };
      // A wide screen, a project with 7 threads among smaller ones: wrapped, it reads whole (a column it was 1 : 3).
      const small = tree([2, 2, 2, 7]);
      const wide = room(1980, 860);
      const box = bounds(layoutCanvas(small, sz, shape, planWraps(small, sz, shape, wide)).positions, sz)!;
      expect(fitZoom(box, wide), direction).toBeGreaterThanOrEqual(wide.stretch!);
      // Far too much for any screen: as wide as the screen takes at Fit's zoom, clear of the minimap, never cut off at the right.
      const big = tree([90, 80, 70]);
      for (const r of [wide, room(1440, 780), room(1800, 1900)]) {
        const p = layoutCanvas(big, sz, shape, planWraps(big, sz, shape, r)).positions;
        const b = bounds(p, sz)!;
        const { k } = fitPlan(p, sz, r);
        expect(k, `${direction} ${r.w}`).toBeGreaterThanOrEqual(0.5);
        expect(b.w * k, `${direction} ${r.w}`).toBeLessThanOrEqual(r.w - 48);
        // …and it uses that width: another column wouldn't fit.
        expect((b.w + 324) * k, `${direction} ${r.w}`).toBeGreaterThan(r.w - r.pad * 2 - (direction === "vertical" ? 3 * 324 * k : 0));
      }
    }
    // Lays out many trees: about 1.5 s alone, past the 5 s default when the suite runs on a busy machine.
  }, 20_000);

  it("uses the screen: empty projects share rows after the work, small ones sit side by side, idle machines fill the room under a busy one, and no line runs through a card", () => {
    const nodes = new Map<string, { children: string[] }>();
    const sizes = new Map<string, Size>();
    const add = (k: string, h: number, kids: string[] = [], w = 272) => (nodes.set(k, { children: kids }), sizes.set(k, { w, h }));
    const sz = (k: string) => sizes.get(k)!;
    const place = (roots: string[], cards: string[], w: number, h: number, shared: { from: string; to: string }[] = []) => {
      const shape = { direction: "horizontal" as const, level, shared, access: { cards, near: () => ["m1"], under: w < 640 } };
      const tree = workFirst({ roots, nodes }, level);
      const { positions: p, routes } = layoutCanvas(tree, sz, shape, planWraps(tree, sz, shape, roomFor(w, h)));
      const at = [...p].map(([k, q]) => ({ k, ...q, ...sz(k) }));
      for (const a of at) for (const b of at) if (a.k < b.k) expect(a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y, `${w}: ${a.k} and ${b.k} overlap`).toBe(true);
      for (const [edge, pts] of routes)
        pts.slice(1).forEach((q, i) => {
          const o = pts[i];
          const hit = at.find((c) => Math.max(o.x, q.x) > c.x + 1 && Math.min(o.x, q.x) < c.x + c.w - 1 && Math.max(o.y, q.y) > c.y + 1 && Math.min(o.y, q.y) < c.y + c.h - 1);
          expect(hit?.k, `${w}: the line ${edge}`).toBeUndefined();
        });
      return { p, routes, tree, all: fitPlan(p, sz, roomFor(w, h)).all };
    };
    // Two machines with work, three idle, four empty projects (first by name), four access cards.
    add("m1", 150, ["pa", "pb", "pc", "p1", "p2"]);
    add("m2", 244, ["p3", "pd"]);
    for (const [k, h] of [["m3", 258], ["m4", 193], ["m5", 271]] as const) add(k, h);
    for (const k of ["pa", "pb", "pc", "pd"]) add(k, 56);
    for (const k of ["p1", "p2", "p3"]) add(k, 180, [`t${k}a`, `t${k}b`]), add(`t${k}a`, 128, [], 296), add(`t${k}b`, 128, [], 296);
    for (const [k, h] of [["a:gateway", 300], ["a:pool", 280], ["a:e:1", 110], ["a:e:2", 110]] as const) add(k, h, [], 240);
    const cards = ["a:gateway", "a:pool", "a:e:1", "a:e:2"];
    const roots = ["m1", "m2", "m3", "m4", "m5"];
    const { p, tree, all } = place(roots, cards, 1450, 880);
    // All of it on one screen (it was two), the access cards level with the first machine.
    expect(all).toBe(true);
    expect(p.get("a:gateway")!.y).toBe(p.get("m1")!.y);
    // The work first, then the empty projects in one row.
    expect(tree.nodes.get("m1")!.children).toEqual(["p1", "p2", "pa", "pb", "pc"]);
    expect(new Set(["pa", "pb", "pc"].map((k) => p.get(k)!.y)).size).toBe(1);
    expect(p.get("pa")!.y).toBeGreaterThan(p.get("p2")!.y);
    // An idle machine sits under the first, beside its projects.
    expect(["m3", "m4", "m5"].some((k) => p.get(k)!.y < p.get("m2")!.y)).toBe(true);
    // Beside a panel, and shared between machines: the same rules hold.
    place(roots, cards, 760, 800);
    const linked = place(roots, cards, 1450, 880, [{ from: "m2", to: "pc" }, { from: "m2", to: "p2" }]);
    expect(linked.routes.has("m2>pc") && linked.routes.has("m2>p2")).toBe(true);
    // A phone: the machines first, the access cards after everything.
    const phone = place(roots, cards, 390, 640).p;
    expect(Math.min(...cards.map((k) => phone.get(k)!.y))).toBeGreaterThan(Math.max(...roots.map((k) => phone.get(k)!.y)));
    // Many projects of one thread: more than one to a row.
    const many = Array.from({ length: 8 }, (_, i) => `pm${i}`);
    add("m6", 150, many);
    for (const k of many) add(k, 150, [`t${k}`]), add(`t${k}`, 128, [], 296);
    const small = place(["m6"], [], 1700, 900);
    expect(small.all).toBe(true);
    expect(new Set(many.map((k) => small.p.get(k)!.y)).size).toBeLessThan(many.length);
  });

  it("wraps many machines into columns beside the access cards, so they read on one screen instead of one tall column", () => {
    const nodes = new Map<string, { children: string[] }>();
    const sizes = new Map<string, Size>();
    const add = (k: string, w: number, h: number, kids: string[] = []) => (nodes.set(k, { children: kids }), sizes.set(k, { w, h }));
    const sz = (k: string) => sizes.get(k)!;
    // One machine with work, 24 sandboxes with nothing on them, every third with a folded terminal; the last one's is open.
    add("m0", 272, 150, ["p0"]);
    add("p0", 272, 180, ["t0", "t1"]);
    for (const t of ["t0", "t1"]) add(t, 296, 128);
    const idle = Array.from({ length: 24 }, (_, i) => `s${i}`);
    idle.forEach((k, i) => {
      add(k, 272, 118, i % 3 ? [] : [`x${i}`]);
      if (i % 3 === 0) add(`x${i}`, i === 21 ? 620 : 272, i === 21 ? 380 : 56);
    });
    add("a:gateway", 240, 300);
    const roots = ["m0", ...idle];
    const lv = (k: string): Level | null => (k === "m0" ? "lanes" : k === "p0" ? "items" : null);
    const tile = (k: string) => k.startsWith("s");
    for (const direction of ["horizontal", "vertical"] as const)
      for (const [w, h] of [[1184, 704], [1728, 832], [760, 800], [390, 640]]) {
        const shape = { direction, level: lv, fleet: true, tile, access: { cards: ["a:gateway"], near: () => idle, under: w < 640 } };
        const room = roomFor(w, h);
        const { positions: p, frames } = layoutCanvas({ roots, nodes }, sz, shape, planWraps({ roots, nodes }, sz, shape, room));
        // A machine's terminal sits close under it, and its frame holds both.
        expect([p.get("x3")!.x - p.get("s3")!.x, p.get("x3")!.y - p.get("s3")!.y]).toEqual([0, 124]);
        expect([frames.get("s3"), frames.get("s1")]).toEqual([{ w: 272, h: 180 }, undefined]);
        const at = [...p].map(([k, q]) => ({ k, ...q, ...sz(k) }));
        expect(at).toHaveLength(nodes.size);
        for (const a of at) for (const b of at) if (a.k < b.k) expect(a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y, `${direction} ${w}: ${a.k} and ${b.k} overlap`).toBe(true);
        if (w < 640) continue;
        const { k } = fitPlan(p, sz, room);
        const box = bounds(p, sz)!;
        expect(box.w * k, `${direction} ${w}: cut at the right`).toBeLessThanOrEqual(w);
        if (w > 1000) expect(new Set(idle.map((s) => p.get(s)!.x)).size, `${direction} ${w}: columns`).toBeGreaterThanOrEqual(4);
        if (w > 1700) expect(fitPlan(p, sz, room).all, `${direction}: all of it on one screen`).toBe(true);
      }
  }, 20_000);

  it("moves between cards with the arrows along the tree, either way it grows", () => {
    // m → p1 (t1 → r1, t2), p2 (t3)
    const t = {
      roots: ["m"],
      nodes: new Map([
        ["m", { children: ["p1", "p2"] }],
        ["p1", { children: ["t1", "t2"] }],
        ["p2", { children: ["t3"] }],
        ["t1", { children: ["r1"] }],
        ["t2", { children: [] }],
        ["t3", { children: [] }],
        ["r1", { children: [] }],
      ]),
    };
    const sz = (k: string) => (k.startsWith("r") ? { w: 296, h: 150 } : k.startsWith("t") ? { w: 296, h: 152 } : { w: 272, h: 64 });
    const rectsOf = (p: Map<string, Point>) => new Map<string, Rect>([...p].map(([k, q]) => [k, { ...q, ...sz(k) }]));
    // Left to right: ← parent, → its threads, ↑ / ↓ down a project's column (a thread, its request, the next thread).
    const h = rectsOf(layoutCanvas(t, sz, { direction: "horizontal", level }).positions);
    expect(nextCard(h, "t1", "left")).toBe("p1");
    expect(nextCard(h, "p1", "right")).toBe("t1");
    expect(nextCard(h, "t1", "down")).toBe("r1");
    expect(nextCard(h, "r1", "down")).toBe("t2");
    expect(nextCard(h, "t2", "down")).toBe("t3");
    expect(nextCard(h, "t3", "up")).toBe("t2");
    expect(nextCard(h, "p1", "left")).toBe("m");
    expect(nextCard(h, "m", "left")).toBeNull();
    // The board: ↑ / ↓ walk a project's column, ← / → go to the next column.
    const v = rectsOf(layoutCanvas(t, sz, { direction: "vertical", level }).positions);
    expect(nextCard(v, "m", "down")).toBe("p1");
    expect(nextCard(v, "p1", "down")).toBe("t1");
    expect(nextCard(v, "t1", "down")).toBe("r1");
    expect(nextCard(v, "r1", "down")).toBe("t2");
    expect(nextCard(v, "t2", "up")).toBe("r1");
    expect(nextCard(v, "p1", "right")).toBe("p2");
    expect(nextCard(v, "t1", "right")).toBe("t3");
    expect(nextCard(v, "p1", "up")).toBe("m");
    expect(nextCard(v, "gone", "up")).toBeNull();
  });

  it("keeps the user's order among siblings; new work keeps its default place", () => {
    // The user put c above a; b and the new n were never moved.
    expect(mergeOrder(["n", "a", "b", "c"], ["c", "b", "a"])).toEqual(["n", "c", "b", "a"]);
    expect(mergeOrder(["a", "b"], ["gone", "b", "a"])).toEqual(["b", "a"]);
    expect(mergeOrder(["a", "b"], undefined)).toEqual(["a", "b"]);
    const tree = {
      roots: ["ma", "mb"],
      nodes: new Map([
        ["ma", { children: ["pa"] }],
        ["pa", { children: ["a1", "a2"] }],
        ["a1", { children: [] }],
        ["a2", { children: [] }],
        ["mb", { children: ["pb"] }],
        ["pb", { children: [] }],
      ]),
    };
    const t = arrange(tree, withOrder(withOrder({}, ROOTS, ["mb", "ma"]), "pa", ["a2", "a1"]));
    expect(t.roots).toEqual(["mb", "ma"]);
    const p = layoutCanvas(t, () => ({ w: 100, h: 40 }), { direction: "horizontal", level: (k) => (k.startsWith("m") ? "lanes" : k.startsWith("p") ? "items" : null) }).positions;
    expect(p.get("mb")!.y).toBeLessThan(p.get("ma")!.y);
    expect(p.get("a2")!.y).toBeLessThan(p.get("a1")!.y);
  });

  it("drops a dragged card after the siblings it passed", () => {
    const rects = new Map(["a", "b", "c"].map((k, i) => [k, { x: 0, y: i * 80, w: 100, h: 40 }]));
    const at = (y: number) => moveTo(["a", "b", "c"], "a", dropIndex(["a", "b", "c"], "a", { x: 50, y }, rects, false));
    expect(at(30)).toEqual(["a", "b", "c"]);
    expect(at(120)).toEqual(["b", "a", "c"]);
    expect(at(400)).toEqual(["b", "c", "a"]);
  });

  it("fits and zooms about a point", () => {
    const r = bounds(new Map([["a", { x: 0, y: 0 }], ["b", { x: 900, y: 500 }]]), () => ({ w: 100, h: 100 }))!;
    expect(r).toEqual({ x: 0, y: 0, w: 1000, h: 600 });
    const v = fitView(r, 1100, 700, 50);
    expect(v.k).toBe(1);
    expect(v).toEqual({ k: 1, x: 50, y: 50 });
    // Never below the floor: too big for it, framed from the top left.
    expect(fitView({ x: 0, y: 0, w: 4000, h: 3000 }, 1100, 700, 50, 1, 0.75)).toEqual({ k: 0.75, x: 50, y: 50 });
    const z = zoomAt(v, 2, 550, 350);
    // The world point under the cursor stays put.
    expect((550 - z.x) / z.k).toBeCloseTo((550 - v.x) / v.k);
    expect((350 - z.y) / z.k).toBeCloseTo((350 - v.y) / v.k);
  });
});

describe("projects without threads", () => {
  // ada-mbp: roll (a thread), docs (nothing), cli (a terminal); build-box: web (nothing).
  function world() {
    return applyEvents(emptyData(), [
      { type: "machine", cursor: 1, machine: machine() },
      { type: "machine", cursor: 2, machine: machine({ id: "mch_2", name: "build-box" }) },
      ev("project", project(), 3),
      ev("project", project({ id: "prj_docs", name: "docs" }), 4),
      ev("project", project({ id: "prj_cli", name: "cli" }), 5),
      ev("project", project({ id: "prj_2", name: "web" }), 6, "mch_2"),
      ev("thread", thread(), 7),
      ev("terminal", terminal({ id: "trm_cli", project: "prj_cli", thread: null }), 8),
    ]);
  }

  it("gives even empty projects their own edges unless hidden, and respects pins and focus", () => {
    const g = deriveGraph(world());
    const opts = { idle: () => false };
    const all = applyDisplay(g, { group: "machine" }, opts);
    expect(all.nodes.get("m:mch_1")!.children).toEqual(["p:prj_cli", "p:prj_docs", "p:prj_1"]);
    expect(all.edges).toContainEqual(expect.objectContaining({ from: "m:mch_2", to: "p:prj_2" }));
    const hidden = applyDisplay(g, { group: "machine", hide: ["emptyProjects"] }, opts);
    expect(hidden.nodes.has("p:prj_docs")).toBe(false);
    expect(hidden.nodes.get("m:mch_2")!.children).toEqual([]);
    expect(hidden.nodes.has("p:prj_cli")).toBe(true); // terminal
    const kept = applyDisplay(g, { group: "machine", hide: ["emptyProjects"], keep: ["prj_docs"] }, { ...opts, keepProject: (p) => p === "prj_2" });
    expect(kept.nodes.has("p:prj_docs")).toBe(true);
    expect([...focusOn(kept, "p:prj_2").nodes.keys()]).toEqual(["m:mch_2", "p:prj_2"]);
  });

  it("draws one shared project with a line from each machine, also when focused", () => {
    const data = applyEvents(world(), [
      ev("thread", thread({ id: "thr_a" }), 9, "mch_2"),
      ev("thread", thread({ id: "thr_b" }), 10, "mch_2"),
    ]);
    const graph = deriveGraph(data);
    const filtered = applyView(graph, data, { filter: { projects: ["prj_1"] }, pins: [] }, 0);
    for (const g of [graph, focusOn(filtered, "p:prj_1")]) {
      const shown = absorbChildren(g).graph;
      const edges = shown.edges.filter((e) => e.to === "p:prj_1");
      expect(edges.map((e) => e.from).sort()).toEqual(["m:mch_1", "m:mch_2"]);
      const size = () => ({ w: 272, h: 120 });
      const level = (k: string): Level | null => k.startsWith("m:") ? "lanes" : k.startsWith("p:") ? "items" : null;
      const shape = { direction: "horizontal" as const, level, shared: sharedProjectEdges(shown) };
      const { positions, routes } = layoutCanvas(shown, size, shape, planWraps(shown, size, shape, roomFor(1400, 900)));
      expect(positions.size).toBe(shown.nodes.size);
      for (const { from, to } of edges) {
        expect(positions.get(to)!.x).toBeGreaterThan(positions.get(from)!.x + size().w);
        expect(routes.has(`${from}>${to}`)).toBe(true);
      }
    }
  });
});

describe("a busy project", () => {
  // One project with 20 threads: one running, one waiting on you, one failed, the rest idle
  // (thr_9 the most recently active of those, thr_19 the least).
  function busy() {
    let d = emptyData();
    const events = [{ type: "machine" as const, cursor: 1, machine: machine() }, ev("project", project(), 2)];
    for (let i = 0; i < 20; i++) {
      const status = i === 0 ? "running" : i === 1 ? "waiting" : i === 2 ? "error" : "idle";
      events.push(ev("thread", thread({ id: `thr_${i}`, title: `T${i}`, status, pending_requests: i === 1 ? 1 : 0, created_at: 100 - i }), 3 + i));
    }
    d = applyEvents(d, events);
    return d;
  }
  const keep = (d: ReturnType<typeof busy>, also: string[] = []) => (id: string) => {
    const t = d.threads.get(id)!.value;
    return t.status !== "idle" || also.includes(id);
  };

  it("shows what matters and the most recent, folds the rest into one card last; inside it groups by status", () => {
    const d = busy();
    const g = deriveGraph(d);
    const activity = (id: string) => d.threads.get(id)!.value.created_at;
    const shown = (n: { kind: string }) => (n.kind === "project" ? SHOWN_THREADS : null);
    const { graph, folded } = foldQuiet(g, { shown, keep: keep(d), activity });
    const kids = graph.nodes.get("p:prj_1")!.children;
    // Running, waiting, failed always; the newest idle ones fill up to SHOWN_THREADS; the fold card last.
    expect(kids).toEqual(["t:thr_0", "t:thr_1", "t:thr_2", "t:thr_3", "f:p:prj_1"]);
    expect(folded.get("p:prj_1")).toEqual({ threads: Array.from({ length: 16 }, (_, i) => `thr_${i + 4}`), expanded: false });
    expect(graph.nodes.has("t:thr_10")).toBe(false);
    expect(graph.edges.some((e) => e.to === "t:thr_10")).toBe(false);
    expect(graph.edges.some((e) => e.from === "p:prj_1" && e.to === "f:p:prj_1")).toBe(true);
    // The open conversation's card (or one asked for) always shows, wherever it was.
    const open = foldQuiet(g, { shown, keep: keep(d, ["thr_17"]), activity });
    expect(open.graph.nodes.has("t:thr_17")).toBe(true);
    expect(open.folded.get("p:prj_1")!.threads).not.toContain("thr_17");
    // Expanded: everything shows, and the fold card stays last to fold them back.
    const all = foldQuiet(g, { shown, keep: keep(d), activity, expanded: new Set(["p:prj_1"]) });
    expect(all.graph.nodes.get("p:prj_1")!.children).toHaveLength(21);
    expect(all.graph.nodes.get("p:prj_1")!.children.at(-1)).toBe("f:p:prj_1");
    // A project with a few threads never folds.
    expect(foldQuiet(g, { shown: () => 30, keep: keep(d), activity }).graph).toBe(g);

    // Its space: a header per status that has threads, in order; long quiet groups fold there.
    const status = (id: string) => (id === "thr_0" ? "running" : id === "thr_1" ? "needs" : id === "thr_2" ? "failed" : "quiet");
    const space = groupByStatus(g, "p:prj_1", status);
    expect(space.nodes.get("p:prj_1")!.children).toEqual(["g:prj_1:needs", "g:prj_1:running", "g:prj_1:failed", "g:prj_1:quiet"]);
    expect(space.nodes.get("g:prj_1:quiet")!.children).toHaveLength(17);
    expect(space.nodes.get("t:thr_5")!.parent).toBe("g:prj_1:quiet");
    expect(space.edges.some((e) => e.from === "p:prj_1" && e.to.startsWith("t:"))).toBe(false);
    const inGroups = foldQuiet(space, { shown: (n) => (n.kind === "group" && n.id === "quiet" ? 12 : null), keep: keep(d), activity });
    expect(inGroups.graph.nodes.get("g:prj_1:quiet")!.children).toHaveLength(13);
    expect(inGroups.folded.get("g:prj_1:quiet")!.threads).toHaveLength(5);
  });
});
