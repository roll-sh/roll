import { useSyncExternalStore } from "react";

/**
 * A project's environments as this browser last saw them (the canvas's Secrets card, the secrets
 * page), for ⌘K: it fetches nothing to search, and the workspace store doesn't hold them. Kept in
 * localStorage, so the first ⌘K of a visit finds them too. A name renamed since is set right the
 * next time either page loads; the secrets page says so if one has gone.
 */
export interface KnownEnv {
  slug: string;
  name: string;
}
type Known = Readonly<Record<string, readonly KnownEnv[]>>;

const KEY = "roll.known-envs";
const EMPTY: Known = {};
let known: Known | null = null;
const listeners = new Set<() => void>();

function read(): Known {
  if (known) return known;
  try {
    const raw = JSON.parse(window.localStorage.getItem(KEY) ?? "{}");
    known = raw && typeof raw === "object" ? (raw as Known) : EMPTY;
  } catch {
    known = EMPTY;
  }
  return known;
}

/** What a page just read of `project`'s standard environments, in their order. */
export function rememberEnvs(project: string, envs: readonly KnownEnv[]) {
  const next = envs.map(({ slug, name }) => ({ slug, name }));
  const all = read();
  if (JSON.stringify(all[project] ?? null) === JSON.stringify(next)) return;
  known = { ...all, [project]: next };
  try {
    window.localStorage.setItem(KEY, JSON.stringify(known));
  } catch {
    // Storage full or blocked: ⌘K still has them for this visit.
  }
  for (const l of listeners) l();
}

export function useKnownEnvs(): Known {
  return useSyncExternalStore(
    (l) => (listeners.add(l), () => listeners.delete(l)),
    read,
    () => EMPTY,
  );
}
