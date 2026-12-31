import { useEffect, useRef, useState, type FocusEvent, type MouseEvent, type PointerEvent } from "react";

/**
 * Which product somebody is at. A mouse or the keyboard only has to get there, and a click goes to its
 * page. A finger has no such in-between, so its first tap is a look and the second one goes.
 */
export function usePick(onPick?: (slug: string) => void) {
  const [at, setAt] = useState<string | null>(null);
  const [tapped, setTapped] = useState<string | null>(null);
  const finger = useRef(false);

  const pick = (slug: string) => {
    setAt(slug);
    onPick?.(slug);
  };

  // Tapped anywhere else, it lets go.
  useEffect(() => {
    if (!tapped) return;
    const away = (e: globalThis.PointerEvent) => {
      if ((e.target as Element | null)?.closest?.("[data-pick]")) return;
      setTapped(null);
      setAt(null);
    };
    document.addEventListener("pointerdown", away);
    return () => document.removeEventListener("pointerdown", away);
  }, [tapped]);

  const link = (slug: string) => ({
    "data-pick": slug,
    onPointerEnter: (e: PointerEvent) => void (e.pointerType === "mouse" && pick(slug)),
    onPointerLeave: (e: PointerEvent) => void (e.pointerType === "mouse" && setAt(null)),
    onPointerDown: (e: PointerEvent) => void (finger.current = e.pointerType === "touch"),
    onKeyDown: () => void (finger.current = false),
    onFocus: (e: FocusEvent<HTMLElement>) => void (e.currentTarget.matches(":focus-visible") && !finger.current && pick(slug)),
    onBlur: () => void (finger.current || setAt(null)),
    onClick: (e: MouseEvent) => {
      if (!finger.current || tapped === slug) return;
      e.preventDefault();
      setTapped(slug);
      pick(slug);
    },
  });
  return { at, tapped, link };
}
