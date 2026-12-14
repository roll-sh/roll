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
