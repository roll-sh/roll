import { useState } from "react";
import { forgetDrafts, useDraft } from "@/lib/drafts";

const under = (cluster: string, form: string) => `search-new:${cluster}:${form}:`;
/**
 * `useState` for a form that makes something new: it's there again after Escape or another page, until the thing is
 * made (`forget`) or the tab is closed. `safe` takes out what's secret, which has to be typed again. Without a `form`,
 * as for changing something there is, nothing is kept.
 */
export function useTyped<T>(cluster: string, form: string | undefined, field: string, initial: () => T, safe: (now: T) => T = (now) => now) {
  const [kept, keep] = useDraft<{ is: T } | undefined>(under(cluster, form ?? "") + field, () => undefined);
  const [now, set] = useState<T>(() => (form && kept ? kept.is : initial()));
  return [now, (to: T) => (set(to), form && keep({ is: safe(to) }))] as const;
}
/** It's there now: the next one begins empty. */
export const forget = (cluster: string, form: string) => forgetDrafts(under(cluster, form));
