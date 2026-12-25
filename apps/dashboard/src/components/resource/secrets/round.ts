import { useEffect } from "react";
import { useKnown } from "@/lib/known";
import type { Change, ChangeDetail, ChangeRequest, Place, Version } from "@/lib/secrets-api";
import type { Member } from "@/lib/workspace-api";
import { peopleOf } from "@/components/workspace/team/people";
import { approversOf } from "./approvers";
import type { Project, Secret } from "./data";
import { pathOf, read } from "./read";

/**
 * What replacing a name everywhere writes with each change: how what's left of it is found again, by anybody, on any
 * computer. The time it began is in it, so a place that got the value before this one isn't taken for done.
 */
export const replacing = (key: string, began: string) => `replaced ${key} everywhere, ${began}`;
export const beganNow = () => new Date().toISOString().slice(0, 16).replace("T", " ");
/** When it began, if it's that. A change that came in through a request names the request too. */
const isFor = (key: string, message: string) => (message.startsWith(`replaced ${key} everywhere, `) ? /, (\d{4}-\d\d-\d\d \d\d:\d\d)(?: \(\w+\))?$/.exec(message)?.[1] : undefined);
/** A request to give a name its new value, for whichever name it is. */
export const replaces = (c: Pick<ChangeRequest, "message" | "items">) => c.items.find((i) => isFor(i.key, c.message))?.key;
export const spotOf = (p: Pick<Place, "project" | "environment" | "path">) => [p.project, p.environment, p.path].join(" ");

export type Mark = {
  spot: string;
  /** When replacing it everywhere began: the same for every place that got the same value. */
  began: string;
  /** `kept`: it was turned down, taken back or came too late, so what was there before still is. */
  is: "waits" | "kept" | "done";
  /** The last thing that happened to it. */
  at: number;
  ask?: ChangeRequest;
  /** Who can say yes, by name. */
  who?: string[];
  /** The value it took away, where this person may know its fingerprint. */
  was?: string;
};
export type Round = { began: string; by: ReadonlyMap<string, Mark>; was: ReadonlySet<string>; /** Some place still has the old one. */ live: boolean };

const DAY = 86_400_000;
/** The last time it was replaced, with nothing from the time before that. Over a week after the last place got it. */
export function roundOf(marks: readonly Mark[], now = Date.now()): Round | undefined {
  const began = marks.map((m) => m.began).sort().at(-1);
  if (!began) return undefined;
  const those = marks.filter((m) => m.began === began).sort((a, b) => a.at - b.at);
  const by = new Map(those.map((m) => [m.spot, m]));
  const live = [...by.values()].some((m) => m.is !== "done");
  if (![...by.values()].some((m) => m.is === "waits") && now - those.at(-1)!.at > (live ? 30 : 7) * DAY) return undefined;
  return { began, by, was: new Set(those.flatMap((m) => m.was || [])), live };
}

const quiet = <T,>(asked: Promise<T>, none: T) => asked.catch(() => none);
const newValue = (v: Version) => v.what.some((w) => ["added", "changed", "rotated", "link"].includes(w));

async function marksOf(key: string, places: readonly Place[], here: string): Promise<Mark[]> {
  const out: Mark[] = [];
  const envs = [...new Set(places.map((p) => `${p.project} ${p.environment}`))].slice(0, 40);
  const people = new Map<string, Promise<Member[]>>();
  for (const [project, env] of envs.map((e) => e.split(" "))) {
    const at = `${pathOf(project)}/environments/${encodeURIComponent(env)}`;
    // Where somebody can't look nothing is known, and nothing is claimed.
    const { requests } = await quiet(read<{ requests: ChangeRequest[] }>(`${at}/requests?limit=50`), { requests: [] });
    const changes = await quiet(read<Change[]>(`${at}/changes?limit=200`), []);
    for (const { path } of places.filter((p) => p.project === project && p.environment === env)) {
      const spot = spotOf({ project, environment: env, path });
      const asked = requests.filter((r) => isFor(key, r.message) && r.items.some((i) => i.key === key && i.path === path));
      const did = changes.find((c) => c.path === path && isFor(key, c.message));
      const through = did && asked.find((r) => did.message.endsWith(`(${r.id})`));
      if (did) {
        const items = through?.items ?? (project === here ? (await quiet(read<ChangeDetail | null>(`${at}/changes/${did.seq}`), null))?.items : undefined);
        out.push({ spot, began: isFor(key, did.message)!, is: "done", at: did.at, was: items?.find((i) => i.key === key && i.path === path)?.from_fp ?? undefined });
      }
      const open = asked.filter((r) => r.state !== "applied").sort((a, b) => b.at - a.at)[0];
      if (!open || (did && did.at > open.at)) continue;
      const began = isFor(key, open.message)!;
      // Somebody may have changed it by hand since.
      const since = (await quiet(read<Version[]>(`${at}/secrets/${encodeURIComponent(key)}/versions?path=${encodeURIComponent(path)}`), [])).find((v) => v.at > open.at && newValue(v));
      if (since) {
        out.push({ spot, began, is: "done", at: since.at, was: open.items.find((i) => i.key === key)?.from_fp ?? undefined });
        continue;
      }
      if (!people.has(project)) people.set(project, quiet(read<Member[]>(`/v1/workspace/projects/${encodeURIComponent(project)}/members`), []));
      const members = peopleOf({ members: await people.get(project)!, groups: [] });
      const who = [...new Set(open.gates.flatMap((g) => approversOf(members, env, g.approvers)))].filter((p) => p.user !== open.author).map((p) => p.handle);
      out.push({ spot, began, is: open.state === "open" || open.state === "approved" ? "waits" : "kept", at: Math.max(open.at, ...open.reviews.map((r) => r.at)), ask: open, who, was: open.items.find((i) => i.key === key)?.from_fp ?? undefined });
    }
  }
  return out;
}

/** What became of replacing a name, in every place it was found: from the requests and the history roll keeps. */
export function useRound(key: string, places: readonly Place[] | undefined, here: string) {
  const path = places ? `secrets-round:${here}/${key}@${places.map((p) => spotOf(p)).join()}` : null;
  const heard = useKnown<{ round?: Round }>(path, { every: 30_000, read: async () => ({ round: roundOf(await marksOf(key, places!, here)) }) });
  // Somebody may have said yes a second ago, on the page this one was opened from.
  const { again } = heard;
  useEffect(() => void again(), [again]);
  return heard;
}

/** Whether a secret was replaced everywhere lately, asked of this project only: opening one looks through no other project. */
export function useReplaced(project: string, s: Secret, of: Project): boolean {
  const asked = (of.asks.value ?? []).some((a) => a.change && a.change.state !== "applied" && replaces(a.change) === s.key);
  const lately = of.envs.filter((e) => Date.now() - (s.cells[e.slug]?.updated_at ?? 0) < 7 * DAY).map((e) => e.slug);
  const at = lately.map((e) => e + s.cells[e]!.version).join();
  const did = useKnown<boolean>(!asked && lately.length ? `secrets-replaced:${project}${s.id}@${at}` : null, {
    read: async () => {
      for (const env of lately) if ((await read<Change[]>(`${pathOf(project)}/environments/${encodeURIComponent(env)}/changes?limit=200`)).some((c) => c.path === s.path && isFor(s.key, c.message))) return true;
      return false;
    },
  });
  return asked || !!did.value;
}
