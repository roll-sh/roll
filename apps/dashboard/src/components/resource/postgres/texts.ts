import { useCallback, useEffect, useRef, useState } from "react";
import { api, ApiError } from "@/lib/roll-api";
import { runTexts, slowTexts, type Text } from "./queries";
import { sleeping } from "./run";

export const COUNTS = "pg_stat_statements";
/** A branch counts its queries once that extension is made in it. */
export const uncounted = (e: unknown) => e instanceof ApiError && e.status === 409 && e.message.includes(COUNTS);

type Said<T> = { texts: ReadonlyMap<string, T>; /** The server left them out: this person may not. */ hidden: boolean };
export async function slowSaid(endpoint: string): Promise<Said<Text>> {
  try {
    const answer = await api.slowQueries(endpoint, true);
    return { texts: slowTexts(answer), hidden: answer.text_hidden };
  } catch (e) {
    if (uncounted(e)) return { texts: new Map(), hidden: false };
    throw e;
  }
}
export async function runSaid(endpoint: string): Promise<Said<Text | null>> {
  const answer = await api.activity(endpoint, true);
  return { texts: runTexts(answer), hidden: answer.text_hidden };
}

/**
 * What the statements of a compute say, apart from their numbers. An app's values can be in there, in a slow
 * one too: Postgres keeps those of a view, a default or a comment, and any when it dropped a query while it ran.
 * So every answer is recorded as opened, and it lives here only.
 */
export function useTexts<T>(endpoint: string | undefined, read: (endpoint: string) => Promise<Said<T>>) {
  // Each with the compute it's about, so another branch starts without them.
  const [heard, set] = useState<Said<T> & { of: string }>();
  const [asking, setAsking] = useState<string>();
  const [failed, fail] = useState<{ of: string; error: Error }>();
  const turn = useRef(0);
  const ask = useCallback(async () => {
    if (!endpoint) return;
    const mine = ++turn.current;
    setAsking(endpoint);
    const [said] = await Promise.allSettled([read(endpoint)]);
    if (mine !== turn.current) return;
    setAsking(undefined);
    // One that sleeps has nothing wrong with it. It's asked again once its numbers were read.
    if (said.status === "rejected") return fail(sleeping(said.reason) ? undefined : { of: endpoint, error: said.reason as Error });
    fail(undefined);
    set({ ...said.value, of: endpoint });
  }, [endpoint, read]);
  const mine = heard?.of === endpoint ? heard : undefined;
  return { texts: mine?.texts, hidden: !!mine?.hidden, asking: !!endpoint && asking === endpoint, error: failed?.of === endpoint ? failed?.error : undefined, ask };
}
export type Texts = Omit<ReturnType<typeof useTexts<unknown>>, "texts">;

/** Asks when some are missing, once for each time their numbers were read (`at`). */
export function useMissing({ asking, error, ask }: Texts, missing: boolean, at: number) {
  const tried = useRef<{ ask: Texts["ask"]; at: number }>(undefined);
  useEffect(() => {
    if (!missing || asking || error || (tried.current?.ask === ask && tried.current.at === at)) return;
    tried.current = { ask, at };
    void ask();
  }, [missing, asking, error, ask, at]);
}
