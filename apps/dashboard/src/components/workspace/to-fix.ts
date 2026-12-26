import { cardHref } from "@/components/resource/address";
import type { ProjectFindings } from "@roll/secrets/types";
import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { useSession } from "@/lib/accounts-session";
import { getToken, subscribeToken } from "@/lib/code-token";
import type { Attention } from "@/lib/home-overview";
import { NOTHING, useNeedsYou, type Waiting } from "@/lib/home-waiting";
import { useKnown } from "@/lib/known";
import { toneOf } from "@/lib/look";
import { toFix as open } from "@/lib/secrets-health";
import { isViewerAdmin, useViewer } from "@/lib/viewer";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { missing, resourceKey, withProvisioning } from "@/lib/workspace-resources";
import { useWorkspace, type WorkspaceState } from "@/lib/workspace-store";
import { read } from "../resource/secrets/read";
import { toAsk, useTold } from "./looks";

/**
 * What's broken in a project, one for each card somebody should see to. A project's header and Home
 * both count these, so they never disagree. It's what the products' lists say, the open alerts, what Health found in
 * the secrets (one read for all projects), and what a canvas last heard of the rest. What waits for a yes isn't broken, and isn't here.
 */
export type Fix = {
  /** Its card on the canvas. */
  key: string;
  name: string;
  /** What's wrong with it, in the words its card has. */
  says: string;
  /** Where that one thing is told and taken, when it isn't the canvas. */
  href?: string;
};

/** What's to fix in a project. `counted`: everything in it that could be broken was asked, so there aren't more. Until then no page says a number, or it would be another one a moment later. */
export type Fixes = { list: readonly Fix[]; counted: boolean };

/** "worker in production: memory at 93%" beside its app's name: "memory at 93%". Another environment than production stays said. */
const aboutAlone = (about: string, name: string) => (about.startsWith(name) ? about.slice(name.length).replace(/^(?: in ([^:]+))?: /, (_, env?: string) => (env && env !== "production" ? `${env}: ` : "")) : about);

/** How many of a project's secrets are to fix. `all`: its canvas counted them just now, as its Secrets page does. Else there may be more. */
export type Secrets = { n: number; all: boolean };
/** Said where there may be more than were counted: a smaller number than the Secrets page has would be believed. */
const UNCOUNTED = "Needs fixing";

type Said = Pick<WorkspaceState, "inventory" | "refused" | "unread" | "off">;

export function toFix(p: WorkspaceProject, ws: Said, waits: Waiting, looks: ReturnType<typeof useTold>, secrets: Secrets, /** The cards that were broken when they were last asked. */ was: ReadonlySet<string> = nothing.cards, /** Their lists have everything there is, so what isn't in one is gone. */ admin = false): Fix[] {
  const alerts = Map.groupBy(waits.alerts, (a) => `service:${a.service}`);
  const cards = p.resources.flatMap((r): (Fix & { app: boolean; bad: boolean })[] => {
    const key = resourceKey(r);
    const listed = ws.inventory.get(key);
    const told = listed?.state === "online" ? looks.get(key) : undefined;
    const look = told && told !== "lost" ? told : undefined;
    const v = withProvisioning(listed && look ? { ...listed, look, stateLabel: look.says } : listed, r) ?? missing(r, ws, undefined, admin);
    // Nobody asked it since: broken still, as far as anybody knows.
    const before = listed?.state === "online" && (!told || told === "lost") && was.has(key);
    const bad = before || toneOf(v) === "bad";
    const [first, ...more] = alerts.get(key) ?? [];
    if (!bad && v.deployFailed !== "live" && !first) return [];
    // An alert is called by its app's name first, which is said already.
    const says = before ? "Needs a look" : bad ? v.stateLabel : v.deployFailed === "live" ? "Last deploy failed" : more.length ? `${more.length + 1} open alerts` : aboutAlone(first.about, v.name);
    return [{ key, name: v.name, says, ...(first && !more.length && { href: `/dashboard/projects/${p.id}?team=${first.service}/${first.id}` }), app: v.kind === "service", bad }];
  });
  // An app that's down before the rest.
  cards.sort((a, b) => Number(b.app) - Number(a.app) || Number(b.bad) - Number(a.bad));
  return [...cards.map(({ app: _, bad: __, ...fix }) => fix), ...(secrets.n ? [{ key: "secrets", name: "Secrets", says: secrets.all ? `${secrets.n} to fix` : UNCOUNTED, href: cardHref(p.id, "secrets") }] : [])];
}

