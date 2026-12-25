import { useSyncExternalStore } from "react";

/** A popup that's opened from wherever the project is shown, with what it was asked for. */
function opening<Asked extends object>(none: Asked) {
  let now: Asked & { open: boolean } = { ...none, open: false };
  const listeners = new Set<() => void>();
  const set = (to: typeof now) => {
    now = to;
    listeners.forEach((l) => l());
  };
  const get = () => now;
  const listen = (l: () => void) => (listeners.add(l), () => void listeners.delete(l));
  return { open: (asked: Asked) => set({ ...asked, open: true }), close: () => set({ ...now, open: false }), use: () => useSyncExternalStore(listen, get, get) };
}

/** `made`: that one is there, and nothing runs in it yet. `app`: asked for from that app's page, by its id. */
type Environment = { made?: string; app?: string };
export type Opened = Environment & { open: boolean };
const environment = opening<Environment>({});
/** A new environment for every app of the project that's open, or to begin with only for the one it's asked from. */
export const openEnvironment = (asked: Environment = {}) => environment.open({ made: undefined, app: undefined, ...asked });
export const closeEnvironment = environment.close;
export const useEnvironmentOpen = environment.use;

type Promoted = { /** Out of this one. */ from?: string; /** Into this one: Production where it isn't said. */ to?: string; /** Only this app, by its id. */ app?: string };
export type OpenedPromote = Promoted & { open: boolean };
const promote = opening<Promoted>({});
/** What runs in one environment, live in another. */
export const openPromote = promote.open;
export const closePromote = promote.close;
export const usePromoteOpen = promote.use;
