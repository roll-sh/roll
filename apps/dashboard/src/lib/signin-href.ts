import { useLocation } from "@tanstack/react-router";

/** "Sign in" that comes back here (GitHub's): `/signin?return_to=` this page, read from the router so
 *  the server-rendered link is right too. `safeReturn` keeps it on this site. */
export function useSigninHref(): string {
  const here = useLocation({ select: (l) => `${l.pathname}${l.searchStr ?? ""}` });
  return here && here !== "/" ? `/signin?return_to=${encodeURIComponent(here)}` : "/signin";
}