/** Home's line for a project: what it is when it's one thing, else how many, on the canvas that has them. */
export function fixPills(p: WorkspaceProject, { list, counted }: Fixes): Attention[] {
  if (!list.length) return [];
  const [one] = list;
  const alone = list.length === 1;
  const said = !alone ? (counted ? `${list.length} to fix in ${p.name}` : `${p.name} needs fixing`) : one.says === UNCOUNTED ? `${one.name} in ${p.name} needs fixing` : `${one.name} in ${p.name}: ${one.says}`;
  return [{ key: `fix:${p.id}`, tone: "danger", n: counted ? list.length : 1, ...(!counted && { more: true }), text: said, href: (alone && one.href) || `/dashboard/projects/${p.id}` }];
}

// ── what was learned last, kept in this browser ──
// Queues, streams and the like are only asked on their canvas, and a sync that fails only there too. So a number somebody
// saw there stays on every other page, and for a while after a reload, until something newer says otherwise. Card ids and counts, never what's wrong.

type Counted = { /** What the canvas counted in all. */ n: number; /** Of those, the syncs that fail and Health doesn't know of. */ syncs: number; at: number };
type Kept = { cards: ReadonlySet<string>; /** When each card was asked, broken or not. */ heard: ReadonlyMap<string, number>; secrets: ReadonlyMap<string, Counted> };
const KEY = "roll.to-fix";
const nothing: Kept = { cards: new Set(), heard: new Map(), secrets: new Map() };
/** How long what was heard before this page loaded is still the number (ms). */
const FRESH = 600_000;
const began = Date.now();
const holds = (at: number | undefined, now = Date.now()) => at !== undefined && (at >= began || now - at < FRESH);
let kept = nothing;
/** Whose it is. Nothing is written down, or read back, before that's known. */
let whose: string | null = null;
const heard = new Set<() => void>();
const hear = (l: () => void) => {
  heard.add(l);
  return () => void heard.delete(l);
};
function set(next: Kept) {
  kept = next;
  if (whose)
    try {
      localStorage.setItem(KEY, JSON.stringify({ who: whose, cards: [...kept.cards].slice(-300), heard: [...kept.heard].slice(-300), secrets: [...kept.secrets].slice(-300) }));
    } catch {
      // A full or closed store: it's counted anew after a reload.
    }
  heard.forEach((l) => l());
}
/** Somebody looks: what this browser kept for them, under what was heard since. Another person's is never shown. */
export function remember(who: string | null) {
  if (who === whose) return;
  const since = whose === null ? kept : nothing;
  whose = who;
  if (!who) return void ((kept = nothing), heard.forEach((l) => l()));
  let was = nothing;
  try {
    const { who: of, cards, heard, secrets } = JSON.parse(localStorage.getItem(KEY) ?? "{}") as { who?: string; cards?: string[]; heard?: [string, number][]; secrets?: [string, Counted][] };
    if (of === who) was = { cards: new Set(cards), heard: new Map(heard), secrets: new Map(secrets) };
  } catch {
    // Not there, or not ours.
  }
  set({ cards: new Set([...was.cards, ...since.cards]), heard: new Map([...was.heard, ...since.heard]), secrets: new Map([...was.secrets, ...since.secrets]) });
}
if (typeof window !== "undefined")
  subscribeToken(() => {
    whose = null;
    kept = nothing;
    heard.forEach((l) => l());
  });
/** What the cards of a canvas said of themselves. One nobody could ask keeps what it said before. */
export function tellCards(looks: ReturnType<typeof useTold>) {
  const cards = new Set(kept.cards);
  const now = Date.now();
  const heard = new Map(kept.heard);
  for (const [key, look] of looks) {
    if (look !== undefined && look !== "lost") cards[look?.tone === "bad" ? "add" : "delete"](key);
    if (!(now - heard.get(key)! < FRESH / 2)) heard.set(key, now);
  }
  if (cards.size !== kept.cards.size || [...cards].some((c) => !kept.cards.has(c)) || [...heard].some(([key, at]) => kept.heard.get(key) !== at)) set({ ...kept, cards, heard });
}
/** What a project's canvas counted in its secrets, and when that was heard. */
export function tellSecrets(project: string, n: number, syncs: number, at: number) {
  const was = kept.secrets.get(project);
  if (was?.n !== n || was.syncs !== syncs || was.at !== at) set({ ...kept, secrets: new Map(kept.secrets).set(project, { n, syncs, at }) });
}

