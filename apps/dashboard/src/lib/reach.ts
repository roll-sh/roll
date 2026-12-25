import { useSyncExternalStore } from "react";

/**
 * Whether rolld is answering (docs/dashboard-polish.md, "Failing"): every API client's requests go
 * through `reaching`, so a connection that fails (not running, the network) marks rolld unreachable
 * and any answer at all, even an error status, marks it back. Pages keep what they last loaded;
 * the shell says it once (`components/app-shell.tsx`), the way Linear shows it's offline.
 */
let since: number | null = null;
const listeners = new Set<() => void>();

function note(ok: boolean) {
  const next = ok ? null : (since ?? Date.now());
  if (next === since) return;
  since = next;
  for (const l of listeners) l();
}

const refusals = new Set<(url: string) => void>();
/** Told of every request rolld answers with a 403. */
export function subscribeRefused(reader: (url: string) => void) {
  refusals.add(reader);
  return () => void refusals.delete(reader);
}

/** `fetch(…)` as a client makes it, noting whether rolld answered. A browser's network failure is a `TypeError`. */
export async function reaching(request: Promise<Response>): Promise<Response> {
  try {
    const res = await request;
    note(true);
    if (res.status === 403) for (const l of refusals) l(res.url);
    return res;
  } catch (e) {
    if (e instanceof TypeError) note(false);
    throw e;
  }
}

/** When rolld stopped answering, or null while it answers. */
export function useUnreachableSince(): number | null {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => since,
    () => null,
  );
}
