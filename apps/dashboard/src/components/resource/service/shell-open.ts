import { useSyncExternalStore } from "react";
import { signedInHandle } from "@/lib/accounts-session";
import { appsApi, type Service } from "@/lib/apps-api";
import { subscribeToken } from "@/lib/code-token";
import { noticeFailed } from "@/lib/notice";
import { ApiError } from "@/lib/roll-api";
import type { Deploy, Env } from "./data";
import { titleOf } from "./model";
import { stamp } from "./words";

export type Body = Omit<Parameters<typeof appsApi.openShell>[2], "cols" | "rows">;
/** Somewhere a shell can be opened. */
export type Way = { id: string; name: string; /** What that is, before it's pressed. */ says: string; /** Once it's open. */ at: string; body: Body };

/** Where one can be opened now, the likeliest first. `asked` is a deployment somebody came for. */
export function waysOf(service: Service, env: Env, deploys: readonly Deploy[], asked?: string): Way[] {
  const { type, volume } = service.run;
  const ways: Way[] = [];
  const up = env.instances.filter((i) => i.state === "running");
  // One that sleeps is woken for it. One that keeps crashing can't be, and a cron service has nothing between its runs.
  const wakes = type === "web" && !up.length && !env.crash_loop && env.state !== "crashed";
  if (env.active && type !== "cron" && (up.length || wakes)) {
    ways.push({ id: "", name: up.length > 1 ? "Any instance" : "The app", says: up.length ? "It's the app as it runs now, not a copy. It doesn't go to sleep while you're in it." : "Opening one wakes the app, and it stays awake while you're in it.", at: up.length > 1 ? "One of its instances" : "The app", body: {} });
    if (up.length > 1) for (const i of up) ways.push({ id: i.id, name: i.started_at ? `${i.id}, since ${stamp(i.started_at)}` : i.id, says: "It's the app as it runs now, not a copy, in just this instance.", at: i.id, body: { instance: i.id } });
  }
  if (env.active) ways.push({ id: "copy", name: "A copy of what's live", says: `${type === "cron" ? "The app only runs when it's due, so this is a copy." : ways.length ? "It runs apart from the app." : "The app isn't up, so this is a copy of it."} It has the same variables, and it's gone when you close it.${volume ? " The app's disk isn't in it." : ""}`, at: "A copy of what's live", body: { console: true } });
  const built = (d: Deploy | undefined) => d?.image && !d.pruned_at && d.status !== "removed" && d.status !== "active" && d;
  const failed = deploys[0]?.status === "failed" ? deploys[0] : undefined;
  for (const d of new Set([built(deploys.find((d) => d.id === asked)), built(failed)])) {
    if (!d) continue;
    const { title } = titleOf(d, deploys);
    ways.push({ id: d.id, name: `A copy of “${title}”`, says: "It's what that deploy built, without starting the app. It has the variables as they are now, and it's gone when you close it.", at: `A copy of “${title}”`, body: { console: true, deployment: d.id } });
  }
  return ways;
}

/** A shell that's open here, for as long as its page is. Whoever has its id is in it, so that's kept nowhere else: not in the address, not with what's known. */
export type Shell = { id: string; service: string; env: string; at: string; since: number; /** Who opened it. Nobody signed in: roll's own token. */ by: string | null; ended?: number };
const shells = new Map<string, Shell>();
const leaving = new Map<string, ReturnType<typeof setTimeout>>();
const readers = new Set<() => void>();
const keyOf = (s: Pick<Shell, "service" | "env">) => `${s.service}/${s.env}`;

/** Ctrl W closes a tab where it erases a word in a shell. */
const stay = (e: BeforeUnloadEvent) => e.preventDefault();
function put(key: string, now: Shell | undefined) {
  if (now) shells.set(key, now);
  else shells.delete(key);
  if ([...shells.values()].some((s) => !s.ended)) window.addEventListener("beforeunload", stay);
  else window.removeEventListener("beforeunload", stay);
  readers.forEach((read) => read());
}
const subscribe = (read: () => void) => {
  readers.add(read);
  return () => void readers.delete(read);
};
export const useShell = (service: string, env: string) => useSyncExternalStore(subscribe, () => shells.get(`${service}/${env}`), () => undefined);

export async function openShell(service: string, env: string, way: Way, more: Body) {
  const { id } = await appsApi.openShell(service, env, { cols: 100, rows: 30, ...way.body, ...more });
  const s = { id, service, env, at: way.at, since: Date.now(), by: await signedInHandle() };
  put(keyOf(s), s);
}
/** Signed out, or somebody else in this tab: the server ends the last one's shell, and what's on its screen isn't for whoever comes next. Signing in again as the same person changes nothing. */
subscribeToken(async () => {
  if (!shells.size) return;
  const me = await signedInHandle();
  for (const [key, s] of [...shells]) if (s.by !== me) put(key, undefined);
});

/** It ended by itself. What it printed last stays until somebody looks away. */
export const endShell = (s: Shell) => shells.get(keyOf(s))?.id === s.id && put(keyOf(s), { ...s, ended: Date.now() });
export function dropShell(s: Shell) {
  if (shells.get(keyOf(s))?.id === s.id) put(keyOf(s), undefined);
}
export function closeShell(s: Shell) {
  dropShell(s);
  if (!s.ended) appsApi.closeShell(s.service, s.env, s.id).catch((e) => (e instanceof ApiError && e.status === 404) || noticeFailed("Couldn't close the shell", e));
}

/** Somebody looks at it. Gives back what to do when they don't any more: it's closed, with whatever runs in it. */
export function lookAt(s: Shell) {
  clearTimeout(leaving.get(s.id));
  leaving.delete(s.id);
  return () => {
    // Not when it's only drawn again.
    const timer = setTimeout(() => {
      leaving.delete(s.id);
      const now = shells.get(keyOf(s));
      if (now?.id === s.id) closeShell(now);
    }, 300);
    leaving.set(s.id, timer);
  };
}
