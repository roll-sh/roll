import { flushSync } from "react-dom";

/**
 * Closes the form `from` is in. The focus goes back to the button that opened it, unless they're
 * somewhere else by now: without it, it lands on whatever comes next, which may be what deletes something.
 */
export function backTo(from: Element, close: () => void) {
  const form = from.closest("form"), place = from.closest(".ls-setting, .ls-folded, .bk-connect");
  const here = document.activeElement === document.body || !!form?.contains(document.activeElement);
  flushSync(close);
  if (here && !form?.isConnected) place?.querySelector<HTMLElement>(".ls-add, .bk-key > .rp-place")?.focus({ preventScroll: true });
}
