import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { useReducedMotion } from "@roll/brand";
import { ChevronRight, Copy, CornerDownLeft, Ellipsis, GitBranch, Moon, Plus, Power, RotateCcw, Table2, Trash2, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { copySecret } from "@/lib/clipboard";
import { formatBytes, type Branch } from "@/lib/roll-api";
import type { Follow } from "../chart";
import { Again, Still } from "../doing";
import { useOpenCard } from "../open";
import { none, SPAN, useNumbers, type Series, type Window } from "../numbers";
import { begins, dateAt, momentAt, ticks } from "../trace";
import { CopyButton } from "../copy";
import { why } from "../why";
import { Named } from "./branch-menu";
import { branchPath, calledBranch, keptFrom, notBack, parentOf, uriOf, useDb, type Draft } from "./data";
import { cents, since } from "./words";

/** A stretch of a branch's life: its size, asleep (0), or not recorded. */
type Step = { from: number; to: number; cu: number | null };
type Lane = { line: number; fork: number | null; label: number; width: number; parent: string | null };
const PLACE = "draft";
const FOLD = 30;

const awake = (b: Branch) => !!b.endpoint && b.endpoint.state !== "suspended";
const bornAt = (b: Branch) => b.created_at;

function stepsOf(numbers: Series | undefined, b: Branch, end: number): Step[] {
  const found: Step[] = [];
  const born = bornAt(b);
  if (!numbers) return [{ from: born, to: end, cu: null }];
  const { cu } = numbers.series;
  if (born < numbers.from) found.push({ from: born, to: numbers.from, cu: null });
  for (let i = 0; i < numbers.awake.length; i++) {
    const from = numbers.from + i * numbers.step_s;
    const to = from + numbers.step_s;
    if (to <= born) continue;
    const size = numbers.awake[i] === 0 ? 0 : numbers.awake[i] === null ? null : (cu?.[i] ?? null);
    const last = found.at(-1);
    if (last && last.cu === size && last.to === from) last.to = to;
    else found.push({ from: Math.max(from, born), to, cu: size });
  }
  return found;
}

/**
 * Parents above their children, the latest fork first: a line down to a branch then only passes
 * rows that begin to its right, so it never runs through a name that follows its own fork.
 */
function family(branches: readonly Branch[]): Branch[] {
  const ids = new Set(branches.map((b) => b.id));
  const under = (id: string | null): Branch[] =>
    branches
      .filter((b) => (id ? b.parent_id === id : !b.parent_id || !ids.has(b.parent_id)))
      .sort((a, z) => bornAt(z) - bornAt(a))
      .flatMap((b) => [b, ...under(b.id)]);
  return under(null);
}

const mix = (a: number, b: number, t: number) => a + (b - a) * t;
/** Rows and lines share one clock: forking, folding and another range glide together. */
class Motion {
  lanes = new Map<string, { line: number; label: number; fork: number; seen: number }>();
  span = 0;
  raf = 0;
}

/** Asks for one branch's numbers and hands them over; the lanes are drawn together. */
function Ask({ branch, window, heard }: { branch: Branch; window: Window; heard: (id: string, numbers: Series | typeof none) => void }) {
  const { card } = useOpenCard();
  const { value } = useNumbers(branchPath(card.ref, branch.id), window);
  useEffect(() => {
    if (value) heard(branch.id, value);
  }, [value, branch.id, heard]);
  return null;
}

export function Lanes({ window, spent, gone, follow, sync }: { window: Window; /** This month's, by branch. */ spent?: ReadonlyMap<string, number>; /** What branches that were deleted cost this month. */ gone: number; follow: Follow; /** Points the chart at the same moment. */ sync: Follow }) {
  const { card, can } = useOpenCard();
  const page = useDb();
  const { db, branch: selected, doing, draft, setDraft, fresh, setFresh } = page;
  const branches = db.branches;
  const reduced = useReducedMotion();
  const [expanded, expand] = useState(false);
  const [value, setValue] = useState("");
  const [making, make] = useState(false);
  const [refused, refuse] = useState("");
  const root = useRef<HTMLElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const timeline = useRef<HTMLDivElement>(null);
  const [room, setRoom] = useState({ width: 520, height: 200 });

  const [numbers, setNumbers] = useState<Readonly<Record<string, Series>>>({});
  const heard = useCallback((id: string, n: Series | typeof none) => n !== none && setNumbers((was) => (was[id] === n ? was : { ...was, [id]: n })), []);

  useLayoutEffect(() => {
    const box = list.current!;
    const lanes = timeline.current!.querySelector(".pg-traces")!;
    const fit = () => {
      const next = { width: lanes.clientWidth, height: box.clientHeight };
      if (next.width) setRoom((was) => (was.width === next.width && was.height === next.height ? was : next));
    };
    fit();
    const o = new ResizeObserver(fit);
    o.observe(box);
    o.observe(lanes);
    return () => o.disconnect();
  }, []);

  const { shown, folded } = useMemo(() => {
    const all = family(branches);
    if (all.length <= 7) return { shown: all, folded: [] };
    // One that sleeps stays in sight while something that runs came from it, or while it's chosen.
    const keep = new Set<string>();
    for (const b of branches) {
      if (!awake(b) && b.parent_id && b.id !== selected.id && b.id !== fresh && !doing[b.id]) continue;
      for (let at: Branch | undefined = b; at && !keep.has(at.id); at = parentOf(db, at)) keep.add(at.id);
    }
    const rest = all.filter((b) => !keep.has(b.id)).sort((a, z) => (z.endpoint?.last_active ?? 0) - (a.endpoint?.last_active ?? 0));
    return rest.length > 1 ? { shown: family(branches.filter((b) => keep.has(b.id))), folded: rest } : { shown: all, folded: [] };
  }, [branches, db, selected.id, fresh, doing]);
  const fold = folded.length > 0;

  const parentAt = draft ? shown.findIndex((b) => b.id === draft.from.id) : -1;
  const visible = useMemo(() => (expanded ? [...shown, ...folded] : shown), [shown, folded, expanded]);
  const lines = visible.length + (draft ? 1 : 0);
  const extra = fold ? FOLD : 0;
  const rowHeight = room.width < 260 ? 50 : Math.max(33, Math.min(74, Math.floor((room.height - extra) / lines)));
  const dense = rowHeight < 45;
  const foldAt = (shown.length + (draft ? 1 : 0)) * rowHeight;
  const slot = (i: number) => (i + (draft && i > parentAt ? 1 : 0)) * rowHeight + (i >= shown.length ? FOLD : 0);
  const height = lines * rowHeight + extra;

  const end = window.to ?? numbers[selected.id]?.to ?? Math.ceil(Date.now() / 60_000) * 60;
  // No further back than the first of them, as the chart above.
  const span = end - begins(end - SPAN[window.range], end, Math.min(...branches.map(bornAt)));
  const history = useMemo(() => new Map(visible.map((b) => [b.id, stepsOf(numbers[b.id], b, end)])), [visible, numbers, end]);

  const motion = useRef(new Motion());
  useLayoutEffect(() => {
    const m = motion.current;
    const host = timeline.current!;
    const W = room.width;
    const at = (t: number, cover: number) => (1 - (end - t) / cover) * W;
    const el = (id: string) => host.querySelector<HTMLElement>(`[data-lane="${CSS.escape(id)}"]`)!;
    const svg = (id: string) => host.querySelector<SVGGElement>(`[data-trace="${CSS.escape(id)}"]`)!;

    // The folded ones are far below what they came from.
    const resting = new Set(visible.slice(shown.length).map((b) => b.id));
    const all = visible.map((b, i) => ({ id: b.id, from: b.parent_id, born: bornAt(b), top: slot(i) }));
    if (draft) all.splice(parentAt + 1, 0, { id: PLACE, from: draft.from.id, born: end, top: slot(parentAt) + rowHeight });
    const next = new Map<string, Lane>();
    for (const { id, from, born, top } of all) {
      const parent = all.some((p) => p.id === from) ? from : null;
      const x = at(born, span);
      const fork = parent && x >= 0 ? Math.min(x, W - 12) : null;
      const width = el(id).querySelector<HTMLElement>(".pg-name")!.offsetWidth;
      // After its fork, or before it when what follows is too short for the name.
      const label = fork === null ? 0 : fork + 9 + width <= W ? fork + 9 : Math.max(0, fork - (id === PLACE || fresh === id ? 9 : 31) - width);
      next.set(id, { line: top + rowHeight - 9, fork, label, width, parent });
    }
    const start = new Map(
      [...next].map(([id, to]) => {
        // A new branch grows out of its parent, where it was named if it was named here.
        const was = m.lanes.get(id) ?? (m.lanes.size && id === fresh ? m.lanes.get(PLACE) : undefined);
        const from = to.parent ? (m.lanes.get(to.parent) ?? next.get(to.parent)!) : to;
        return [id, { ...(was ?? { line: m.lanes.size ? from.line : to.line, label: to.label, fork: to.fork ?? 0, seen: m.lanes.size ? 0 : 1 }) }] as const;
      }),
    );
    const settled = !m.span;
    const cover = m.span || span;
    const began = performance.now();
    const born = new Map(all.map((a) => [a.id, a.born]));

    /** From the parent's line down into the branch's own, open where it would cross a name. */
    function trunk(id: string, parent: string, now: { line: number; fork: number }) {
      const x = now.fork.toFixed(1);
      const into = `V-8Q${x} 0 ${(now.fork + 8).toFixed(1)} 0`;
      if (resting.has(id)) return `M${x} -${dense ? 20 : 26}${into}`;
      const top = m.lanes.get(parent)!.line - now.line;
      const cuts: [number, number][] = [];
      for (const [other, to] of next) {
        const o = m.lanes.get(other)!;
        // Its own name stands over its fork only where neither side has room for it.
        if (other === parent || (other !== id && (o.line <= now.line + top + 1 || o.line >= now.line - 1))) continue;
        if (now.fork < o.label - 5 || now.fork > o.label + to.width + 5) continue;
        cuts.push([o.line - now.line - (dense ? 29 : 36), o.line - now.line - (dense ? 3 : 10)]);
      }
      cuts.sort((a, b) => a[0] - b[0]);
      let d = `M${x} ${top.toFixed(1)}`;
      for (const [a, b] of cuts) d += `V${Math.max(top, a).toFixed(1)}M${x} ${b.toFixed(1)}`;
      return d + into;
    }
    function paint(time: number) {
      const q = reduced || settled ? 1 : Math.min(1, Math.max(0, time - began) / (cover !== span ? 120 : 200));
      const t = 1 - (1 - q) ** 3;
      m.span = Math.exp(mix(Math.log(cover), Math.log(span), t));
      m.lanes = new Map(
        [...next].map(([id, to]) => {
          const was = start.get(id)!;
          const fork = to.fork === null ? 0 : cover !== span ? Math.min(at(born.get(id)!, m.span), W - 12) : mix(was.fork, to.fork, t);
          return [id, { line: mix(was.line, to.line, t), label: mix(was.label, to.label, t), fork, seen: mix(was.seen, 1, t) }];
        }),
      );
      for (const [id, to] of next) {
        const now = m.lanes.get(id)!;
        const seen = now.seen === 1 ? "" : now.seen.toFixed(3);
        const row = el(id);
        row.style.transform = `translateY(${(now.line - rowHeight + 9).toFixed(2)}px)`;
        row.style.opacity = seen;
        row.querySelector<HTMLElement>(".pg-name")!.style.transform = `translateX(${now.label.toFixed(2)}px)`;
        const g = svg(id);
        g.setAttribute("transform", `translate(0 ${now.line.toFixed(2)})`);
        g.style.opacity = seen;
        const [stem, fill, ran, slept, unknown] = g.children;
        stem.setAttribute("d", to.fork === null ? "" : trunk(id, to.parent!, now));
        let area = "";
        const line = { ran: "", slept: "", unknown: "" };
        for (const s of history.get(id) ?? []) {
          const l = Math.max(0, at(s.from, m.span));
          const r = Math.min(W, at(s.to, m.span));
          if (r <= l) continue;
          const d = `M${l.toFixed(1)} 0H${r.toFixed(1)}`;
          line[s.cu === null ? "unknown" : s.cu ? "ran" : "slept"] += d;
          if (s.cu) area += `M${l.toFixed(1)} 0V-${(dense ? 1 + 2.5 * Math.sqrt(s.cu) : 2 + 4.8 * Math.sqrt(s.cu)).toFixed(1)}H${r.toFixed(1)}V0Z`;
        }
        fill.setAttribute("d", area);
        ran.setAttribute("d", line.ran);
        slept.setAttribute("d", line.slept);
        unknown.setAttribute("d", line.unknown);
      }
      if (q < 1) m.raf = requestAnimationFrame(paint);
    }
    cancelAnimationFrame(m.raf);
    paint(began);
    return () => cancelAnimationFrame(m.raf);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- where each row stands follows from these
  }, [visible, history, span, end, room.width, rowHeight, draft, making, refused, fresh, doing, reduced]);

  /** What a branch does now, or did at a moment. */
  const load = (b: Branch, at: number | null) => {
    if (at !== null) {
      const step = history.get(b.id)?.find((s) => at >= s.from && at < s.to);
      return !step || step.cu === null ? "–" : step.cu ? `${step.cu} CU` : "Asleep";
    }
    const e = b.endpoint;
    if (!e) return "–";
    return e.state === "running" ? `${e.cu} CU` : e.state === "starting" ? "Waking" : notBack(page.db, b) ? "Didn't start" : "Asleep";
  };
  const pointed = useRef<number | null>(null);
  useLayoutEffect(() => {
    const host = root.current!;
    const marker = host.querySelector<HTMLElement>(".pg-marker")!;
    const figures = visible.map((b) => host.querySelector<HTMLElement>(`[data-lane="${CSS.escape(b.id)}"] [data-load]`));
    follow.current = (at) => {
      pointed.current = at;
      const x = at === null ? -1 : 1 - (end - at) / span;
      marker.hidden = x < 0 || x > 1;
      if (x >= 0) marker.style.transform = `translateX(${x * room.width}px)`;
      visible.forEach((b, j) => {
        if (!figures[j]) return;
        const says = load(b, at);
        figures[j].textContent = says;
        figures[j].toggleAttribute("data-bad", says === "Didn't start");
      });
    };
    follow.current(pointed.current);
    return () => {
      follow.current = () => {};
    };
  });

  const field = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    if (!draft) return;
    setValue("");
    refuse("");
    setFresh("");
    field.current?.focus({ preventScroll: true });
    root.current?.querySelector(`[data-lane="${PLACE}"]`)?.scrollIntoView({ block: "nearest" });
  }, [draft, setFresh]);
  useLayoutEffect(() => {
    if (fresh) root.current!.querySelector<HTMLButtonElement>(`[data-lane="${CSS.escape(fresh)}"] .rp-copy`)?.focus({ preventScroll: true });
  }, [fresh]);

  async function create() {
    const name = value.trim().replace(/^[-/]+|[-/]+$/g, "");
    if (!name || !draft || making) return;
    make(true);
    const not = await page.create(name, draft);
    make(false);
    if (!not) return setDraft(null);
    refuse(not);
    requestAnimationFrame(() => field.current?.focus());
  }
  function keys(e: KeyboardEvent<HTMLDivElement>) {
    const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    const hits = [...e.currentTarget.querySelectorAll<HTMLButtonElement>(".pg-hit")];
    const i = hits.indexOf(e.target as HTMLButtonElement);
    if (!by || i < 0) return;
    e.preventDefault();
    const rows = hits.map((h) => ({ h, top: h.getBoundingClientRect().top })).sort((a, b) => a.top - b.top);
    rows[rows.findIndex((r) => r.h === e.target) + by]?.h.focus();
  }
  const track = {
    onPointerLeave: () => sync.current(null),
    onPointerMove: (e: PointerEvent<HTMLElement>) => {
      if (e.pointerType === "touch") return;
      const x = (e.clientX - timeline.current!.getBoundingClientRect().left) / room.width;
      sync.current(x < 0 || x > 1 ? null : end - (1 - x) * span);
    },
  };

  const lane = (b: Branch) => {
    const now = doing[b.id];
    const parent = parentOf(db, b);
    const usd = spent?.get(b.id);
    return (
      <div key={b.id} className="pg-lane" style={{ height: rowHeight }} data-lane={b.id} data-selected={b.id === selected.id} data-busy={now?.says ? "" : undefined}>
        <button
          className="pg-hit"
          title={[keptFrom(b) ? `What ${keptFrom(b)!.of} held before it was restored. Its name is ${b.name}` : parent ? "From " + parent.name + (b.parent_at ? " at " + momentOf(b.parent_at) : "") : b.parent_id ? "From a branch that's deleted" : "", b.storage_bytes === null ? "" : formatBytes(b.storage_bytes), awake(b) || !b.endpoint ? "" : "last used " + since(b.endpoint.last_active)].filter(Boolean).join(", ")}
          onClick={() => page.pick(b)}
          aria-pressed={b.id === selected.id}
          aria-label={"Choose " + calledBranch(b, db.branches)}
        />
        <div className="pg-name">
          <strong>
            <Named branch={b} />
          </strong>
          {now ? (
            <span role="status" data-bad={now.failed ? "" : undefined}>
              <span title={now.failed}>{now.failed ?? <Still {...now} />}</span>
              {now.failed && <Again of={now} className="pg-small" />}
            </span>
          ) : fresh === b.id && can.contents ? (
            <CopyButton plain secret={() => uriOf(card.ref, b.id)} label="Copy connection string" enter onLeft={() => setFresh("")} />
          ) : (
            <>
              <span>{b.storage_bytes === null ? "" : formatBytes(b.storage_bytes)}</span>
              <LaneMenu branch={b} />
            </>
          )}
        </div>
        <span data-load />
        <span className="pg-money" title="This month so far">
          {usd === undefined ? "" : cents(usd)}
        </span>
      </div>
    );
  };

  return (
    <section className="pg-branches" aria-label="Branches" ref={root}>
      {visible.map((b) => (
        <Ask key={b.id} branch={b} window={window} heard={heard} />
      ))}
      <header>
        <h2>
          Branches <span>{branches.length}</span>
        </h2>
        {can.change && (
          <button className="pg-new" title="New branch (B)" onClick={() => setDraft({ from: selected })}>
            <Plus />
            New branch
          </button>
        )}
      </header>
      <div className="pg-lanes" ref={list} onKeyDown={keys} {...track}>
        <div className="pg-timeline" data-dense={dense} style={{ height }} ref={timeline}>
          <div className="pg-traces">
            <svg width="100%" height="100%" aria-hidden>
              {[...visible.map((b) => b.id), ...(draft ? [PLACE] : [])].map((id) => (
                <g key={id} data-trace={id} data-active={selected.id === id || id === PLACE} data-gone={doing[id]?.says === "Deleting" || undefined}>
                  <path className="pg-stem" />
                  <path className="pg-fill" />
                  <path className="pg-line" />
                  <path className="pg-line" data-asleep="" />
                  <path className="pg-line" data-unknown="" />
                </g>
              ))}
            </svg>
            <i hidden className="pg-marker" />
          </div>
          {visible.map(lane)}
          {draft && (
            <form
              className="pg-lane pg-naming"
              style={{ height: rowHeight }}
              data-lane={PLACE}
              onSubmit={(e) => {
                e.preventDefault();
                void create();
              }}
              onKeyDown={(e) => {
                if (e.key !== "Escape") return;
                e.stopPropagation();
                e.preventDefault();
                if (!making) setDraft(null);
              }}
              onBlur={(e) => {
                if (!value && !making && !e.currentTarget.contains(e.relatedTarget)) setDraft(null);
              }}
            >
              <div className="pg-name">
                <input
                  ref={field}
                  aria-label="The branch's name"
                  aria-invalid={!!refused}
                  aria-describedby="pg-naming"
                  autoComplete="off"
                  spellCheck={false}
                  placeholder="branch-name"
                  readOnly={making}
                  value={value}
                  onChange={(e) => {
                    refuse("");
                    setValue(e.target.value.replace(/[^A-Za-z0-9_/.-]+/g, "-").slice(0, 64));
                  }}
                />
                <button className="pg-small" type="submit" disabled={!value || making} aria-label="Make the branch">
                  <CornerDownLeft />
                </button>
                <button className="pg-small" type="button" disabled={making} aria-label="Don't make it" onClick={() => setDraft(null)}>
                  <X />
                </button>
                <span id="pg-naming" role="status" data-bad={refused ? "" : undefined}>
                  {refused || (making ? "Making it" : madeFrom(draft))}
                </span>
              </div>
            </form>
          )}
          {fold && (
            <button className="pg-fold" style={{ top: foldAt }} aria-expanded={expanded} onClick={() => expand(!expanded)}>
              <ChevronRight />
              {folded.length} asleep
            </button>
          )}
        </div>
      </div>
      <div className="pg-under" style={{ transform: `translateY(${Math.min(0, height - room.height)}px)` }}>
        <div className="pg-hours" aria-hidden style={{ width: room.width }}>
          {ticks(end - span, end).filter((t, i) => (1 - t.x) * room.width > 46 && (room.width > 260 || i % 2 === 0)).map(({ x, label }) => (
            <span key={x} style={{ left: x * 100 + "%" }}>
              {label}
            </span>
          ))}
          {!window.to && <span style={{ left: "100%" }}>Now</span>}
        </div>
        {/* In the row that's there anyway: what it cost comes later than the branches. */}
        {gone > 0 && (
          <p className="pg-gone" title="What branches that are deleted now cost this month">
            Deleted
            <span className="pg-money">{cents(gone)}</span>
          </p>
        )}
      </div>
    </section>
  );
}

