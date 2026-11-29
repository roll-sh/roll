import { useReducedMotion } from "@roll/brand";
import { Box, Check, GitBranch, Laptop, Server, Terminal as TerminalIcon, type LucideIcon } from "lucide-react";
import { useEffect, useRef, useState, type PointerEvent } from "react";
import { useInView, useSeen } from "./in-view";

type Status = "working" | "waiting" | "done";

interface Thread {
  id: string;
  title: string;
  agent: string;
  machine: string;
  status: Status;
  line: string;
  /** Its work is on the default branch: the line says where it landed. */
  landed?: boolean;
  /** Where it sits among its machine's threads: how far down its column it starts, so no two line up. */
  place: string;
}

/** The machines agents run on, each with its threads under it. The sandbox's size is roll agents' own (lib/marketing.ts). */
const MACHINES: { id: string; icon: LucideIcon; note: string; place: string }[] = [
  { id: "laptop", icon: Laptop, note: "roll agent up · Claude Code, Codex", place: "" },
  { id: "build box", icon: Server, note: "roll agent up · Codex", place: "xl:mt-14" },
  { id: "sandbox", icon: Box, note: "hosted · 2 vCPU, 4 GB", place: "xl:col-span-2 2xl:col-span-1 2xl:mt-6" },
];

/**
 * A machine's threads, in the order they sit on a narrow screen: the one that's waiting first, so
 * the thread that delegated to it is straight under it. From `xl` the machines sit side by side
 * and it moves to the right of its row (`xl:order-2`), next to the same thread.
 */
const THREADS: Thread[] = [
  { id: "review", title: "Review: pagination", agent: "Claude Code", machine: "laptop", status: "waiting", line: "Asks to run cargo test -p orders", place: "xl:order-2" },
  { id: "login", title: "Fix the login redirect", agent: "Claude Code", machine: "laptop", status: "done", line: "Landed chg_9a41 on main", landed: true, place: "sm:mt-20" },
  { id: "orders", title: "Add pagination to /v1/orders", agent: "Codex", machine: "build box", status: "working", line: "Running the checks in roll.toml", place: "sm:mt-10" },
  { id: "migration", title: "Write the migration", agent: "Codex", machine: "build box", status: "working", line: "Editing 0042_orders_cursor.sql", place: "sm:mt-32" },
  { id: "spike", title: "Rate limiter: a spike", agent: "Claude Code", machine: "sandbox", status: "working", line: "Running cargo bench -p limiter", place: "" },
];

/** Work one thread gave another, and waits on. */
const EDGES: { from: string; to: string }[] = [
  { from: "orders", to: "review" },
  { from: "orders", to: "migration" },
];

/** The thread that's waiting on a person. */
const WAITING = "review";

/** The waiting thread's request, and what answering it does to it and to the thread that asked for the review. */
type Ask = "asking" | "running" | "passed" | "denied";
const ASKED: Record<Ask, { label: string; status: Status; line: string; asker?: string; outcome?: string }> = {
  asking: { label: "Waiting on you", status: "waiting", line: "Asks to run cargo test -p orders" },
  running: { label: "Allowed", status: "working", line: "Running cargo test -p orders" },
  passed: {
    label: "Done",
    status: "done",
    line: "Reviewed: one fix asked for",
    asker: "Fixing what the review found",
    outcome: "14 passed, none for a cursor past the end. It sent that back as the one thing to fix.",
  },
  denied: { label: "Denied", status: "done", line: "Stopped: you denied cargo test", outcome: "It stopped there: reviewed by reading only, and said so." },
};
const RUN_MS = 3200;
/** After an answer plays out, the request comes back for the next visitor. */
const RESET_MS = 9000;

type Rect = { x: number; y: number; w: number; h: number };
/** `room`: whether the wire is long enough to carry its label. */
type Wire = { d: string; x1: number; y1: number; x2: number; y2: number; ux: number; uy: number; mid: [number, number]; across: boolean; room: boolean };

const shared = (a: number, al: number, b: number, bl: number) => Math.min(a + al, b + bl) - Math.max(a, b);

