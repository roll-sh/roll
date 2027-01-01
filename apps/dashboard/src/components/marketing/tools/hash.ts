import { useEffect, useRef } from "react";

/**
 * Keeps a tool's settings in the address after the #, which browsers never send to a server, so a link
 * brings somebody else to the same answer. Only for what may be seen: never a token, a key or a .env.
 * `read` gets what the address had when the page opened.
 */
export function useHash(state: Record<string, string>, read: (was: URLSearchParams) => void) {
  const told = useRef(false);
  const first = useRef(read);
  useEffect(() => {
    const s = window.location.hash.slice(1);
    if (s.includes("=")) first.current(new URLSearchParams(s));
  }, []);
  const s = new URLSearchParams(state).toString();
  useEffect(() => {
    // The page as it opened needs no address of its own.
    if (!told.current) {
      told.current = true;
      return;
    }
    const wait = setTimeout(() => {
      // Past the router, which would load the page again for it.
      History.prototype.replaceState.call(window.history, window.history.state, "", `${window.location.pathname}${window.location.search}#${s}`);
    }, 300);
    return () => clearTimeout(wait);
  }, [s]);
}