/** "23:43" of today, else with its day. */
const momentOf = (at: number) => momentAt(at).replace(dateAt(Date.now() / 1000) + ", ", "");
const madeFrom = ({ from, empty, at }: Draft) => (empty ? `${from.name}'s tables, no rows` : `From ${from.name}${at === undefined ? "" : " at " + momentOf(at)}`);

function LaneMenu({ branch: b }: { branch: Branch }) {
  const { card, can } = useOpenCard();
  const page = useDb();
  const parent = parentOf(page.db, b);
  const [copied, say] = useState("");
  // All it has is for somebody who may do it.
  if (!can.contents && !can.change) return null;
  return (
    <Menu onOpenChange={() => say("")}>
      <MenuTrigger className="pg-small pg-more" aria-label={"Actions for " + calledBranch(b, page.db.branches)}>
        <Ellipsis />
      </MenuTrigger>
      <MenuPopup align="start" className="w-60">
        {can.contents && (
          <MenuItem closeOnClick={false} onClick={() => void copySecret(uriOf(card.ref, b.id)).then(() => say("Copied"), (e) => say(why(e)))}>
            <Copy />
            {copied || "Copy connection string"}
          </MenuItem>
        )}
        {can.change && (
          <>
            <MenuItem onClick={() => page.setDraft({ from: b })}>
              <GitBranch />
              New branch from here
            </MenuItem>
            <MenuItem onClick={() => page.setDraft({ from: b, empty: true })}>
              <Table2 />
              New branch without its rows
            </MenuItem>
            {b.endpoint &&
              (awake(b) ? (
                <MenuItem onClick={() => void page.sleep(b)}>
                  <Moon />
                  Put to sleep
                </MenuItem>
              ) : (
                <MenuItem onClick={() => void page.wake(b)}>
                  <Power />
                  Wake
                </MenuItem>
              ))}
            {parent && (
              <MenuItem onClick={() => void page.reset(b)}>
                <RotateCcw />
                Reset to {parent.name}
              </MenuItem>
            )}
            {b.parent_id && (
              <MenuItem variant="destructive" onClick={() => void page.remove(b)}>
                <Trash2 />
                Delete
              </MenuItem>
            )}
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}
