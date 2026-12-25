import { useSyncExternalStore } from "react";
import { copyPlain } from "./clipboard";
import { subscribeToken } from "./code-token";
import { errorText, inWords } from "./error-text";
import { lookAgain, looks, NoAnswer } from "./in-time";
import { Meanwhile } from "./only-mine";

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
  /** It's being done: it stays, without a way to dismiss it, until another notice takes its place. */
  busy?: boolean;
  /** Nobody would hear of it again: it stays until it's dismissed, and comes back after another one. */
  stays?: boolean;
}

type Shown = Notice & { key: number };
let now: Shown | null = null;
let key = 0;
const subs = new Set<() => void>();
/** Those that stay and had to make room. */
let waiting: Shown[] = [];

export function showNotice(n: Notice | null) {
  if (n && now?.stays) waiting.push(now);
  now = n ? { ...n, key: ++key } : (waiting.pop() ?? null);
  for (const f of subs) f();
}
let hosts = 0;
/** A page draws them (`NoticeHost`), until what this returns is called. */
export function drawsNotices() {
  hosts++;
  return () => void hosts--;
}
/** A failure nobody may miss: where nothing draws notices (a public page), in the browser's own box. */
export const sayFailed = (text: string) => (hosts ? showNotice({ text, error: true }) : window.alert(text));
/** What was just said isn't so any more. One that stays has nothing to do with that. */
export function noticeOver() {
  if (now && !now.stays) showNotice(null);
}
// They're about what one person did, so they aren't the next one's to read or to press.
subscribeToken(() => {
  waiting = [];
  if (now) showNotice(null);
});

/** What failed, in the page's words, then the error's own. Where nobody knows whether it did, that, and another look. */
export function noticeFailed(what: string, e: unknown) {
  if (e instanceof Meanwhile || (e instanceof NoAnswer && !e.reads)) return showNotice({ text: e.message, error: true, action: looks.size ? { label: "Look again", run: lookAgain } : undefined });
  showNotice({ text: `${what}: ${inWords(errorText(e))}`, error: true });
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
