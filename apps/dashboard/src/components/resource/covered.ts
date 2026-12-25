import { useEffect, useLayoutEffect, useRef } from "react";
import { useHere } from "./here";

/** How long a value stays on screen. */
const SHOWN_MS = 20_000;
/** Covers the value that's on screen now, whichever page or part shows it. */
let cover: (() => void) | undefined;
/**
 * The rule every shown value keeps, also a password in an address: one at a time, and covered again
 * after twenty seconds, when the window loses focus, when the tab is hidden and when its page is left.
 */
export function useCovered(shown: unknown, hide: () => void) {
  const latest = useRef({ shown, hide });
  latest.current = { shown, hide };
  useHere(() => latest.current.hide());
  // One that came after they left isn't there when they come back.
  useLayoutEffect(() => {
    if (latest.current.shown) latest.current.hide();
  }, []);
  useEffect(() => {
    if (!shown) return;
    const go = () => latest.current.hide();
    const hidden = () => document.visibilityState === "hidden" && go();
    cover?.();
    cover = go;
    const timer = setTimeout(go, SHOWN_MS);
    window.addEventListener("blur", go);
    document.addEventListener("visibilitychange", hidden);
    return () => {
      if (cover === go) cover = undefined;
      clearTimeout(timer);
      window.removeEventListener("blur", go);
      document.removeEventListener("visibilitychange", hidden);
    };
  }, [shown]);
}
