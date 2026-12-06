/**
 * The clipboard for roll secrets' pages: a copied value is cleared `CLIPBOARD_MS` later
 * (1Password's 90 seconds), or when the page has the focus again after that, wherever it was copied (a reveal, a TOTP code, a share, a token or a
 * signing secret just made). No imports: the public share page uses it without the dashboard's
 * shell. Every copy on those pages goes through here (`secrets-clipboard.test.ts` holds them to
 * it): `copySecret` for a value, `copyText` for what isn't one (a `${env.KEY}` reference).
 */

/** How long a copied value stays on the clipboard (1Password's 90 seconds). */
export const CLIPBOARD_MS = 90_000;
/** The copied value still to clear: a later copy of a value takes over. */
let pending: (() => void) | null = null;

/**
 * Copies a value and clears the clipboard `CLIPBOARD_MS` later. A browser lets a page write the
 * clipboard only while it has the focus, so when the time comes with roll in the background (the
 * value pasted into a terminal), the clear waits for the page to have the focus again and runs then.
 * It's left alone when something else is known to be there: a copy made in the page since, or other
 * text read back where the browser already lets roll read the clipboard (never a prompt for it).
 * `value` may be a promise (a value still being fetched): where the browser takes one, the copy
 * keeps the click's permission while it loads (Safari drops it across an `await`). Rejects where
 * there's no clipboard (a page that isn't https) or the browser refused.
 */
export async function copySecret(value: string | Promise<string>): Promise<void> {
  const copied = await write(value);
  pending?.();
  const due = Date.now() + CLIPBOARD_MS;
  let done = false;
  const stop = () => {
    done = true;
    clearTimeout(timer);
    window.removeEventListener("focus", tryNow);
    document.removeEventListener("visibilitychange", tryNow);
    document.removeEventListener("copy", stop);
    if (pending === stop) pending = null;
  };
  async function attempt() {
    if (done || Date.now() < due || document.visibilityState === "hidden" || !document.hasFocus()) return;
    const now = await readBack();
    if (done) return;
    if (now !== null && now !== copied) return stop();
    try {
      await navigator.clipboard.writeText("");
      stop();
    } catch {
      // Lost the focus in between: the next return tries again.
    }
  }
  function tryNow() {
    void attempt();
  }
  const timer = setTimeout(tryNow, CLIPBOARD_MS);
  window.addEventListener("focus", tryNow);
  document.addEventListener("visibilitychange", tryNow);
  // A copy in the page since (some other text): clearing would wipe that.
  document.addEventListener("copy", stop);
  pending = stop;
}

/** Writes the value, a pending one through a `ClipboardItem` where there is one; resolves to what was written. */
async function write(value: string | Promise<string>): Promise<string> {
  if (!navigator.clipboard) throw new Error("no clipboard");
  if (typeof value !== "string" && typeof ClipboardItem !== "undefined" && navigator.clipboard.write) {
    await navigator.clipboard.write([new ClipboardItem({ "text/plain": value.then((v) => new Blob([v], { type: "text/plain" })) })]);
    return value;
  }
  const v = await value;
  await navigator.clipboard.writeText(v);
  return v;
}

/** What the clipboard holds, where the browser already lets the page read it; null where it doesn't (never asks). */
async function readBack(): Promise<string | null> {
  try {
    const p = await navigator.permissions?.query({ name: "clipboard-read" as PermissionName });
    return p?.state === "granted" ? await navigator.clipboard.readText() : null;
  } catch {
    return null;
  }
}

/** Copies text that isn't a value (nothing to clear). Rejects where there's no clipboard. */
export function copyText(text: string): Promise<void> {
  return navigator.clipboard ? navigator.clipboard.writeText(text) : Promise.reject(new Error("no clipboard"));
}

/**
 * Copies plain text (a command, a URL, a DNS value, a connection line): the Clipboard API where
 * the page may use it, a selection and `copy` otherwise, so a roll served over plain http (its LAN
 * or preview address) still copies. Resolves once it's copied, rejects if neither worked, so a
 * "Copied" in `.then` is never shown for nothing. `within`: where the selection's field goes, so
 * focus stays inside an open popup. Never for a value roll secrets shows: that one is cleared later
 * (`copySecret`), which only the Clipboard API can do.
 */
export async function copyPlain(text: string, within: HTMLElement | null = null): Promise<void> {
  // Browsers give a page the Clipboard API only in a secure context.
  if (navigator.clipboard) {
    try {
      return await navigator.clipboard.writeText(text);
    } catch {
      // No permission, or the click is too long ago: the selection below may still work.
    }
  }
  const back = document.activeElement as HTMLElement | null;
  const area = document.createElement("textarea");
  area.value = text;
  area.readOnly = true;
  area.style.cssText = "position:fixed;top:0;left:0;opacity:0";
  (within ?? document.body).append(area);
  area.select();
  let ok = false;
  try {
    ok = document.execCommand("copy");
  } catch {
    ok = false;
  }
  area.remove();
  back?.focus?.();
  if (!ok) throw new Error("Your browser didn't let roll copy.");
}
