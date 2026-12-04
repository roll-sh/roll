import { ArrowUp, Pause, Play } from "lucide-react";
import { type PointerEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { formatCount } from "@/lib/search-api";
import type { DiscoverState } from "@/lib/search-discover";
import { afterPoll, hitKey, LIVE_ROWS, mergeTail, newestTime, startPace, tailBody, type TailHit, type TailPace } from "@/lib/search-tail";
import { btn } from "../ui";

/** Why the rows hold still: the pointer is on them, the newest are scrolled away, a document is
 * open, or the viewer paused. */
export type HoldReason = "hover" | "scroll" | "open" | "paused";

export interface LiveTail<H> {
  /** The rows shown, newest first. */
  rows: H[];
  /** Rows that came with the last update (they rise in). */
  fresh: Set<string>;
  /** New rows held back while the view holds still. */
  held: number;
  status: "starting" | "live" | "hidden" | "stopped";
  error: string | null;
  /** The next poll's delay. */
  delay: number;
  holding: boolean;
  /** The viewer's own pause (the bar's button). */
  paused: boolean;
  hold: (reason: HoldReason, on: boolean) => void;
  /** Shows the held rows now (the button), whatever holds the view. */
  showHeld: () => void;
  /** Starts again after Live stopped. */
  restart: () => void;
}

/**
 * Live mode's loop (`lib/search-tail.ts` decides each poll's body and pace): polls while `on` and
 * the tab is visible, keeps at most [`LIVE_ROWS`], and holds the shown rows still while anything
 * holds the view (new ones are counted, shown on release). A view change starts over.
 */
export function useLiveTail<H extends TailHit>({
  on,
  state,
  tf,
  nanos,
  search,
}: {
  on: boolean;
  state: Pick<DiscoverState, "view" | "query" | "filters" | "range">;
  tf: string | null;
  nanos: boolean;
  /** One `_search` of the view (Discover's own request path). */
  search: (body: Record<string, unknown>) => Promise<H[]>;
}): LiveTail<H> {
  const [rows, setRows] = useState<H[]>([]);
  const [fresh, setFresh] = useState<Set<string>>(() => new Set());
  const [held, setHeld] = useState(0);
  const [status, setStatus] = useState<LiveTail<H>["status"]>("starting");
  const [error, setError] = useState<string | null>(null);
  const [delay, setDelay] = useState(0);
  const [reasons, setReasons] = useState<ReadonlySet<HoldReason>>(() => new Set());
  const [round, setRound] = useState(0);
  const all = useRef<H[]>([]);
  const shown = useRef<H[]>([]);
  const holding = reasons.size > 0;
  const holdingRef = useRef(holding);
  holdingRef.current = holding;
  const searchRef = useRef(search);
  searchRef.current = search;

  const show = useCallback((first: boolean) => {
    const before = new Set(shown.current.map(hitKey));
    shown.current = all.current;
    setRows(all.current);
    setFresh(first ? new Set() : new Set(all.current.map(hitKey).filter((k) => !before.has(k))));
    setHeld(0);
  }, []);

  // What a poll reads, as one key: any change starts over.
  const key = JSON.stringify([state.view, state.query, state.filters, state.range, tf, nanos]);
  const view = useRef(state);
  view.current = state;

  useEffect(() => {
    if (!on || !tf) return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let asleep = false;
    let first = true;
    all.current = [];
    shown.current = [];
    setRows([]);
    setFresh(new Set());
    setHeld(0);
    setError(null);
    setStatus("starting");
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
        const got = await searchRef.current(tailBody(view.current, tf, newestTime(all.current, tf), nanos));
        if (!live) return;
        const m = mergeTail(all.current, got, tf, LIVE_ROWS);
        all.current = m.rows;
        outcome = m.fresh.length ? "new" : "quiet";
        if (first || !holdingRef.current) show(first);
        else if (m.fresh.length) setHeld((n) => Math.min(n + m.fresh.length, LIVE_ROWS));
        first = false;
        setError(null);
        setStatus("live");
      } catch (e) {
        if (!live) return;
        outcome = "error";
        setError(e instanceof Error ? e.message : String(e));
      }
      const next = afterPoll(pace, outcome, Date.now());
      if (!next) {
        setStatus("stopped");
        return;
      }
      pace = next;
      setDelay(next.delay);
      timer = setTimeout(tick, next.delay);
    };
    // Back from a hidden tab: a poll at once, the idle clock from now.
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
  }, [on, key, round, show]);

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
    held,
    status,
    error,
    delay,
    holding,
    paused: reasons.has("paused"),
    hold,
    showHeld: () => show(false),
    restart: () => setRound((n) => n + 1),
  };
}

/**
 * Holds the tail while the newest rows are scrolled out of sight (the marker above the table has
 * gone off the top of the viewport; a table below the fold doesn't hold it) and while the pointer
 * (a mouse, not a touch) is over the rows. Returns the marker's ref and the rows' handlers.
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
    }),
    [hold],
  );
  return { marker: setMarker, handlers };
}

/** Above the live rows: what Live follows, its pace, and the held rows. */
export function LiveBar<H>({ tail, tf }: { tail: LiveTail<H>; tf: string }) {
  const secs = (ms: number) => `${(ms / 1000).toFixed(ms % 1000 ? 1 : 0)} s`;
  const state =
    tail.status === "stopped"
      ? "Stopped: nothing new for 15 minutes"
      : tail.status === "hidden"
        ? "Waiting while the tab is hidden"
        : tail.status === "starting"
          ? "Starting"
          : tail.paused
            ? "Paused"
            : tail.holding
              ? "Holding still while you read"
            : `Every ${secs(tail.delay || 1500)}`;
  return (
    <div className="flex flex-wrap items-center gap-3 border-b border-line px-5 py-2.5 text-[12px] text-muted" aria-label="Live">
      <span className="inline-flex items-center gap-1.5 text-fg">
        <i className={`size-1.5 rounded-full ${tail.status === "live" && !tail.holding ? "pulse-dot bg-accent" : "bg-subtle"}`} aria-hidden />
        Live
      </span>
      <span className="min-w-0 truncate">
        New documents by <span className="font-mono">{tf}</span>, newest first, the last {formatCount(LIVE_ROWS)} kept · <span aria-live="polite">{state}</span>
      </span>
      <span className="ml-auto flex items-center gap-1.5">
        {tail.held > 0 && (
          <button type="button" onClick={tail.showHeld} className={`${btn} rise text-accent`}>
            <ArrowUp className="size-3.5" strokeWidth={1.5} /> {formatCount(tail.held)} new
          </button>
        )}
        {tail.status === "stopped" ? (
          <button type="button" onClick={tail.restart} className={btn}>
            <Play className="size-3.5" strokeWidth={1.5} /> Follow again
          </button>
        ) : (
          <button type="button" onClick={() => tail.hold("paused", !tail.paused)} className={btn} aria-pressed={tail.paused}>
            {tail.paused ? <Play className="size-3.5" strokeWidth={1.5} /> : <Pause className="size-3.5" strokeWidth={1.5} />} {tail.paused ? "Resume" : "Pause"}
          </button>
        )}
      </span>
    </div>
  );
}
