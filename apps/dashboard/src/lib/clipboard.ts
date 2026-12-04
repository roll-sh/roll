/**
 * The clipboard for roll secrets' pages: a copied value is cleared `CLIPBOARD_MS` later
 * (1Password's 90 seconds), wherever it was copied (a reveal, a TOTP code, a share, a token or a
 * signing secret just made). No imports: the public share page uses it without the dashboard's
 * shell. Every copy on those pages goes through here (`secrets-clipboard.test.ts` holds them to
 * it): `copySecret` for a value, `copyText` for what isn't one (a `${env.KEY}` reference).
 */

/** How long a copied value stays on the clipboard (1Password's 90 seconds). */
export const CLIPBOARD_MS = 90_000;
let clearing: (() => void) | null = null;

/**
 * Copies a value and clears the clipboard `CLIPBOARD_MS` later, unless something else may have
 * been copied since (the window lost focus, or a copy happened in the page): clearing would wipe
 * that instead. A later copy of a value takes over the timer. Rejects where there's no clipboard
 * (a page that isn't https).
 */
export async function copySecret(value: string): Promise<void> {
  await copyText(value);
  clearing?.();
  let moved = false;
  const mark = () => {
    moved = true;
  };
  const stop = () => {
    clearTimeout(timer);
    window.removeEventListener("blur", mark);
    document.removeEventListener("copy", mark);
    clearing = null;
  };
  const timer = setTimeout(() => {
    stop();
    if (!moved && document.hasFocus()) navigator.clipboard?.writeText("").catch(() => {});
  }, CLIPBOARD_MS);
  window.addEventListener("blur", mark);
  document.addEventListener("copy", mark);
  clearing = stop;
}

/** Copies text that isn't a value (nothing to clear). Rejects where there's no clipboard. */
export function copyText(text: string): Promise<void> {
  return navigator.clipboard ? navigator.clipboard.writeText(text) : Promise.reject(new Error("no clipboard"));
}
