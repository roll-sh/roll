/** The files a large diff's page left for later (`lib/diff-later.ts`), read once they're wanted. */

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { FileDiff } from "@/lib/code-api";
import type { DiffFile } from "@/lib/diff-later";

export interface Rest {
  /** `in`: every file is here. */
  state: "in" | "later" | "reading" | "failed";
  /** Read them, once: a read that failed starts again only with `again` (the person's Try again). */
  ask: (again?: boolean) => void;
}

/**
 * `files` with what's been read since in place of the ones left for later. `read` answers the whole
 * diff again; it's asked at the first scroll, or before it by whatever needs a file that isn't here
 * (`ask`: a file near the screen, find, a link).
 */
export function useRest(files: DiffFile[], read?: () => Promise<FileDiff[]>): { files: DiffFile[]; rest: Rest } {
  // Each with the fingerprint it was left with: a file that changed since is left for later again.
  const [got, setGot] = useState<ReadonlyMap<string, { print: string; file: DiffFile }>>(() => new Map());
  const [phase, setPhase] = useState<"idle" | "reading" | "failed">("idle");
  const shown = useMemo(() => {
    if (!files.some((f) => f.later)) return files;
    return files.map((f) => {
      const g = f.later && got.get(f.path);
      return g && g.print === f.later?.print ? g.file : f;
    });
  }, [files, got]);
  const later = useMemo(() => shown.some((f) => f.later), [shown]);

  const now = useRef({ shown, later, phase, read });
  now.current = { shown, later, phase, read };
  const busy = useRef(false);
  const ask = useCallback((again = false) => {
    const { shown, later, phase, read } = now.current;
    if (!later || !read || busy.current || (phase === "failed" && !again)) return;
    busy.current = true;
    setPhase("reading");
    read()
      .then(
        (all) => {
          const by = new Map(all.map((f) => [f.path, f]));
          setGot((was) => {
            const next = new Map(was);
            // One the answer hasn't (it can't differ, unless the server left it out): "Load diff".
            for (const f of shown) if (f.later) next.set(f.path, { print: f.later.print, file: by.get(f.path) ?? { ...f, later: undefined } });
            return next;
          });
          setPhase("idle");
        },
        () => setPhase("failed"),
      )
      .finally(() => {
        busy.current = false;
      });
  }, []);

  // Another diff, or this one read again: one that failed may be asked for again.
  useEffect(() => setPhase((p) => (p === "failed" ? "idle" : p)), [files]);
  useEffect(() => {
    if (!later) return;
    const go = () => ask();
    window.addEventListener("scroll", go, { capture: true, passive: true, once: true });
    return () => window.removeEventListener("scroll", go, { capture: true });
  }, [files, later, ask]);

  const state = !later ? "in" : phase === "idle" ? "later" : phase;
  return { files: shown, rest: useMemo(() => ({ state, ask }), [state, ask]) };
}
