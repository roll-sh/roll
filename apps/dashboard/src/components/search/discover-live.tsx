import { useCallback, useEffect, useRef, useState } from "react";
import { type DiscoverState } from "@/lib/search-discover";
import { addGap, afterPoll, hitKey, keepGaps, LIVE_ROWS, mergeTail, pollTail, recountGaps, startPace, type ShownGap, type TailHit, type TailPace } from "@/lib/search-tail";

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
