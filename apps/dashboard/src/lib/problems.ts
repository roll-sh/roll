/**
 * What's wrong now that the signed-in person can do something about, in their own account and their
 * orgs (docs/notifications.md): Home's red lines, and a notice from the browser while roll is in the
 * background. One request a minute, whoever asks.
 */

import { useEffect, useRef } from "react";
import { useSession } from "./accounts-session";
import type { Attention } from "./home-overview";
import { useKnown, type Heard } from "./known";
import { MY_PROBLEMS, type MyProblem } from "./notifications-api";
import { callQuiet } from "./roll-api";

const EVERY_MS = 60_000;

export function useProblems(): Heard<MyProblem[]> {
  const signedIn = useSession().status === "signed_in";
  return useKnown<MyProblem[]>(signedIn ? MY_PROBLEMS : null, { every: EVERY_MS, read: () => callQuiet<MyProblem[]>(MY_PROBLEMS) });
}

/** "No Claude account works on your model gateway", and whose where there are several. */
export const problemSaid = (p: MyProblem) => (p.org ? `${p.org}: ${p.title}` : p.title);

/** Home's pills, for the accounts it shows (`one`: a single one, which its heading names). */
export const problemPills = (all: readonly MyProblem[], shows: (account: string) => boolean, one: boolean): Attention[] =>
  all.filter((p) => shows(p.account)).map((p) => ({ key: `problem:${p.id}`, tone: "danger", text: one ? p.title : problemSaid(p), href: p.path }));

const tells = () => typeof Notification !== "undefined" && Notification.permission === "granted" && document.visibilityState !== "visible";

/** A new problem while roll is in the background: the browser (the desktop app too) says it, and its click opens where it's dealt with. */
export function useProblemNotices() {
  const { value, again } = useProblems();
  const seen = useRef<Set<string> | null>(null);
  useEffect(() => {
    // The first look only learns what's there.
    if (!value) return;
    const before = seen.current;
    seen.current = new Set(value.map((p) => p.id));
    if (!before || !tells()) return;
    for (const p of value.filter((p) => !before.has(p.id))) {
      const n = new Notification(problemSaid(p), { body: p.text, tag: p.id });
      n.onclick = () => {
        window.focus();
        window.location.assign(p.path);
      };
    }
  }, [value]);
  // A page in the background asks nothing by itself.
  useEffect(() => {
    const t = setInterval(() => tells() && void again(), EVERY_MS);
    return () => clearInterval(t);
  }, [again]);
}
