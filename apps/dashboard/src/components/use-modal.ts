import { useEffect, useRef, useState, type RefObject } from "react";

const FOCUSABLE = 'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

/**
 * A hand-rolled modal panel's keyboard (one without Base UI, so the page loads nothing more): while
 * it's mounted, focus moves into `panel` (unless a field in it took it) and Tab and Shift+Tab stay there, Escape calls `onClose`,
 * and focus goes back to what had it before. Keys from a dialog opened over it (a confirm) are that
 * dialog's.
 */
export function useModal(panel: RefObject<HTMLElement | null>, onClose: () => void) {
  const close = useRef(onClose);
  close.current = onClose;
  // Read as it first renders, before a field in it takes focus (`autoFocus` runs before effects).
  const [opener] = useState(() => (typeof document !== "undefined" && document.activeElement instanceof HTMLElement && document.activeElement !== document.body ? document.activeElement : null));
  useEffect(() => {
    if (!panel.current?.contains(document.activeElement)) panel.current?.focus({ preventScroll: true });
    const onKey = (e: KeyboardEvent) => {
      const el = panel.current;
      const inner = (e.target as Element | null)?.closest?.("[role=dialog],[role=alertdialog]");
      // A dialog that is the panel or holds it is this one; any other (a confirm over it, a popover in it) has its own keys.
      if (!el || (inner && inner !== el && !inner.contains(el))) return;
      if (e.key === "Escape" && !e.defaultPrevented) return close.current();
      if (e.key !== "Tab") return;
      // What Tab actually stops on: shown, and not inside something closed (`inert`, a shut menu).
      const all = [...el.querySelectorAll<HTMLElement>(FOCUSABLE)].filter((x) => x.getClientRects().length > 0 && !x.closest("[inert]"));
      if (!all.length) return e.preventDefault();
      const [first, last] = [all[0], all[all.length - 1]];
      const at = document.activeElement;
      if (e.shiftKey && (at === first || at === el || !el.contains(at))) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && (at === last || !el.contains(at))) {
        e.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      if (opener?.isConnected) opener.focus({ preventScroll: true });
    };
  }, [panel, opener]);
}
