import { useCallback, useEffect, useRef, useState } from "react";
import { accessApi, type AuditEvent } from "@/lib/access-api";
import { isWork, SPANS, type Span } from "@/lib/access-lanes";
import { subscribeToken } from "@/lib/code-token";
import { ifMine } from "./use-access";

/** What one read of the log brings at most, and how many reads a window is worth. */
const PAGE = 1000;
const PAGES = 4;
/** A row can be written a little after it happened, behind one that's already here. */
const LATE = 60_000;

/**
 * What the connections did within a window, newest first, kept current. The window is read once;
 * from then on only what's new is. `from`: how far back it was read, later than the window's start
 * where there's more than a page can hold.
 */
export function useWork(span: Span, every = 10_000) {
  const all = useRef(new Map<string, AuditEvent>());
  /** From when on every row is here. */
  const reached = useRef<number | null>(null);
  /** There's more than a page can hold: it goes no further back. */
  const full = useRef(false);
  const [state, setState] = useState<{ rows: AuditEvent[]; from: number; to: number; span: Span } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const run = useRef(0);

  const refresh = useCallback(async () => {
    const mine = ++run.current;
    const to = Date.now();
    const start = to - SPANS[span].ms;
    const read = async (since: number, before?: number) => {
      const rows = (await ifMine(() => accessApi.audit({ since, before, limit: PAGE }))) ?? [];
      for (const e of rows) if (isWork(e)) all.current.set(e.id, e);
      return rows;
    };
    try {
      if (reached.current !== null) {
        const newest = Math.max(reached.current, ...[...all.current.values()].map((e) => e.at));
        // Away for so long that one read doesn't reach what's here: what's before it is read below.
        const rows = await read(newest - LATE);
        if (rows.length === PAGE) reached.current = rows.at(-1)!.at;
      }
      if (reached.current === null || (reached.current > start && !full.current)) {
        let before = reached.current ?? undefined;
        let from = start;
        for (let i = 0; i < PAGES; i++) {
          const rows = await read(start, before);
          if (mine !== run.current) return;
          if (rows.length < PAGE) break;
          before = rows.at(-1)!.at;
          if (i === PAGES - 1) {
            from = before;
            full.current = true;
          }
        }
        reached.current = from;
      }
      if (mine !== run.current) return;
      const rows = [...all.current.values()].filter((e) => e.at >= start).sort((a, b) => b.at - a.at);
      setState({ rows, from: Math.max(start, reached.current), to, span });
      setError(null);
    } catch (e) {
      if (mine === run.current) setError(e instanceof Error ? e.message : String(e));
    }
  }, [span]);

  useEffect(() => {
    let on = true;
    let timer: ReturnType<typeof setTimeout>;
    const loop = async () => {
      if (document.visibilityState === "visible") await refresh();
      if (on) timer = setTimeout(loop, every);
    };
    void loop();
    const off = subscribeToken(() => {
      all.current.clear();
      reached.current = null;
      full.current = false;
      void refresh();
    });
    return () => {
      on = false;
      run.current++;
      clearTimeout(timer);
      off();
    };
  }, [refresh, every]);

  return { data: state, error, refresh };
}