/**
 * The wire from one card's edge to another's: straight across where they share a row, straight up
 * or down where one is over the other (off the cards' middle, where a machine's own wire arrives),
 * and a curve between their near sides wherever else a card has been dragged.
 */
function wire(a: Rect, b: Rect): Wire {
  const gap = 6;
  const right = b.x + b.w / 2 > a.x + a.w / 2;
  const down = b.y + b.h / 2 > a.y + a.h / 2;
  const rows = shared(a.y, a.h, b.y, b.h);
  const cols = shared(a.x, a.w, b.x, b.w);
  if (cols > 40 && rows <= 0) {
    const x = Math.max(a.x, b.x) + cols * 0.28;
    const [y1, y2] = down ? [a.y + a.h + gap, b.y - gap] : [a.y - gap, b.y + b.h + gap];
    return { d: `M ${x} ${y1} L ${x} ${y2}`, x1: x, y1, x2: x, y2, ux: 0, uy: down ? 1 : -1, mid: [x, (y1 + y2) / 2], across: false, room: Math.abs(y2 - y1) > 28 };
  }
  const [x1, x2] = right ? [a.x + a.w + gap, b.x - gap] : [a.x - gap, b.x + b.w + gap];
  const ux = right ? 1 : -1;
  if (rows > 24) {
    const y = Math.max(a.y, b.y) + rows / 2;
    return { d: `M ${x1} ${y} L ${x2} ${y}`, x1, y1: y, x2, y2: y, ux, uy: 0, mid: [(x1 + x2) / 2, y], across: true, room: Math.abs(x2 - x1) > 76 };
  }
  const [y1, y2] = [a.y + a.h / 2, b.y + b.h / 2];
  const bend = Math.max(40, Math.abs(x2 - x1) / 2) * ux;
  return { d: `M ${x1} ${y1} C ${x1 + bend} ${y1}, ${x2 - bend} ${y2}, ${x2} ${y2}`, x1, y1, x2, y2, ux, uy: 0, mid: [(x1 + x2) / 2, (y1 + y2) / 2], across: true, room: Math.abs(x2 - x1) > 76 };
}

/** The wire from a machine down to one of its threads. */
function hang(m: Rect, t: Rect) {
  const [x1, y1, x2, y2] = [m.x + m.w / 2, m.y + m.h, t.x + t.w / 2, t.y];
  const bend = (y1 + y2) / 2;
  return `M ${x1} ${y1} C ${x1} ${bend}, ${x2} ${bend}, ${x2} ${y2}`;
}

/** Whether a wire runs over a box that isn't one of its ends (then it isn't drawn: on a phone the cards stack, and a wire would cut through them). */
function crosses(w: Wire, box: Rect) {
  for (let i = 1; i < 12; i++) {
    const x = w.x1 + ((w.x2 - w.x1) * i) / 12;
    const y = w.y1 + ((w.y2 - w.y1) * i) / 12;
    if (x > box.x - 6 && x < box.x + box.w + 6 && y > box.y - 6 && y < box.y + box.h + 6) return true;
  }
  return false;
}

/**
 * roll agents as a working picture, not a picture of its page (that's a real render, in the tour),
 * and with no frame of its own: the machines agents run on, each with its threads hanging from
 * it on a wire, a dashed wire where one thread delegated to another, and under the thread that's
 * waiting on a person, its question: answer it and it goes on. The cards sit loose, no two in
 * line, and a mouse can drag them: the wires follow. An accent dot runs down the wire of each
 * thread that's working. The machines sit side by side from `xl` and stack below it. Cards come in
 * once when the picture is first seen; reduced motion shows it settled, with nothing running.
 */
