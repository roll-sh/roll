import type { MoveStops } from "@roll/secrets/types";
import { moveStops } from "./secrets-api";

const listed = (names: readonly string[]) => (names.length < 2 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`);

type Stops = Pick<MoveStops, "stops" | "more">;
/** The app a key was made for, when it's in one's folder (`/services/svc_1`). */
export const appOf = (path: string) => /^\/services\/([^/]+)/.exec(path)?.[1];

/** What a move stops, as the question before it says it: "api in shop loses its login to cache." Nothing when nothing stops. `service`: an app's name. */
export function stopsSaid({ stops, more }: Stops, name: string, project: string, service: (id: string) => string | undefined): string {
  const who = [...new Set(stops.map((s) => service(appOf(s.path) ?? "") ?? s.key))];
  const named = who.length > 4 ? who.slice(0, 3) : who;
  const others = who.length - named.length + more;
  if (!who.length) return more ? `${more === 1 ? "Something" : `${more} things`} in ${project} that you can't see ${more === 1 ? "loses its" : "lose their"} login to ${name}.` : "";
  const all = listed(others ? [...named, `${others} more`] : named);
  return `${all} in ${project} ${who.length + more === 1 ? "loses its" : "lose their"} login to ${name}.`;
}

/** The same, asked now, for something and its branches (`refs`). `null`: it couldn't be asked, and the question says so. A server that has no such answer says nothing. */
export const whatStops = (kind: string, refs: readonly string[]): Promise<Stops | null> =>
  Promise.all(refs.map((ref) => moveStops(kind, ref))).then(
    (all) => ({ stops: all.flatMap((s) => s.stops), more: all.reduce((n, s) => n + s.more, 0) }),
    (e: { status?: number }) => (e.status === 404 ? { stops: [], more: 0 } : null),
  );
