import { ArrowUp, Pause, Play } from "lucide-react";
import { type FocusEvent, type PointerEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { formatCount } from "@/lib/search-api";
import { localTime, type DiscoverState } from "@/lib/search-discover";
import { addGap, afterPoll, GAP_COUNT_MAX, hitKey, keepGaps, LIVE_ROWS, mergeTail, pollTail, recountGaps, startPace, type ShownGap, type TailHit, type TailPace } from "@/lib/search-tail";
import { btn } from "../ui";

/** Why the shown rows hold still (polling goes on): the pointer or the keyboard is on them, the
 * newest are scrolled away, or a document is open. */
export type HoldReason = "hover" | "focus" | "scroll" | "open";

export type LiveGap = ShownGap;

/** The gaps as one string (ids, ranges, counts), to tell whether a poll changed them. */
const gapsKey = (gaps: LiveGap[]) => gaps.map((g) => `${g.id}:${g.from}:${g.to}:${g.count}`).join(",");

export type LiveStatus = "starting" | "live" | "hidden" | "paused" | "stopped" | "watching";

export interface LiveTail<H> {
  /** The rows shown, newest first. */
  rows: H[];
  /** Rows that came with the last update (they rise in). */
  fresh: Set<string>;
  /** Where lines may be missing among the rows shown. */
  gaps: LiveGap[];
  /** New rows held back while the view holds still. */
  held: number;
  /** `paused`, `stopped` (nothing new for 15 minutes) and `watching` (an hour of following) don't poll. */
  status: LiveStatus;
  error: string | null;
  /** The next poll's delay. */
  delay: number;
  holding: boolean;
  hold: (reason: HoldReason, on: boolean) => void;
  /** Shows the held rows now (the button), whatever holds the view. */
  showHeld: () => void;
  /** Stops polling; `resume` catches up from the newest row shown. */
  pause: () => void;
  resume: () => void;
}

/**
 * Live mode's loop (`lib/search-tail.ts` decides each poll and its pace): polls while `on`,
 * running and the tab is visible, keeps at most [`LIVE_ROWS`] and the gaps among them, and holds
 * the shown rows still while anything holds the view (new ones are counted, shown on release). A
 * view change starts over; a pause, a hidden tab or a stop picks up from the newest row shown.
 */
export function useLiveTail<H extends TailHit>({
  on,
  state,
  tf,
  nanos,
  search,
  count,
}: {
  on: boolean;
  state: Pick<DiscoverState, "view" | "query" | "filters" | "range">;
  tf: string | null;
  nanos: boolean;
  /** One `_search` of the view (Discover's own request path). */
  search: (body: Record<string, unknown> | string) => Promise<H[]>;
  /** How many documents a `size: 0` search matches (a gap's count). */
  count?: (body: Record<string, unknown>) => Promise<number>;
}): LiveTail<H> {
  const [rows, setRows] = useState<H[]>([]);
  const [fresh, setFresh] = useState<Set<string>>(() => new Set());
  const [gaps, setGaps] = useState<LiveGap[]>([]);
  const [held, setHeld] = useState(0);
  const [status, setStatus] = useState<LiveStatus>("starting");
  const [running, setRunning] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [delay, setDelay] = useState(0);
  const [reasons, setReasons] = useState<ReadonlySet<HoldReason>>(() => new Set());
  const all = useRef<H[]>([]);
  const allGaps = useRef<LiveGap[]>([]);
  const gapIds = useRef(0);
  const shown = useRef<H[]>([]);
  const shownGaps = useRef("");
  const seeded = useRef(false);
  const holding = reasons.size > 0;
  const holdingRef = useRef(holding);
  holdingRef.current = holding;
  const searchRef = useRef(search);
  searchRef.current = search;
  const countRef = useRef(count);
  countRef.current = count;

  const show = useCallback((first: boolean) => {
    const before = new Set(shown.current.map(hitKey));
    shown.current = all.current;
    shownGaps.current = gapsKey(allGaps.current);
    setRows(all.current);
    setGaps(allGaps.current);
    setFresh(first ? new Set() : new Set(all.current.map(hitKey).filter((k) => !before.has(k))));
    setHeld(0);
  }, []);

  // What a poll reads, as one key: any change starts over.
  const key = JSON.stringify([state.view, state.query, state.filters, state.range, tf, nanos]);
  const view = useRef(state);
  view.current = state;

  useEffect(() => {
    if (!on || !tf) return;
    all.current = [];
    allGaps.current = [];
    shown.current = [];
    seeded.current = false;
    setRows([]);
    setGaps([]);
    setFresh(new Set());
    setHeld(0);
    setError(null);
    setStatus("starting");
    setRunning(true);
  }, [on, key, tf]);

  useEffect(() => {
    if (!on || !tf || !running) return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let asleep = false;
    let pace: TailPace = startPace(Date.now());
    const tick = async () => {
      if (!live) return;
      if (document.visibilityState === "hidden") {
        asleep = true;
        setStatus("hidden");
        return;
      }
      let outcome: "new" | "quiet" | "error";
      try {
        const first = !seeded.current;
        const r = await pollTail(view.current, tf, all.current, nanos, searchRef.current, countRef.current);
        if (!live) return;
        const m = mergeTail(all.current, r.hits, tf, LIVE_ROWS);
        all.current = m.rows;
        // One row a gap (overlapping ones merged), while a row older than it is kept; one that
        // just got lines shown inside it is counted again (and goes when none are missing).
        const kept = keepGaps(r.gap ? addGap(allGaps.current, r.gap, `gap:${++gapIds.current}`) : allGaps.current, all.current, tf);
        allGaps.current = await recountGaps(kept, all.current, m.fresh, view.current, tf, countRef.current);
        if (!live) return;
        outcome = m.fresh.length ? "new" : "quiet";
        seeded.current = true;
        // A redraw only when the rows or the gaps changed: a quiet poll leaves the 500 rows alone.
        if (first) show(true);
        else if (!holdingRef.current) {
          if (all.current !== shown.current || gapsKey(allGaps.current) !== shownGaps.current) show(false);
        }
        else if (m.fresh.length) setHeld((n) => Math.min(n + m.fresh.length, LIVE_ROWS));
        setError(null);
        setStatus("live");
      } catch (e) {
        if (!live) return;
        outcome = "error";
        setError(e instanceof Error ? e.message : String(e));
      }
      const next = afterPoll(pace, outcome, Date.now());
      if ("stop" in next) {
        setRunning(false);
        setStatus(next.stop === "quiet" ? "stopped" : "watching");
        return;
      }
      pace = next;
      setDelay(next.delay);
      timer = setTimeout(tick, next.delay);
    };
    // Back from a hidden tab: a poll at once (it catches up from the newest row), the clocks from now.
    const onVisible = () => {
      if (document.visibilityState === "hidden" || !asleep) return;
      asleep = false;
      pace = startPace(Date.now());
      void tick();
    };
    document.addEventListener("visibilitychange", onVisible);
    void tick();
    return () => {
      live = false;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
    // `key` stands for the view; `state` is read through `view`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [on, key, running, show]);

  // Released: the rows that came meanwhile.
  useEffect(() => {
    if (!holding && on && all.current !== shown.current) show(false);
  }, [holding, on, show]);

  const hold = useCallback((reason: HoldReason, value: boolean) => {
    setReasons((r) => {
      if (r.has(reason) === value) return r;
      const next = new Set(r);
      if (value) next.add(reason);
      else next.delete(reason);
      return next;
    });
  }, []);

  return {
    rows,
    fresh,
    gaps,
    held,
    status,
    error,
    delay,
    holding,
    hold,
    showHeld: () => show(false),
    pause: () => {
      setRunning(false);
      setStatus("paused");
    },
    resume: () => {
      setRunning(true);
      setStatus("starting");
    },
  };
}

/**
 * Holds the tail while the newest rows are scrolled out of sight (the marker above the table has
 * gone off the top of the viewport; a table below the fold doesn't hold it), while the pointer
 * (a mouse, not a touch) is over the rows, and while the keyboard's focus is in them. Returns the
 * marker's ref and the rows' handlers.
 */
export function useHoldOnScrollAndHover(hold: (reason: HoldReason, on: boolean) => void) {
  const [marker, setMarker] = useState<HTMLElement | null>(null);
  useEffect(() => {
    if (!marker || typeof IntersectionObserver === "undefined") return;
    const io = new IntersectionObserver(([e]) => hold("scroll", !e.isIntersecting && e.boundingClientRect.top < (e.rootBounds?.top ?? 0)));
    io.observe(marker);
    return () => {
      io.disconnect();
      hold("scroll", false);
    };
  }, [marker, hold]);
  const handlers = useMemo(
    () => ({
      onPointerEnter: (e: PointerEvent) => e.pointerType === "mouse" && hold("hover", true),
      onPointerLeave: (e: PointerEvent) => e.pointerType === "mouse" && hold("hover", false),
      onFocus: () => hold("focus", true),
      onBlur: (e: FocusEvent) => {
        if (!(e.relatedTarget instanceof Node && e.currentTarget.contains(e.relatedTarget))) hold("focus", false);
      },
    }),
    [hold],
  );
  return { marker: setMarker, handlers };
}

/** What the bar's live region says: only Live's state, never its pace, so it speaks on a change. */
function stateText(tail: Pick<LiveTail<unknown>, "status" | "holding">): string {
  switch (tail.status) {
    case "starting":
      return "Starting";
    case "hidden":
      return "Waiting while the tab is hidden";
    case "paused":
      return "Paused";
    case "stopped":
      return "Stopped: nothing new for 15 minutes";
    case "watching":
      return "Paused after an hour. Still watching?";
    default:
      return tail.holding ? "Holding still while you read" : "Following";
  }
}

/** Above the live rows: what Live follows, its state and pace, what it costs, and the held rows. */
export function LiveBar<H>({ tail, tf }: { tail: LiveTail<H>; tf: string }) {
  const polling = tail.status === "live" || tail.status === "starting" || tail.status === "hidden";
  const following = tail.status === "live" && !tail.holding;
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-line px-5 py-2.5 text-[12px] text-muted" aria-label="Live">
      <span className="inline-flex items-center gap-1.5 text-fg">
        <i className={`size-1.5 rounded-full ${following ? "pulse-dot bg-accent" : "bg-subtle"}`} aria-hidden />
        Live
      </span>
      <span className="min-w-0">
        New documents by <span className="font-mono">{tf}</span>, newest first, the last {formatCount(LIVE_ROWS)} kept · <span aria-live="polite">{stateText(tail)}</span>
        {following && tail.delay > 0 && <span className="text-subtle"> · every {Math.max(1, Math.round(tail.delay / 1000))} s</span>}
      </span>
      <span className="text-[11px] text-subtle">Live keeps this cluster awake</span>
      <span className="ml-auto flex items-center gap-1.5">
        {tail.held > 0 && (
          <button type="button" onClick={tail.showHeld} className={`${btn} rise text-accent`}>
            <ArrowUp className="size-3.5" strokeWidth={1.5} /> {formatCount(tail.held)} new
          </button>
        )}
        {polling ? (
          <button type="button" onClick={tail.pause} className={btn} title="Stop reading the cluster until you resume">
            <Pause className="size-3.5" strokeWidth={1.5} /> Pause
          </button>
        ) : (
          <button type="button" onClick={tail.resume} className={btn} title="Read on from the newest row shown">
            <Play className="size-3.5" strokeWidth={1.5} /> Resume
          </button>
        )}
      </span>
    </div>
  );
}

/** A gap among the live rows: lines between two times a poll couldn't read in full (a burst past
 * its pages, or a long pause), with the range opened as ordinary Discover. */
export function GapRow({ gap, span, zone, onOpen }: { gap: LiveGap; span: number; zone: string; onOpen: (range: { gte: number; lt: number }) => void }) {
  const n = gap.count;
  return (
    <tr className="border-b border-line bg-panel-2/40">
      <td colSpan={span} className="px-4 py-1.5 font-sans text-[12px] text-muted">
        <span className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <span>
            Lines not shown{n !== null ? ` (${formatCount(n)}${n >= GAP_COUNT_MAX ? "+" : ""} in that range)` : ""} between <span className="font-mono text-fg">{localTime(gap.from, zone)}</span> and <span className="font-mono text-fg">{localTime(gap.to, zone)}</span>
          </span>
          <button type="button" onClick={() => onOpen({ gte: Math.floor(gap.from), lt: Math.floor(gap.to) + 1 })} className="text-accent hover:underline">
            Open in Discover
          </button>
        </span>
      </td>
    </tr>
  );
}