export function AgentsCanvas({ className }: { className?: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const wires = useRef<SVGSVGElement>(null);
  const boxes = useRef<Record<string, HTMLElement | null>>({});
  const drawn = useSeen(ref);
  const inView = useInView(ref);
  const reduced = useReducedMotion();
  const seen = drawn || reduced;
  const [rects, setRects] = useState<Record<string, Rect>>({});
  const [moved, setMoved] = useState<Record<string, { x: number; y: number }>>({});
  const [dragging, setDragging] = useState<string | null>(null);
  const [ask, setAsk] = useState<Ask>("asking");
  const drag = useRef<{ id: string; px: number; py: number; x: number; y: number; min: [number, number]; max: [number, number] } | null>(null);
  const timers = useRef<ReturnType<typeof setTimeout>[]>([]);

  // Every machine's and thread's place on the stage, so the wires meet their edges at any width and wherever a card is dragged.
  const measure = () => {
    const box = stage.current;
    if (!box) return;
    const o = box.getBoundingClientRect();
    const next: Record<string, Rect> = {};
    for (const [id, el] of Object.entries(boxes.current)) {
      const r = el?.getBoundingClientRect();
      if (r) next[id] = { x: r.left - o.left, y: r.top - o.top, w: r.width, h: r.height };
    }
    setRects(next);
  };

  useEffect(() => {
    measure();
    const ro = new ResizeObserver(measure);
    if (stage.current) ro.observe(stage.current);
    Object.values(boxes.current).forEach((el) => el && ro.observe(el));
    const pending = timers.current;
    return () => {
      ro.disconnect();
      pending.forEach(clearTimeout);
    };
  }, []);
  useEffect(measure, [moved]);

  // The dots on the wires only run while the picture is on screen.
  useEffect(() => {
    const svg = wires.current;
    if (!svg?.pauseAnimations) return;
    if (inView) svg.unpauseAnimations();
    else svg.pauseAnimations();
  }, [inView]);

  const answer = (allow: boolean) => {
    timers.current.forEach(clearTimeout);
    timers.current = [];
    const later = (ms: number, fn: () => void) => timers.current.push(setTimeout(fn, ms));
    if (allow) {
      setAsk("running");
      later(RUN_MS, () => setAsk("passed"));
      later(RUN_MS + RESET_MS, () => setAsk("asking"));
    } else {
      setAsk("denied");
      later(RESET_MS, () => setAsk("asking"));
    }
  };

  const onDown = (id: string) => (e: PointerEvent<HTMLDivElement>) => {
    // A mouse drags a card; a finger scrolls the page.
    if (e.pointerType !== "mouse" || e.button !== 0 || (e.target as HTMLElement).closest("button")) return;
    const r = rects[id];
    const o = stage.current?.getBoundingClientRect();
    if (!r || !o) return;
    const at = moved[id] ?? { x: 0, y: 0 };
    drag.current = { id, px: e.clientX, py: e.clientY, ...at, min: [at.x - r.x, at.y - r.y], max: [at.x + o.width - r.x - r.w, at.y + o.height - r.y - r.h] };
    e.currentTarget.setPointerCapture(e.pointerId);
    setDragging(id);
  };
  const onMove = (e: PointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d) return;
    const x = Math.min(d.max[0], Math.max(d.min[0], d.x + e.clientX - d.px));
    const y = Math.min(d.max[1], Math.max(d.min[1], d.y + e.clientY - d.py));
    setMoved((m) => ({ ...m, [d.id]: { x, y } }));
  };
  const onUp = () => {
    drag.current = null;
    setDragging(null);
  };

  const asked = ASKED[ask];
  const threads = THREADS.map((t) => (t.id === WAITING ? { ...t, status: asked.status, line: asked.line } : t.id === "orders" && asked.asker ? { ...t, line: asked.asker } : t));
  const fade = (delay: number) => ({ opacity: seen ? 1 : 0, transition: reduced ? "none" : `opacity 500ms ease-out ${delay}ms` });
  // The delegations that can be drawn: not one whose wire would run over another card.
  const edges = EDGES.flatMap((e) => {
    const [a, b] = [rects[e.from], rects[e.to]];
    if (!a || !b) return [];
    const w = wire(a, b);
    const over = Object.entries(rects).some(([id, box]) => id !== e.from && id !== e.to && crosses(w, box));
    return over ? [] : [{ key: e.from + e.to, w }];
  });

  return (
    <div ref={ref} className={className}>
      <div
        ref={stage}
        className="relative mx-auto grid max-w-[112rem] grid-cols-[minmax(0,1fr)] gap-y-16 px-5 sm:px-8 lg:px-12 xl:grid-cols-2 xl:gap-x-24 xl:gap-y-6 2xl:grid-cols-[2fr_2fr_1fr] 2xl:gap-x-20"
      >
        <svg ref={wires} aria-hidden className="pointer-events-none absolute inset-0 size-full overflow-visible" style={fade(500)}>
          {threads.map((t, i) => {
            const m = rects[t.machine];
            const r = rects[t.id];
            if (!m || !r) return null;
            const d = hang(m, r);
            return (
              <g key={t.id}>
                <path d={d} fill="none" strokeWidth={1} className="stroke-line-2" />
                {t.status === "working" && !reduced && (
                  <circle r={2.5} className="fill-accent">
                    <animateMotion dur="2.8s" begin={`${i * 0.6}s`} repeatCount="indefinite" path={d} />
                    <animate attributeName="opacity" dur="2.8s" begin={`${i * 0.6}s`} repeatCount="indefinite" values="0;1;1;0" keyTimes="0;0.15;0.8;1" />
                  </circle>
                )}
              </g>
            );
          })}
          {edges.map(({ key, w }) => (
            <g key={key} fill="none" strokeWidth={1.25} className="stroke-muted">
              <path d={w.d} strokeDasharray="4 4" />
              {/* The arrowhead, pointing along the wire at the thread the work went to. */}
              <path
                d={`M ${w.x2 - w.ux * 6 - w.uy * 4} ${w.y2 - w.uy * 6 - w.ux * 4} L ${w.x2} ${w.y2} L ${w.x2 - w.ux * 6 + w.uy * 4} ${w.y2 - w.uy * 6 + w.ux * 4}`}
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </g>
          ))}
        </svg>

        {MACHINES.map((m) => {
          const own = threads.filter((t) => t.machine === m.id);
          return (
            <div key={m.id} className={`relative flex flex-col items-center ${m.place}`}>
              <div
                ref={(el) => {
                  boxes.current[m.id] = el;
                }}
                className="flex items-center gap-3 rounded-2xl border border-line-2 bg-panel py-2.5 pr-5 pl-2.5"
                style={fade(0)}
              >
                <span className="grid size-10 place-items-center rounded-xl border border-line bg-panel-2">
                  <m.icon className="size-[18px] text-fg" strokeWidth={1.5} />
                </span>
                <span>
                  <span className="flex items-center gap-2 text-[15px] font-medium tracking-[-0.01em] text-fg">
                    {m.id}
                    <span className="size-1.5 rounded-full bg-ok" />
                  </span>
                  <span className="block font-mono text-[11px] text-subtle">{m.note}</span>
                </span>
              </div>
              <div className={`mt-14 grid w-full grid-cols-[minmax(0,1fr)] items-start gap-x-24 gap-y-12 max-sm:max-w-[22rem] ${own.length > 1 ? "sm:grid-cols-2" : "max-w-[22rem]"}`}>
                {own.map((t) => {
                  const at = moved[t.id];
                  return (
                    <div
                      key={t.id}
                      onPointerDown={onDown(t.id)}
                      onPointerMove={onMove}
                      onPointerUp={onUp}
                      onPointerCancel={onUp}
                      className={`select-none ${t.place} ${dragging === t.id ? "z-10 cursor-grabbing" : "cursor-grab"}`}
                      style={{ ...fade(150 + threads.indexOf(t) * 90), transform: at ? `translate(${at.x}px, ${at.y}px)` : undefined }}
                    >
                      <div
                        ref={(el) => {
                          boxes.current[t.id] = el;
                        }}
                        className={`rounded-2xl border bg-panel p-4 transition-colors duration-200 ${t.status === "waiting" ? "border-accent/55" : dragging === t.id ? "border-fg/40" : "border-line-2 hover:border-subtle"}`}
                      >
                        <p className="flex items-start gap-2.5">
                          <span className="mt-[3px]">
                            <Dot status={t.status} />
                          </span>
                          <span className="text-[15px] leading-snug font-medium tracking-[-0.01em] text-fg">{t.title}</span>
                        </p>
                        <p className="mt-1 pl-6 font-mono text-[11px] text-subtle">{t.agent}</p>
                        <p className="mt-3 flex items-start gap-2 rounded-lg bg-panel-2 px-2.5 py-2 text-[13px] leading-snug">
                          {t.landed ? <GitBranch className="mt-px size-4 shrink-0 text-muted" strokeWidth={1.5} /> : <TerminalIcon className="mt-px size-4 shrink-0 text-muted" strokeWidth={1.5} />}
                          <span aria-live={t.id === WAITING ? "polite" : undefined} className={`min-w-0 [overflow-wrap:anywhere] ${t.status === "working" ? "shimmer" : t.status === "waiting" ? "text-fg" : "text-muted"}`}>
                            {t.line}
                          </span>
                        </p>
                      </div>
                      {t.id === WAITING && (
                        <>
                          <span className={`mx-auto block h-5 w-px transition-colors duration-300 ${ask === "asking" ? "bg-accent/60" : "bg-line-2"}`} />
                          <div
                            ref={(el) => {
                              boxes.current.question = el;
                            }}
                            className={`rounded-2xl border bg-panel p-4 transition-colors duration-300 ${ask === "asking" ? "border-accent/55" : "border-line-2"}`}
                          >
                            <p className="font-mono text-[10.5px] tracking-wide text-subtle uppercase">{asked.label}</p>
                            {asked.outcome ? (
                              <p key={ask} className="rise mt-2 text-[13.5px] leading-relaxed text-muted text-pretty">
                                {asked.outcome}
                              </p>
                            ) : (
                              <>
                                <p className="mt-2 text-[14.5px] text-fg">Run this command?</p>
                                <p className={`mt-1 font-mono text-[12.5px] ${ask === "running" ? "shimmer" : "text-muted"}`}>cargo test -p orders</p>
                                <div className={`mt-3.5 flex gap-2 transition-opacity duration-200 ${ask === "running" ? "pointer-events-none opacity-0" : ""}`}>
                                  <button onClick={() => answer(true)} className="rounded-lg bg-fg px-4 py-1.5 text-[13px] font-medium text-bg transition duration-150 hover:opacity-85 active:scale-[0.97]">
                                    Allow
                                  </button>
                                  <button
                                    onClick={() => answer(false)}
                                    className="rounded-lg border border-line-2 px-4 py-1.5 text-[13px] text-muted transition duration-150 hover:text-fg active:scale-[0.97]"
                                  >
                                    Deny
                                  </button>
                                </div>
                              </>
                            )}
                          </div>
                        </>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          );
        })}

        {edges.filter(({ w }) => w.room).map(({ key, w }) => (
          // Beside the wire, never on it: over one that runs across, right of one that runs up or down.
          <span
            key={key}
            className={`pointer-events-none absolute font-mono text-[10.5px] leading-none whitespace-nowrap text-muted ${w.across ? "-translate-x-1/2 -translate-y-[calc(100%+6px)]" : "translate-x-2.5 -translate-y-1/2"}`}
            style={{ left: w.mid[0], top: w.mid[1], ...fade(500) }}
          >
            delegated
          </span>
        ))}
      </div>
    </div>
  );
}

function Dot({ status }: { status: Status }) {
  if (status === "done") return <Check className="size-3.5 shrink-0 text-muted" strokeWidth={2} />;
  if (status === "waiting") {
    return (
      <span className="relative grid size-3.5 shrink-0 place-items-center">
        <span className="absolute size-2.5 animate-ping rounded-full bg-accent/40 [animation-duration:2.2s] motion-reduce:hidden" />
        <span className="size-2 rounded-full bg-accent" />
      </span>
    );
  }
  return (
    <span className="grid size-3.5 shrink-0 place-items-center">
      <span className="size-2 rounded-full bg-fg/80 motion-safe:animate-pulse" />
    </span>
  );
}