// ── what every project's secrets have to fix, in one read ──

type Count = typeof import("../resource/secrets/syncs").toDoNow;
const FINDINGS = "/v1/secrets/findings";
/** What Health found in every project, asked once for all of them, and again every five minutes while somebody looks. `every: 0` hears it anew when its page opens. */
export const useFindings = (every = 300_000) => useKnown<ProjectFindings[]>(FINDINGS, { every, person: true, read: () => read(FINDINGS) });

/**
 * The newer of the two: what its canvas counted, or what Health found since, with the syncs only the canvas knows of.
 * rolld's one list for all projects has no sync that only fails, so without a canvas that's just been read it isn't all.
 */
export function secretsOf(project: string, canvas: Counted | undefined, found: { value?: readonly ProjectFindings[]; at: number }, count: Count | undefined, now = Date.now()): Secrets {
  const all = !!canvas && now - canvas.at < FRESH;
  const mine = found.value?.find((f) => f.project === project)?.findings ?? [];
  if (!found.value || (canvas && (canvas.at >= found.at || (mine.length && !count)))) return { n: canvas?.n ?? 0, all };
  // What counts them is on its way: that there are some is known.
  if (mine.length && !count) return { n: open(mine).length, all: false };
  return { n: (mine.length ? count!(mine, { syncs: [], kinds: [] }).bad.length : 0) + (canvas?.syncs ?? 0), all };
}

/** Every card a canvas would ask was asked, and so were its secrets, as far as they could still add one. */
export function allHeard(p: WorkspaceProject, ws: Pick<WorkspaceState, "inventory">, { heard, secrets: canvas }: Pick<Kept, "heard" | "secrets">, secrets: Secrets, now = Date.now()): boolean {
  const keys = toAsk(p.resources.map((r) => ws.inventory.get(resourceKey(r)))).split("\n");
  return keys.every((key) => !key || holds(heard.get(key), now)) && (secrets.n > 0 || holds(canvas.get(p.id)?.at, now));
}

const EMPTY: Fixes = { list: [], counted: false };
/** What's to fix in every project the viewer reaches, by its id: nothing before the lists are read. */
export function useToFix(): (project: string) => Fixes {
  const ws = useWorkspace();
  const needs = useNeedsYou();
  const looks = useTold();
  const found = useFindings();
  const session = useSession();
  const admin = isViewerAdmin(useViewer());
  const who = session.status === "signed_in" ? session.user.id : session.status === "anonymous" && getToken() ? "operator" : null;
  const was = useSyncExternalStore(hear, () => kept, () => nothing);
  useEffect(() => {
    remember(who);
    tellCards(looks);
  });
  // Counted as the Secrets page counts, whose code only comes once there's something to count.
  const [count, setCount] = useState<Count>();
  const any = !!found.value?.length;
  useEffect(() => {
    if (any) void import("../resource/secrets/syncs").then((m) => setCount(() => m.toDoNow), () => {});
  }, [any]);
  return useMemo(() => {
    const done = new Map<string, Fixes>();
    return (id) => {
      const p = ws.status === "ready" && !done.has(id) ? ws.projects.find((p) => p.id === id) : undefined;
      if (p) {
        const secrets = secretsOf(id, was.secrets.get(id), found, count);
        done.set(id, { list: toFix(p, ws, needs.get(id) ?? NOTHING, looks, secrets, was.cards, admin), counted: !p.resources.some((r) => ws.coming?.has(r.kind)) && allHeard(p, ws, was, secrets) });
      }
      return done.get(id) ?? EMPTY;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only what `toFix` and `secretsOf` read
  }, [ws.status, ws.projects, ws.inventory, ws.refused, ws.unread, ws.off, ws.coming, needs, looks, found.value, found.at, count, was, admin]);
}
