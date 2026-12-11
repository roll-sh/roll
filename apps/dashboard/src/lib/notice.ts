import { useSyncExternalStore } from "react";
import { copyPlain } from "./clipboard";

/**
 * One short notice at a time for the whole dashboard (Linear's and Vercel's toast): what an action
 * from a menu or a row did or couldn't do, where there's no form to say it in. `NoticeHost` (in
 * AppShell) draws it; a new one replaces the last. The agents surface keeps its own (its undo
 * notice, `showInboxToast`).
 */
export interface Notice {
  text: string;
  /** Something failed: said as an alert, and it stays a little longer. */
  error?: boolean;
  action?: { label: string; run: () => void };
}

let now: (Notice & { key: number }) | null = null;
let key = 0;
const subs = new Set<() => void>();

export function showNotice(n: Notice | null) {
  now = n && { ...n, key: ++key };
  for (const f of subs) f();
}

/** What failed, in the page's words, then the error's own. */
export function noticeFailed(what: string, e: unknown) {
  showNotice({ text: `${what}: ${e instanceof Error ? e.message : String(e)}`, error: true });
}

/** Copies `text`; when the browser refused (or there's no clipboard), says so and how, rather than nothing. */
export function copyOrSay(text: string): Promise<boolean> {
  return copyPlain(text).then(
    () => true,
    () => (showNotice({ text: "Couldn't copy it: select the text and copy it yourself.", error: true }), false),
  );
}

export function useNotice() {
  return useSyncExternalStore(
    (f) => {
      subs.add(f);
      return () => void subs.delete(f);
    },
    () => now,
    () => null,
  );
}
