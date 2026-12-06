import { useCallback, useState } from "react";
import { useMarkActions } from "./mark-state";

/** Run a control-plane action with every mark reflecting it: deploying → success | error. */
export function useAction(refresh: () => Promise<unknown>) {
  const { play, setState } = useMarkActions();
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const run = useCallback(
    async <T>(key: string, fn: () => Promise<T>): Promise<T | undefined> => {
      setBusy(key);
      setError(null);
      setState("deploying");
      try {
        const out = await fn();
        play([["success", 1400]]);
        await refresh();
        return out;
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
        play([["error", 1600]]);
        return undefined;
      } finally {
        setBusy(null);
      }
    },
    [play, refresh, setState],
  );

  return { busy, error, setError, run };
}
