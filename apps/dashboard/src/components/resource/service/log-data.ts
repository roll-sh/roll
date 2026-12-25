import { useCallback, useContext, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { appsApi, followLog, type LogLine } from "@/lib/apps-api";
import { Looking } from "@/lib/known";
import { splitFilter } from "@/lib/log-where";
import { fits, joined, type Kind, type Narrow } from "./log-model";

export type Ask = { id: string; env: string; kind: Exclude<Kind, "errors">; deploy?: string; instance?: string; narrow: Narrow; /** Looked for on the server, through all that's kept. */ find?: string; /** Up to this moment, and not live. */ end?: number };
export type Lines = {
  /** Oldest first; undefined until the first answer. Only here: never kept anywhere else. */
  lines?: LogLine[];
  live: boolean;
  /** The stream was lost and is asked for again. */
  lost: boolean;
  /** It was refused, so it isn't asked for again by itself. */
  stopped?: string;
  error?: Error;
  /** There are older ones. */
  older: boolean;
  asking: boolean;
};
const most = 5000;
const page = 500;
/** What a search goes back to: everything roll still has. */
const KEPT = 90 * 86_400_000;

/** Why a stream was refused, to somebody who watched it a moment ago. */
export const refused = (status: number) => (status === 401 ? "You're signed out, so nothing new comes in." : status === 403 ? "You can't follow this any more." : "This isn't there any more.");

/** The lines somebody asks for: live, or read back from what's kept. Nothing is asked while nobody looks. */
export function useLines(ask: Ask) {
  const look = useContext(Looking);
  const on = useSyncExternalStore(look.subscribe, () => look.now, () => false);
  const [state, set] = useState<Lines>({ live: false, lost: false, older: false, asking: true });
  const [n, again] = useState(0);
  const key = JSON.stringify(ask);
  const at = useRef("");
  /** What was read back, before what the stream brings. */
  const past = useRef<LogLine[]>([]);
  const all = useRef<LogLine[]>([]);

  useEffect(() => {
    if (!on) return;
    const { id, env, kind, deploy, instance, narrow, find, end } = JSON.parse(key) as Ask;
    // Another question: what's on screen isn't its answer. The same one again keeps its lines until the new ones are here.
    if (at.current !== key) {
      past.current = [];
      set({ live: false, lost: false, older: false, asking: true });
    }
    at.current = key;
    if (kind !== "build" && (find || end)) {
      let gone = false;
      readBack({ id, env, kind, deploy, instance, narrow, find, end })
        .then(({ lines, truncated }) => {
          if (gone) return;
          all.current = past.current = lines;
          set({ lines, live: false, lost: false, older: truncated || lines.length >= page, asking: false });
        })
        .catch((error: Error) => !gone && set((was) => ({ ...was, error, asking: false })));
      return () => void (gone = true);
    }
    let drawing = 0;
    let fresh: LogLine[] = [];
    let gone = false;
    // A build is all in its stream. The rest is in there only while it's new, so it's read back too.
    let read = kind === "build";
    const draw = () => {
      drawing = 0;
      const lines = (all.current = joined(past.current, fresh));
      if (lines.length || read) set((was) => ({ ...was, lines, asking: false, error: undefined }));
    };
    const soon = () => (drawing ||= window.setTimeout(draw, 32));
    if (!read)
      readBack({ id, env, kind, deploy, instance, narrow }).then(
        ({ lines, truncated }) => {
          if (gone) return;
          read = true;
          past.current = joined(lines, past.current);
          set((was) => ({ ...was, older: truncated || lines.length >= page }));
          draw();
        },
        (error: Error) => !gone && set((was) => ({ ...was, error, asking: false })),
      );
    const stop = followLog(kind === "build" ? { build: { service: id, env, deployment: deploy! } } : { runtime: { service: id, env, http: kind === "requests", narrow: { instance, deployment: deploy, stream: narrow.stream, level: narrow.level } } }, {
      tail: kind === "build" ? 5000 : page,
      onOpen: (live) => {
        set((was) => ({ ...was, live, lost: !live, stopped: undefined }));
        // Nothing may come for a long time: an empty log is an answer too.
        if (live) setTimeout(soon, 250);
      },
      onStopped: (status) => set((was) => ({ ...was, live: false, lost: false, stopped: refused(status) })),
      onReset: () => void (fresh = []),
      onLine: (l) => {
        if (!fits(narrow, l)) return;
        fresh.push(l);
        if (fresh.length > most) fresh.splice(0, fresh.length - most);
        soon();
      },
      onEnd: () => {
        soon();
        set((was) => ({ ...was, live: false, lost: false }));
      },
    });
    return () => {
      gone = true;
      stop();
      clearTimeout(drawing);
    };
  }, [key, on, n]);

  /** The ones before the oldest on screen. */
  const earlier = useCallback(async () => {
    const asked = at.current;
    const { find, ...rest } = JSON.parse(asked) as Ask;
    const oldest = all.current[0]?.t;
    if (!oldest) return;
    set((was) => ({ ...was, asking: true }));
    try {
      const { lines, truncated } = await readBack({ ...rest, find, end: oldest });
      if (at.current !== asked) return;
      past.current = joined(lines, past.current);
      const now = (all.current = joined(lines, all.current));
      set((was) => ({ ...was, lines: now, older: truncated || lines.length >= page, asking: false }));
    } catch (error) {
      if (at.current === asked) set((was) => ({ ...was, error: error as Error, asking: false }));
    }
  }, []);
  return { ...state, earlier, again: useCallback(() => again((x) => x + 1), []) };
}

function readBack({ id, env, kind, deploy, instance, narrow, find, end }: Ask) {
  const { words, where } = splitFilter(find ?? "");
  return appsApi.readLogs(id, env, { http: kind === "requests", deployment: deploy, instance, ...narrow, q: words || undefined, where: where || undefined, before: end, since: find ? Date.now() - KEPT : undefined, tail: page });
}
