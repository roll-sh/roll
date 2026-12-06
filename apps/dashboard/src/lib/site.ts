import { useSyncExternalStore } from "react";

const never = () => () => {};

/**
 * This install's own address as people reach it (`roll.sh` on roll's cloud, the server's name when
 * self-hosted): the dashboard serves repositories' public pages itself, so it's the page's host.
 * The server renders roll's own name; the browser its real one, with no flash on a client mount.
 */
export function useSiteHost(): string {
  return useSyncExternalStore(
    never,
    () => window.location.host,
    () => "roll.sh",
  );
}
