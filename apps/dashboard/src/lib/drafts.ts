import { useCallback, useEffect, useState, type Dispatch, type SetStateAction } from "react";
import { LET_GO } from "./whose-tab";

/**
 * What a person typed and hasn't saved, kept for the tab's life by a key (Railway keeps staged
 * changes): a tab or an environment switched away and back finds it as it was. Memory only, never
 * storage, so a value typed here goes nowhere but its Save. It's one person's: gone when they sign
 * out or somebody else signs in (`whose-tab.ts`).
 */
const drafts = new Map<string, unknown>();
if (typeof window !== "undefined") window.addEventListener(LET_GO, () => drafts.clear());

/** `useState` whose value outlives the component, under `key`. */
export function useDraft<T>(key: string, initial: () => T): [T, Dispatch<SetStateAction<T>>] {
  const [value, setValue] = useState<T>(() => (drafts.has(key) ? (drafts.get(key) as T) : initial()));
  const set = useCallback<Dispatch<SetStateAction<T>>>(
    (next) => {
      // A value is kept at once: a state updater runs at the next render, which a form that
      // closes as it's saved (emptied, then unmounted) never has.
      if (typeof next !== "function") drafts.set(key, next);
      setValue((prev) => {
        const v = typeof next === "function" ? (next as (p: T) => T)(prev) : next;
        drafts.set(key, v);
        return v;
      });
    },
    [key],
  );
  return [value, set];
}

/** Put there by somebody else before its form is drawn: what a link asked for. */
export const putDraft = (key: string, value: unknown) => void drafts.set(key, value);

/** Drop every draft under `prefix`: what was typed has been saved, and a fresh form starts empty. */
export function forgetDrafts(prefix: string) {
  for (const k of [...drafts.keys()]) if (k.startsWith(prefix)) drafts.delete(k);
}

/** While `dirty`, closing or reloading the tab asks first (the browser's own words). */
export function useLeaveGuard(dirty: boolean) {
  useEffect(() => {
    if (!dirty) return;
    const ask = (e: BeforeUnloadEvent) => e.preventDefault();
    window.addEventListener("beforeunload", ask);
    return () => window.removeEventListener("beforeunload", ask);
  }, [dirty]);
}

const unsaved = new Set<string>();
const ask = (e: BeforeUnloadEvent) => e.preventDefault();
/** The same for a draft that outlives its page: closing the tab asks from any page, until what's under `key` is saved. */
export function useUnsaved(key: string, dirty: boolean) {
  useEffect(() => {
    if (dirty) unsaved.add(key);
    else unsaved.delete(key);
    if (unsaved.size) window.addEventListener("beforeunload", ask);
    else window.removeEventListener("beforeunload", ask);
  }, [key, dirty]);
}
