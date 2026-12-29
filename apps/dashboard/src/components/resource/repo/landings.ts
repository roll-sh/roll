import type { Change, ChangesetSummary, Repo } from "@/lib/code-api";
import { authorName, firstLine } from "@/lib/code-names";
import type { App, Deploy, Pull } from "./data";

/** Its first commit, unless it's still being brought in. */
export const headOf = (r: Repo) => (r.import && r.import.state !== "done" ? null : r.head);

/** An open issue roll made because a check failed on main. */
export type Broken = { id: string; number: number; checks: string[]; /** The commit it failed on. */ at?: string; /** The one that broke it, where roll found out. */ traced?: string; since: number };

/** One thing that landed on main: a pull request, or a commit pushed straight to it. */
export type Landing = {
  /** The commit it left at the head of main (`cs_…`). */
  id: string;
  title: string;
  who: string;
  bot?: Change["bot"];
  /** Unix seconds. For a push it's only near: the server doesn't say when a commit reached main. */
  at: number;
  /** Whether `at` is known, and may be said. */
  exact: boolean;
  /** What main had before it. */
  onto?: string;
  pull?: { id: string; number: number };
  /** Its commits as git has them, for the deploys made from them. */
  commits: string[];
};

const merged = /\(#(\d+)\)$/;
/**
 * What landed, newest first. main's commits say what's there and in which order, the landed pull
 * requests say which commits were theirs and when. A pull request landed as several commits is one landing.
 */
export function landingsOf(log: readonly ChangesetSummary[], pulls: readonly Pull[]): Landing[] {
  const by = new Map(pulls.filter((c) => c.landed_as).map((c) => [c.landed_as!, c]));
  // Merged on another host, where roll saw only the commit.
  const named = new Map(pulls.filter((c) => !c.landed_as).map((c) => [c.github_pr ?? c.origin?.number ?? c.number, c]));
  const all: Landing[] = [];
  let whole: { pull: Pull; author: string } | undefined;
  for (const cs of log) {
    const title = firstLine(cs.message);
    const pull = by.get(cs.id) ?? named.get(Number(title.match(merged)?.[1]));
    const last = all.at(-1);
    if (!pull && whole && last && cs.id !== whole.pull.base && cs.author.name === whole.author) {
      if (cs.git_commit) last.commits.push(cs.git_commit);
      last.onto = cs.parents[0];
      continue;
    }
    whole = pull && pull.landed_as && pull.land_method !== "squash" && cs.parents.length < 2 ? { pull, author: cs.author.name } : undefined;
    all.push({
      id: cs.id,
      title: pull?.title ?? (title || "A commit without a message"),
      who: pull?.author ?? authorName(cs.author),
      bot: pull?.bot,
      at: pull?.ended_at ?? cs.author.time,
      exact: !!pull?.ended_at,
      onto: cs.parents[0],
      pull: pull && { id: pull.id, number: pull.number },
      commits: cs.git_commit ? [cs.git_commit] : [],
    });
  }
  // A commit says when it was written, which can be days before it was pushed: it stands between what landed before and after it.
  for (let i = all.length - 2; i >= 0; i--) if (!all[i].exact) all[i].at = Math.max(all[i].at, all[i + 1].at);
  for (let i = 1; i < all.length; i++) if (!all[i].exact) all[i].at = Math.min(all[i].at, all[i - 1].at);
  return all;
}

const same = (a: string, b: string) => a.length > 6 && b.length > 6 && (a.startsWith(b) || b.startsWith(a));
/** Where a landing is in what main has, by the commit it's named by. */
export const landingAt = (all: readonly Landing[], commit: string | undefined) => (commit ? all.find((l) => l.id.startsWith(commit) || l.commits.some((c) => same(c, commit))) : undefined);

/** A time an app ran one commit. */
export type Run = { id: string; from: number; to: number | null; landing?: Landing; /** It started because that landed, and not later by hand. */ straight: boolean };
/** What an app ran and when, newest first, and the deploys that failed. */
export type Lane = { app: App; runs: Run[]; failed: { id: string; at: number; landing?: Landing }[]; /** Its deploys weren't read, so nothing is said about them. */ unread?: true };

const ran = new Set<Deploy["status"]>(["active", "inactive", "removed"]);
export function laneOf(app: App, deploys: readonly Deploy[] | undefined, landings: readonly Landing[]): Lane {
  if (!deploys) return { app, runs: [], failed: [], unread: true };
  const when = (d: Deploy) => (d.finished_at ?? d.created_at) / 1000;
  const live = deploys.filter((d) => (ran.has(d.status) && d.finished_at) || d.id === app.live).sort((a, b) => when(b) - when(a));
  const first = new Map<string, string>();
  for (const d of live) if (d.revision) first.set(d.revision, d.id);
  return {
    app,
    runs: live.map((d, i) => {
      const landing = landingAt(landings, d.revision ?? undefined);
      return { id: d.id, from: when(d), to: i ? when(live[i - 1]) : null, landing, straight: !!landing && first.get(d.revision!) === d.id && d.trigger !== "rollback" };
    }),
    failed: deploys.filter((d) => d.status === "failed").map((d) => ({ id: d.id, at: when(d), landing: landingAt(landings, d.revision ?? undefined) })),
  };
}

/** How main does, as far as anything says: nothing when no check has run on what's there now. */
export function mainIs(head: string | null, broken: readonly Broken[] | undefined, greens: readonly (string | null | undefined)[]): "red" | "green" | undefined {
  if (broken?.length) return "red";
  return head && broken && greens.length && greens.every((g) => g === head) ? "green" : undefined;
}

/** Since when main is red: from the landing that broke it, or the one it was first seen on, or when roll said so. */
export function redFrom(broken: readonly Broken[], landings: readonly Landing[]): { at: number; /** The one that broke it. */ id?: string } | undefined {
  const each = broken.map((b) => {
    const broke = landingAt(landings, b.traced);
    return { at: (broke ?? landingAt(landings, b.at))?.at ?? b.since, id: broke?.id };
  });
  return each.sort((a, b) => a.at - b.at)[0];
}

/** What's close together stands together, so that no two groups' middles are nearer than `gap`, in the same measure as `x`. */
export function grouped<T>(all: readonly T[], x: (t: T) => number, gap: number): T[][] {
  const middle = (g: readonly T[]) => (x(g[0]) + x(g.at(-1)!)) / 2;
  const groups: T[][] = [];
  for (const one of all) {
    let now = [one];
    for (let last = groups.at(-1); last && Math.abs(middle(last) - middle(now)) < gap; last = groups.at(-1)) now = [...groups.pop()!, ...now];
    groups.push(now);
  }
  return groups;
}
