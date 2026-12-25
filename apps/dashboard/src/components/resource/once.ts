import { showNotice } from "@/lib/notice";

/** What's shown once and never again: a key, a password, a signing secret. A new place for one is called `…-once`, or gets its class in here. */
const ONCE = '[class*="-once"], .fl-made, .se-fresh, .bk-code small[data-now]';
let warned = -Infinity;
/** Whether an Escape would lose one of them. The first says so instead of closing; another within a few seconds goes on. */
export function losesOnce(e: KeyboardEvent, within: Element | null) {
  if (e.timeStamp - warned < 6000 || !within?.querySelector(ONCE)) return false;
  warned = e.timeStamp;
  showNotice({ text: "This is shown only once. Copy it, or press Escape again to leave" });
  return true;
}
