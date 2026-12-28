import { useEffect, useMemo, useSyncExternalStore } from "react";
import { subscribeToken } from "@/lib/code-token";
import { UNCHECKED, type Look } from "@/lib/look";
import { ApiError } from "@/lib/roll-api";
import type { ResourceKind } from "@/lib/workspace-api";
import { resourceKey, type ResourceView } from "@/lib/workspace-resources";

/** What a card is told besides how it stands: numbers its list doesn't have. */
type Told = Look & { stats?: ResourceView["stats"] };
type Reader = { /** Nothing: it can't be asked right now. */ read: (ref: string) => Promise<Told | undefined> };
/** These products' lists don't say whether something is wrong inside, so each is asked what its page says, by the page's own function. */
const readers: Partial<Record<ResourceKind, () => Promise<Reader>>> = {
  queue: () => import("../resource/queue/look"),
  stream: () => import("../resource/stream/look"),
  nosql: () => import("../resource/nosql/look"),
  repo: () => import("../resource/repo/look"),
  tasks: () => import("../resource/tasks/look"),
  ci: () => import("../resource/ci/look"),
};
/** Each costs a read or more, so a canvas full of one kind doesn't ask for all. The rest say that nobody looked. */
const most = 6;
const every = 60_000;

/** `null`: this person gets no answer, and isn't asked about again. `lost`: it was asked, and nothing came that says how it is. */
type Heard = Told | null | "lost";
/** What each said last, so a canvas somebody comes back to says it at once. One that couldn't be asked is there with nothing. */
let told: ReadonlyMap<string, Heard | undefined> = new Map();
const asked = new Map<string, number>();
const readings = new Set<() => void>();
/** One more each time somebody else may look: what's still on its way then isn't for them. */
let era = 0;
function tell(next: typeof told) {
  told = next;
  readings.forEach((read) => read());
}
if (typeof window !== "undefined")
  subscribeToken(() => {
    era++;
    asked.clear();
    tell(new Map());
  });
const subscribe = (read: () => void) => {
  readings.add(read);
  return () => void readings.delete(read);
};
const nothing: typeof told = new Map();
/** What each said last, without asking. */
export const useTold = () => useSyncExternalStore(subscribe, () => told, () => nothing);

/** The cards to ask about, by key, one to a line. */
export function toAsk(views: readonly (ResourceView | undefined)[]) {
  const n = new Map<ResourceKind, number>();
  return views
    .flatMap((v) => {
      if (v?.state !== "online" || !readers[v.kind]) return [];
      n.set(v.kind, (n.get(v.kind) ?? 0) + 1);
      return n.get(v.kind)! > most ? [] : `${v.kind}:${v.ref}`;
    })
    .join("\n");
}

/** How each of these stands, nothing for one that hasn't said yet: one of a product asked after the other, and again every minute while somebody looks. Not while one is `open`, and that one again when it closes: they may have put it right. */
export function useLooks(keys: string, open: string | undefined): ReadonlyMap<string, Heard | undefined> {
  const now = useSyncExternalStore(subscribe, () => told, () => nothing);
  const who = useSyncExternalStore(subscribe, () => era, () => 0);
  useEffect(() => {
    if (open) return void asked.delete(open);
    if (!keys) return;
    let live = true;
    let timer: ReturnType<typeof setTimeout>;
    const all = keys.split("\n");
    const ask = async (kind: ResourceKind) => {
      for (const key of all) {
        if (!key.startsWith(`${kind}:`)) continue;
        if (document.hidden || !live || who !== era) return;
        if (told.get(key) === null || Date.now() - (asked.get(key) ?? 0) < every - 1000) continue;
        asked.set(key, Date.now());
        let says: Heard | undefined;
        try {
          says = await (await readers[kind]!()).read(key.slice(kind.length + 1));
        } catch (e) {
          // After a read that got lost, what it said before still counts.
          says = e instanceof ApiError && [401, 403].includes(e.status) ? null : (told.get(key) ?? "lost");
        }
        if (who !== era) return;
        if (!told.has(key) || JSON.stringify(says) !== JSON.stringify(told.get(key))) tell(new Map(told).set(key, says));
      }
    };
    const round = async () => {
      // No product waits for another one that takes its time.
      await Promise.all([...new Set(all.map((key) => key.slice(0, key.indexOf(":")) as ResourceKind))].map(ask));
      if (live && who === era) timer = setTimeout(round, every);
    };
    void round();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [keys, open, who]);
  return useMemo(() => new Map(keys.split("\n").map((key) => [key, now.get(key)] as const)), [keys, now]);
}

/** A card with what `useLooks` heard of it, or with why nothing was. */
export function withLook(view: ResourceView | undefined, looks: ReturnType<typeof useLooks>): ResourceView | undefined {
  if (view?.state !== "online" || !readers[view.kind]) return view;
  const key = resourceKey(view);
  const said = looks.get(key);
  if (said === "lost" || !looks.has(key)) return { ...view, look: { says: view.stateLabel, tone: "quiet", why: said ? UNCHECKED : "Not checked from here. Open it to see" } };
  // Whoever may not see how it is isn't told that they can't, on every card of it: its page does that.
  if (said === null) return { ...view, look: { says: "", tone: "quiet" }, stateLabel: "" };
  if (!said) return view;
  const { stats = view.stats, ...look } = said;
  return { ...view, look, stateLabel: look.says, stats };
}
