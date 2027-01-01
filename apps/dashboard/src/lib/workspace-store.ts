/**
 * The workspace as the dashboard holds it: projects (rolld's `/v1/workspace`), every product's
 * resources, this month's spend per placed resource, and each project's staged additions (new
 * resources that exist only here until Deploy creates them). One store for the sidebar, the home
 * page and the canvas, so a card dragged on the canvas moves in the sidebar's map too.
 */

import { useEffect, useSyncExternalStore } from "react";
import type { LinkKind } from "./apps-api";
import { servicesApi } from "./apps-services";
import type { FileAccess } from "./linkable";
import { operatorHeaders } from "./code-token";
import { inWords } from "./error-text";
import { forgetAsks } from "./html-asks";
import { inTime, listed, NoAnswer } from "./in-time";
import { ApiError, apiUrl, ROLL_API, Unreachable } from "./roll-api";
import { monthIn } from "./spend-days";
import { streamSse } from "./sse";
import { LIVE_FEED, workspaceApi, type LiveEvent, type PlacedResource, type ResourceKind, type SpendDays, type WorkspaceIcon, type WorkspaceProject } from "./workspace-api";
import { setCards } from "./workspace-cards";
import { applyLive } from "./workspace-live";
import { noticeFailed } from "./notice";
import {
  askedAlone,
  freeSpot,
  KIND_BLURB,
  KIND_PRODUCT,
  loadInventory,
  loadKinds,
  monthOf,
  nextName,
  resourceKey,
  spentThisMonth,
  spotNear,
  type Inventory,
  type Spent,
  type Like,
  type ResourceView,
  withProvisioning,
} from "./workspace-resources";

export interface Staged {
  id: string;
  kind: ResourceKind;
  name: string;
  x: number;
  y: number;
  phase: "staged" | "creating" | "failed";
  error?: string;
  /** Made in its product but not placed yet: a retry places this one instead of making another. */
  ref?: string;
  /** It was asked for and no answer came: it may have been made, so its product is asked first. */
  lost?: boolean;
  /** Asked for from a service's card: linked to it as soon as it's made (the canvas joins them meanwhile). */
  link?: { service: string; kind: LinkKind; /** What the app may do with a bucket's files. */ access?: FileAccess };
  like?: Like;
}

/** A project this tab had and that isn't there any more. */
export interface Ended {
  project: WorkspaceProject;
  /** Who deleted it, and when (ms), where the live feed said so. Without them it was deleted, or this person isn't in it any more. */
  by?: string;
  at?: number;
}

export interface WorkspaceState {
  status: "loading" | "ready" | "error";
  error?: string;
  projects: WorkspaceProject[];
  /** The one that was linked to, while everything else is still being read (`readEarly`). */
  early?: WorkspaceProject;
  ended?: ReadonlyMap<string, Ended>;
  inventory: Map<string, ResourceView>;
  /** The kinds whose product this rolld runs (what Add offers). */
  kinds: Set<ResourceKind>;
  /** The kinds whose list this person was refused: their placed cards aren't missing. */
  refused?: Set<ResourceKind>;
  /** The kinds whose list failed otherwise: their cards aren't missing, only not read. */
  unread?: Set<ResourceKind>;
  /** The kinds whose product is off here. */
  off?: Set<ResourceKind>;
  /** The kinds whose list isn't here yet, in `unread` too: there's nothing to say about them. */
  coming?: Set<ResourceKind>;
  /** USD this month per `kind:ref`; absent while loading, null when the product couldn't say. */
  spend: Map<string, number | null>;
  /** What the server says that comes to by the end of the month, of the products that say it: null until there's a full day to go by. */
  forecast?: ReadonlyMap<string, number | null>;
  /** What everything cost by day, which `spend` is then of too; null on a server without it (`spend` is each product's own month), absent while loading. */
  days?: SpendDays | null;
  /** The last try to read it failed. */
  daysFailed?: boolean;
  staged: Record<string, Staged[]>;
  /** Projects and resources (`kind:ref`) the live feed just brought: shown arriving (`.rise`). */
  fresh?: ReadonlySet<string>;
  /** The live feed stopped for good (its credential refused, too many tabs): said, with a retry. */
  live?: "paused";
}

// Staged additions live in this browser until Deploy makes them, so a reload keeps them.
const STAGED_KEY = "roll.workspace.staged";

function savedStaged(): Record<string, Staged[]> {
  try {
    const raw = typeof localStorage === "undefined" ? null : localStorage.getItem(STAGED_KEY);
    const saved = raw ? (JSON.parse(raw) as Record<string, Staged[]>) : {};
    // One that was being made when the page went away may be there by now.
    return Object.fromEntries(Object.entries(saved).map(([p, list]) => [p, list.map((s) => (s.phase === "creating" ? { ...s, phase: "staged", lost: true } : s))]));
  } catch {
    return {};
  }
}

function saveStaged(staged: Record<string, Staged[]>) {
  try {
    const kept = Object.fromEntries(Object.entries(staged).filter(([, list]) => list.length));
    if (Object.keys(kept).length) localStorage.setItem(STAGED_KEY, JSON.stringify(kept));
    else localStorage.removeItem(STAGED_KEY);
  } catch {
    // Private mode or no storage: staged additions last until the page closes.
  }
}

let state: WorkspaceState = { status: "loading", projects: [], inventory: new Map(), kinds: new Set(), refused: new Set(), unread: new Set(), spend: new Map(), staged: savedStaged() };
const listeners = new Set<() => void>();
let loading: Promise<void> | null = null;
/** Writes to the workspace in flight, and how many have started or ended: a background read that
 * overlaps one would put back what it's changing (a card just moved jumps back), so it's dropped. */
let pending = 0;
let writes = 0;
/** This tab's writes in flight per resource (`kind:ref`): the live feed's older events about one
 * don't move its card back meanwhile (the write's answer settles it). */
const touching = new Map<string, number>();
type Spot = { x: number; y: number };
/** Where what's being moved is kept, as the server last had it. */
const kept = new Map<string, Spot | null>();
// The page may be read again before the server has heard of a card just put down: until it has, this tab keeps where it was going.
const MOVING_KEY = "roll.workspace.moving";
const MOVING_MS = 60_000;
/** `from`: where the server can still have it. Anywhere else, somebody moved it since. */
type Move = { at: number; from: (Spot | null)[]; to: Spot };
function moving(): Record<string, Record<string, Move>> {
  try {
    return (JSON.parse(sessionStorage.getItem(MOVING_KEY) ?? "{}") as Record<string, Record<string, Move>> | null) ?? {};
  } catch {
    return {};
  }
}
function keepMoving(project: string, change: (moves: Record<string, Move>) => Record<string, Move>) {
  const { [project]: was, ...rest } = moving();
  const now = change(was ?? {});
  try {
    sessionStorage.setItem(MOVING_KEY, JSON.stringify(Object.keys(now).length ? { ...rest, [project]: now } : rest));
  } catch {
    // No storage: a page read again that soon shows it where the server has it.
  }
}
const sameSpot = (a: Spot | null, b: Spot | null) => a?.x === b?.x && a?.y === b?.y;
/** Null where Secrets was never moved, undefined where there's no such card. */
const spotOf = (p: WorkspaceProject, key: string): Spot | null | undefined => (key === "secrets" ? (p.secrets_at ?? null) : p.resources.find((r) => resourceKey(r) === key));
const putAt = (p: WorkspaceProject, spots: Readonly<Record<string, Spot | null>>): WorkspaceProject => ({
  ...p,
  ...("secrets" in spots && { secrets_at: spots.secrets }),
  resources: p.resources.map((r) => {
    const at = spots[resourceKey(r)];
    return at ? { ...r, x: at.x, y: at.y } : r;
  }),
});
/** Where the page before this one put cards of `p` that the server still has where they came from. */
function unheard(p: WorkspaceProject): Record<string, Spot> {
  const left = Object.entries(moving()[p.id] ?? {}).filter(([key, { at, from, to }]) => {
    const now = spotOf(p, key);
    return now !== undefined && Date.now() - at < MOVING_MS && !sameSpot(now, to) && from.some((was) => sameSpot(was, now));
  });
  return Object.fromEntries(left.map(([key, { to }]) => [key, to]));
}
/** Puts them there again, and forgets the rest. Refused, they go back and it's said: the page that asked first is gone. */
function moveOn() {
  for (const id of Object.keys(moving())) {
    const p = state.projects.find((p) => p.id === id);
    const left = p ? unheard(p) : {};
    keepMoving(id, (all) => Object.fromEntries(Object.entries(all).filter(([key]) => key in left)));
    const n = Object.keys(left).length;
    if (p && n) void workspace.arrange(id, left).catch((e) => noticeFailed(n > 1 ? `${n} cards in ${p.name} are back where they were` : `A card in ${p.name} is back where it was`, e));
  }
}
async function writing<T>(f: () => Promise<T>, ...keys: string[]): Promise<T> {
  pending++;
  writes++;
  for (const key of keys) touching.set(key, (touching.get(key) ?? 0) + 1);
  try {
    return await f();
  } finally {
    pending--;
    writes++;
    for (const key of keys) {
      const n = (touching.get(key) ?? 1) - 1;
      if (n) touching.set(key, n);
      else touching.delete(key);
    }
  }
}

function set(next: Partial<WorkspaceState>) {
  if (next.staged && next.staged !== state.staged) saveStaged(next.staged);
  const moved = next.projects && next.projects !== state.projects;
  state = { ...state, ...next };
  if (moved) setCards(state.projects);
  for (const l of listeners) l();
  if (moved || next.inventory) soon();
}

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));
/** What a card says of its failure. A mistake in this page's own code has no words for a person: the card says only that it failed. */
const cardText = (e: unknown) => (e instanceof TypeError && !(e instanceof Unreachable) ? "" : errorText(e));

/** A resource its product made that couldn't be put in the project: `ref` exists. */
export class PlaceError extends Error {
  constructor(
    readonly ref: string,
    cause: unknown,
    /** What it's called, when that isn't what was asked for. */
    readonly called?: string,
  ) {
    super(cardText(cause));
  }
}

/** Any other try at making it goes on where this one was. */
type Told = (now: Pick<Partial<Staged>, "name" | "lost" | "ref">) => void;

/**
 * Makes it in its product once. A name somebody else took, or has where this person can't see it, becomes
 * the next one. When the answer doesn't come its product is asked, never for a second one.
 */
async function makeOnce(projectId: string, kind: ResourceKind, name: string, like?: Like, lost?: boolean, tell?: Told): Promise<{ ref: string; name: string; outside?: string }> {
  const look = async () => {
    tell?.({ lost: true });
    const all = await listed(async () => {
      const { read, views } = await loadKinds([kind]);
      if (!read.has(kind)) throw new Error();
      return views;
    });
    const ref = all.find((v) => v.name === name)?.ref;
    return ref && { ref, name };
  };
  const before = lost && (await look());
  if (before) return before;
  if (lost) tell?.({ lost: false });
  for (let tries = 1; ; tries++) {
    try {
      return { name, ...(await (await import("./make-resource")).createResource(kind, name, projectId, like)) };
    } catch (e) {
      const taken = (e as { status?: number }).status === 409 && /already exists|isn't free/.test(errorText(e));
      if (!(e instanceof NoAnswer) && !taken) throw e;
      const there = (!taken || lost) && (await look());
      if (there) return there;
      if (!taken) throw new Error("It wasn't made: roll didn't answer.");
      if (tries === 5) throw e;
      // A second one taken: more may be, and none of them is this person's to see.
      const names = new Set([name, ...[...state.inventory.values()].flatMap((v) => (v.kind === kind ? [v.name] : [])), ...Object.values(state.staged).flatMap((all) => all.flatMap((s) => (s.kind === kind ? [s.name] : [])))]);
      name = tries === 1 ? nextName(name, names) : `${name.replace(/-[^-]*$/, "")}-${Math.random().toString(36).slice(2, 6)}`;
      tell?.({ name });
    }
  }
}

function withProject(id: string, f: (p: WorkspaceProject) => WorkspaceProject) {
  set({ projects: state.projects.map((p) => (p.id === id ? f(p) : p)) });
}

// Each placed resource's spend arrives on its own, often milliseconds apart: they're shown together,
// those within 50 ms in one update, so a project of eight resources isn't eight renders of Home.
const arrivedSpend = new Map<string, Spent | null>();
let spendFlush: ReturnType<typeof setTimeout> | null = null;
function flushSpend() {
  if (spendFlush) clearTimeout(spendFlush);
  spendFlush = null;
  if (!arrivedSpend.size) return;
  const [spend, forecast] = [new Map(state.spend), new Map(state.forecast)];
  for (const [k, v] of arrivedSpend) {
    spend.set(k, v && v.usd);
    if (v?.ends === undefined) forecast.delete(k);
    else forecast.set(k, v.ends);
  }
  arrivedSpend.clear();
  set({ spend, forecast });
}

/** What's on the canvases, but for what another project shares: that's on its owner's bill. */
const owned = () => state.projects.flatMap((p) => p.resources.filter((r) => !r.shared_from).map((r) => ({ ...r, project: p.id })));

let askingDays: Promise<void> | undefined;
/** What everything cost in one answer. Null on a server without it, which isn't asked again. */
function loadDays(): Promise<void> {
  askingDays ??= workspaceApi
    .spend()
    .then(
      (days) => {
        const from = monthIn(days);
        const cost = new Map<string, number>();
        for (const r of days.rows) if (r.ref) cost.set(`${r.product}:${r.ref}`, (cost.get(`${r.product}:${r.ref}`) ?? 0) + r.usd.slice(from).reduce((a, b) => a + b, 0));
        const alone = askedAlone(days);
        const month = (r: PlacedResource) => cost.get(`${KIND_PRODUCT[r.kind]}:${r.ref}`) ?? (days.unread.includes(KIND_PRODUCT[r.kind]) ? null : 0);
        // What it's without and is asked for alone keeps what was read of it until that's here.
        const placed = owned().filter((r) => !alone(r.kind) || state.spend.has(resourceKey(r)));
        set({ days, daysFailed: false, spend: new Map(placed.map((r) => [resourceKey(r), alone(r.kind) ? state.spend.get(resourceKey(r))! : month(r)])) });
      },
      (e) => {
        const none = e instanceof ApiError && [403, 404].includes(e.status);
        set(none ? { days: null, daysFailed: false } : { daysFailed: true });
      },
    )
    .finally(() => (askingDays = undefined));
  return askingDays;
}

/** `again`: every placed resource's, not only those not read yet (the month goes on). */
export async function loadSpend(again = false) {
  if (state.days !== null) {
    if (!again && state.days && owned().every((r) => state.spend.has(resourceKey(r)))) return;
    await loadDays();
    if (state.days === undefined) return;
  }
  const month = monthOf(new Date());
  const alone = askedAlone(state.days);
  const placed = owned().filter((r) => alone(r.kind) && !state.coming?.has(r.kind) && !state.off?.has(r.kind) && !state.refused?.has(r.kind) && (again || (!state.spend.has(resourceKey(r)) && !arrivedSpend.has(resourceKey(r)))));
  await Promise.all(
    placed.map(async (r) => {
      const v = await inTime(() => spentThisMonth(r.kind, r.ref, month, r.project, !state.days), true).catch(() => null);
      arrivedSpend.set(resourceKey(r), v);
      spendFlush ??= setTimeout(flushSpend, 50);
    }),
  );
  flushSpend();
}

let askedEarly = "";
/** One project beside all the rest, so the page of one of its cards doesn't wait for every product's list. */
export function readEarly(id: string) {
  if (state.status !== "loading" || askedEarly === id) return;
  askedEarly = id;
  workspaceApi.project(id).then(
    (early) => state.status === "loading" && set({ early: putAt(early, unheard(early)) }),
    // The whole read says what's wrong.
    () => {},
  );
}
/** The same, from whoever has it already. */
export function knowEarly(early: WorkspaceProject) {
  if (state.status !== "loading") return;
  askedEarly = early.id;
  set({ early: putAt(early, unheard(early)) });
}

/** How long everything waits for the products' lists once the projects are here (ms), so most come in one go. After that it goes on without the ones that aren't. */
const LATE_MS = 250;
const lists = ({ views, kinds, refused, unread, off, coming }: Inventory) => ({ inventory: views, kinds, refused: refused ?? new Set<ResourceKind>(), unread: unread ?? new Set<ResourceKind>(), off, coming });

/** More of the lists are here. What was heard of a resource meanwhile is newer than they are. */
function arrived(inv: Inventory) {
  if (state.status !== "ready") return set(lists(inv));
  const waited = state.coming;
  // All of them were read again since.
  if (!waited) return;
  const views = new Map([...inv.views].filter(([, v]) => waited.has(v.kind)));
  for (const [key, v] of state.inventory) {
    const parent = v.parent ?? inv.views.get(key)?.parent;
    views.set(key, parent === v.parent ? v : { ...v, parent });
  }
  set(lists({ ...inv, views }));
}

/** Everything, or all but what takes too long: that comes after. */
export function loadWorkspace(): Promise<void> {
  loading ??= (async () => {
    try {
      lastRead = Date.now();
      const again = state.status === "ready";
      // The live feed's head before the projects are read: whatever's written after it is applied
      // on top, so nothing between the read and the stream is missed.
      let telling: ReturnType<typeof setTimeout> | undefined;
      let begun: (soFar: () => Inventory) => void;
      const begins = new Promise<() => Inventory>((go) => (begun = go));
      const inventory = loadInventory((soFar) => {
        begun(soFar);
        if (!again)
          telling ??= setTimeout(() => {
            telling = undefined;
            arrived(soFar());
          }, 50);
      }).finally(() => clearTimeout(telling));
      const head = await inTime(() => workspaceApi.feed({ latest: true })).then(
        (p) => p.next,
        () => null,
      );
      // Asked for by the page's HTML they'd be as old as the head, or older.
      forgetAsks(apiUrl("/v1/workspace/projects"));
      const projects = await inTime(() => workspaceApi.projects());
      const late = Promise.all([begins, new Promise((go) => setTimeout(go, LATE_MS))]).then(([soFar]) => soFar());
      // Read again, it has them all until the new ones are here.
      const inv = await (again ? inventory : Promise.race([inventory, late]));
      if (head !== null && cursor === null) cursor = head;
      const ids = new Set(projects.map((p) => p.id));
      const staged = Object.fromEntries(Object.entries(state.staged).filter(([id]) => ids.has(id)));
      set({ status: "ready", error: undefined, projects, early: undefined, ended: undefined, ...lists(inv), staged });
      if (!again) moveOn();
      void inventory.then((all) => {
        arrived(all);
        // And what came late cost.
        if (inv.coming) void spent.then(() => loadSpend());
        for (const [id, list] of Object.entries(state.staged)) for (const s of list) if (s.lost && s.phase === "staged" && [...all.views.values()].some((v) => v.kind === s.kind && v.name === s.name)) void workspace.deploy(id, s.id);
      });
      // What it all cost comes after what there is: nobody waits for a cost to see their projects.
      const spent = loadSpend();
      if (listeners.size) follow();
    } catch (e) {
      set({ status: "error", error: errorText(e) });
    } finally {
      loading = null;
    }
  })();
  return loading;
}

// ── keeping up ──
// What a teammate, the CLI or a bot makes arrives on the live feed (docs/workspace.md, "The live
// feed") and is applied in place. A full read stays as the safety net: every few minutes while the
// feed is open, once a minute while it isn't, when the tab comes back, never while it's hidden
// (Vercel revalidates on focus). A failed read keeps what's shown; the next one tries again.

const KEEP_UP_MS = 60_000;
/** With the live feed open: only a safety net. */
const RESYNC_MS = 5 * 60_000;
/** A tab hidden this long lets its stream go (a person's streams are few); it resumes from its cursor when it's back. */
const HIDDEN_MS = 60_000;
/** Coming back to the tab sooner than this after the last read reads nothing. */
const BACK_MS = 10_000;
let lastRead = 0;
const SPEND_MS = 5 * 60_000;
let spendRead = Date.now();

/** The same data as before keeps its object, so nothing that shows it renders again. */
const same = <T,>(a: T, b: T) => JSON.stringify(a) === JSON.stringify(b);
const sameViews = (a: ReadonlyMap<string, ResourceView>, b: ReadonlyMap<string, ResourceView>) => a.size === b.size && same([...a], [...b]);

export async function keepUp(): Promise<void> {
  if (state.status !== "ready" || loading || pending) return;
  const seq = writes;
  lastRead = Date.now();
  try {
    const [projects, read] = await Promise.all([inTime(() => workspaceApi.projects()), loadInventory()]);
    if (pending || writes !== seq || state.status !== "ready" || loading) return;
    const inv = keepUnread(read);
    const ids = new Set(projects.map((p) => p.id));
    const staged = Object.keys(state.staged).every((id) => ids.has(id)) ? state.staged : Object.fromEntries(Object.entries(state.staged).filter(([id]) => ids.has(id)));
    const lost = state.projects.filter((p) => !ids.has(p.id));
    set({
      projects: same(state.projects, projects) ? state.projects : projects,
      ...(lost.length && { ended: new Map([...(state.ended ?? []), ...lost.map((project) => [project.id, { project }] as const)]) }),
      inventory: sameViews(state.inventory, inv.views) ? state.inventory : inv.views,
      kinds: same([...state.kinds], [...inv.kinds]) ? state.kinds : inv.kinds,
      refused: same([...(state.refused ?? [])], [...(inv.refused ?? [])]) ? state.refused : (inv.refused ?? new Set()),
      unread: same([...(state.unread ?? [])], [...(inv.unread ?? [])]) ? state.unread : (inv.unread ?? new Set()),
      off: same([...(state.off ?? [])], [...(inv.off ?? [])]) ? state.off : inv.off,
      coming: undefined,
      staged,
    });
    // The month's spend moves slowly and is a read per resource: every few minutes.
    if (Date.now() - spendRead >= SPEND_MS) {
      spendRead = Date.now();
      void loadSpend(true);
    } else void loadSpend();
  } catch {
    // Kept as it was.
  }
}

const tick = () => {
  if (document.visibilityState !== "visible") return;
  if (Date.now() - lastRead >= (liveOpen ? RESYNC_MS : KEEP_UP_MS)) void keepUp();
  // What falls asleep or wakes says so nowhere but in its product's list.
  else void readPlaced(state.projects.flatMap((p) => p.resources));
};
let hiddenTimer: ReturnType<typeof setTimeout> | undefined;
const back = () => {
  clearTimeout(hiddenTimer);
  if (document.visibilityState !== "visible") {
    hiddenTimer = setTimeout(unfollow, HIDDEN_MS);
    return;
  }
  follow();
  if (Date.now() - lastRead >= BACK_MS) void keepUp();
};

// ── what's starting ──
// No event says that a database is up: while one on a canvas starts, its product's list is read
// again, soon at first and then less and less often.
const SOON_MS = 2_000;
const LATER_MS = 15_000;
let soonTimer: ReturnType<typeof setTimeout> | undefined;
let soonFor = new Set<string>();
let wait = SOON_MS;

/** Their products' lists, read again. */
async function readPlaced(all: readonly PlacedResource[]) {
  const kinds = all.map((r) => r.kind).filter((k) => state.kinds.has(k) && !state.refused?.has(k));
  if (!kinds.length || state.status !== "ready") return;
  const seq = writes;
  const read = await loadKinds(kinds).catch(() => null);
  if (!read || pending || writes !== seq) return;
  const inventory = readAgain(read);
  // One that didn't answer before does now.
  const unread = [...(state.unread ?? [])].filter((k) => !read.read.has(k));
  if (unread.length !== (state.unread?.size ?? 0) || !sameViews(state.inventory, inventory)) set({ inventory, unread: new Set(unread) });
}

function soon() {
  const all = listeners.size && state.status === "ready" ? state.projects.flatMap((p) => p.resources).filter((r) => withProvisioning(state.inventory.get(resourceKey(r)), r)?.state === "starting") : [];
  const keys = new Set(all.map(resourceKey));
  const another = [...keys].some((k) => !soonFor.has(k));
  soonFor = keys;
  if (soonTimer && !another && keys.size) return;
  clearTimeout(soonTimer);
  soonTimer = undefined;
  if (!keys.size) return;
  if (another) wait = SOON_MS;
  const mine = setTimeout(async () => {
    if (document.visibilityState === "visible") await readPlaced(all);
    // Another one started meanwhile: that has its own.
    if (soonTimer === mine) soonTimer = undefined;
    wait = Math.min(wait * 1.5, LATER_MS);
    soon();
  }, wait);
  soonTimer = mine;
}

// ── the live feed ──

/** Past the last event applied: where a reconnect resumes (opaque, the server's own). */
let cursor: string | null = null;
let stopLive: (() => void) | null = null;
let liveOpen = false;
let queued: LiveEvent[] = [];
let flushing: ReturnType<typeof setTimeout> | null = null;
/** Flushes run one after another, in the order the events came. */
let flushed: Promise<void> = Promise.resolve();
let freshTimer: ReturnType<typeof setTimeout> | undefined;

function follow() {
  if (stopLive || state.status !== "ready" || state.live === "paused") return;
  stopLive = streamSse(() => `${ROLL_API}${LIVE_FEED}${cursor !== null ? `?after=${encodeURIComponent(cursor)}` : ""}`, {
    headers: operatorHeaders,
    onOpen: (open) => {
      liveOpen = open;
    },
    // Signed out, a token revoked, or too many tabs: trying again won't help. The safety read
    // keeps going; the person may retry.
    stopOn: (status) => status === 401 || status === 403 || status === 429,
    onStopped: () => {
      stopLive = null;
      set({ live: "paused" });
    },
    onEvent: (e) => {
      if (e.event === "reset") {
        // A cursor the feed can't follow (from before what it keeps): read everything again, and
        // go on from the head. A credential that stopped working ends the stream; the reconnect says why.
        if (e.id) cursor = e.id;
        queued = [];
        void keepUp();
        return;
      }
      let ev: LiveEvent;
      try {
        ev = JSON.parse(e.data) as LiveEvent;
      } catch {
        return;
      }
      cursor = ev.cursor;
      queued.push(ev);
      // A burst (a reconnect's catch-up, a bot making five things) is one update.
      flushing ??= setTimeout(() => void flushLive(), 16);
    },
  });
}

function unfollow() {
  stopLive?.();
  stopLive = null;
  liveOpen = false;
}

/** The queued events applied in place, after every flush before them; what they name that this tab
 * hasn't read is read first, so a card never shows as missing between its placement and its
 * product's answer. */
export function flushLive(): Promise<void> {
  if (flushing) clearTimeout(flushing);
  flushing = null;
  const events = queued;
  queued = [];
  flushed = flushed.then(() => applyEvents(events)).catch(() => {});
  return flushed;
}

/** What's known, with these kinds' lists as they are now. */
function readAgain({ read, views }: Awaited<ReturnType<typeof loadKinds>>) {
  const inventory = new Map([...state.inventory].filter(([, v]) => !read.has(v.kind)));
  for (const v of views) inventory.set(resourceKey(v), { ...v, parent: v.parent ?? state.inventory.get(resourceKey(v))?.parent });
  return inventory;
}

async function applyEvents(events: LiveEvent[]): Promise<void> {
  if (!events.length || state.status !== "ready") return;
  const first = applyLive(state.projects, events, (k) => state.inventory.has(k), (k) => touching.has(k));
  // A list from before the event doesn't have what it's about.
  forgetAsks();
  const [read, fetched] = await Promise.all([
    first.kinds.size ? loadKinds(first.kinds).catch(() => null) : null,
    Promise.all([...first.read].map((id) => workspaceApi.project(id).catch(() => null))),
  ]);
  // Applied again on the projects as they are now (a write may have landed meanwhile).
  const a = applyLive(state.projects, events, (k) => state.inventory.has(k), (k) => touching.has(k));
  let projects = a.projects;
  for (const p of fetched) {
    if (!p || a.gone.has(p.id)) continue;
    projects = projects.some((q) => q.id === p.id) ? projects.map((q) => (q.id === p.id ? p : q)) : [...projects, p];
    a.arrived.add(p.id);
  }
  const fresh = new Set(a.arrived);
  for (const id of a.gone) fresh.delete(id);
  let inventory = state.inventory;
  if (read || a.forget.size) {
    inventory = new Map(read ? readAgain(read) : inventory);
    for (const k of a.forget) if (!read?.views.some((v) => resourceKey(v) === k)) inventory.delete(k);
  }
  const staged = a.gone.size ? Object.fromEntries(Object.entries(state.staged).filter(([id]) => !a.gone.has(id))) : state.staged;
  const ended = new Map(state.ended);
  for (const e of events) {
    const project = e.kind === "project.deleted" && (state.projects.find((p) => p.id === e.project) ?? ended.get(e.project)?.project);
    if (project) ended.set(e.project, { project, by: e.data.actor, at: e.at });
  }
  set({ projects, inventory, staged, ended, ...(fresh.size ? { fresh } : {}) });
  if (fresh.size) {
    clearTimeout(freshTimer);
    freshTimer = setTimeout(() => set({ fresh: undefined }), 1000);
  }
  if (a.list) void keepUp();
  void loadSpend();
}

/** The live feed, outside React (a page's own following starts with its first `useWorkspace`);
 * `retry` after it paused. */
export const liveFeed = {
  follow,
  stop: unfollow,
  retry() {
    set({ live: undefined });
    follow();
    void keepUp();
  },
  /** For a test: its events as if they'd come on the stream. */
  push(events: LiveEvent[]) {
    queued.push(...events);
    return flushLive();
  },
};
let timer: ReturnType<typeof setInterval> | undefined;

/** A kind whose list failed this time keeps what was read of it before (a blip isn't a deletion). */
function keepUnread(inv: Awaited<ReturnType<typeof loadInventory>>) {
  if (!inv.unread?.size) return inv;
  const views = new Map(inv.views);
  const unread = new Set(inv.unread);
  for (const [k, v] of state.inventory) {
    if (!inv.unread.has(v.kind)) continue;
    views.set(k, v);
    // Read before: known, only not fresh.
    unread.delete(v.kind);
  }
  return { ...inv, views, unread };
}

export async function refreshInventory() {
  set(lists(keepUnread(await loadInventory())));
}

/** The id of the bucket a deleted one's card is placed for. */
export const newer = async (card?: PlacedResource) =>
  card?.deleted ? (await (await import("./storage-api")).storageApi.bucket(card.ref)).id : undefined;

export const workspace = {
  /** `org` (`org_…`): in the org's namespace (docs/orgs.md). */
  async createProject(name: string, look: { description?: string; icon?: WorkspaceIcon | null; org?: string } = {}) {
    const p = await writing(() => workspaceApi.create(name, look));
    set({ projects: [...state.projects, p] });
    return p;
  },
  async update(id: string, patch: { name?: string; description?: string; icon?: WorkspaceIcon | null }) {
    const p = await writing(() => workspaceApi.update(id, patch));
    withProject(id, () => p);
  },
  /** `confirm` is the project's name, typed by the person deleting it. */
  /** What the server says of one project now. */
  async reread(id: string) {
    const p = await workspaceApi.project(id);
    withProject(id, () => p);
  },

  async removeProject(id: string, confirm?: string) {
    await writing(() => workspaceApi.remove(id, confirm));
    const { [id]: _, ...staged } = state.staged;
    set({ projects: state.projects.filter((p) => p.id !== id), staged });
  },

  /**
   * Moves cards that are here, and the secrets' (`secrets`), for everybody and in one write: at once on
   * screen, and back to where they're kept when it fails. `missing`: those that aren't here any more.
   */
  async arrange(projectId: string, to: Readonly<Record<string, Spot>>): Promise<string[]> {
    const own = (key: string) => (key === "secrets" ? `${projectId}:secrets` : key);
    const keys = Object.keys(to);
    const put = (spots: Readonly<Record<string, Spot | null>>) => withProject(projectId, (p) => putAt(p, spots));
    const here = state.projects.find((p) => p.id === projectId);
    for (const key of keys) {
      if (touching.has(own(key))) continue;
      const at = here && spotOf(here, key);
      kept.set(own(key), at ? { x: at.x, y: at.y } : null);
    }
    put(to);
    keepMoving(projectId, (all) => ({ ...all, ...Object.fromEntries(keys.map((key) => [key, { at: Date.now(), from: all[key] ? [...all[key].from, all[key].to] : [kept.get(own(key)) ?? null], to: to[key] }])) }));
    const heard = () => keepMoving(projectId, (all) => Object.fromEntries(Object.entries(all).filter(([key, move]) => !(key in to) || !sameSpot(move.to, to[key]))));
    try {
      const { missing } = await writing(() => workspaceApi.arrange(projectId, to), ...keys.map(own));
      for (const key of keys) kept.set(own(key), to[key]);
      heard();
      return missing;
    } catch (e) {
      // A page that's going away hears a failure too, and isn't there any more by then.
      setTimeout(heard);
      // Moved again meanwhile: that one's answer says where it stays.
      put(Object.fromEntries(keys.filter((key) => !touching.has(own(key))).map((key) => [key, kept.get(own(key)) ?? null])));
      throw e;
    }
  },

  /** Adds a resource, at once on screen; the server's answer settles it. */
  async place(projectId: string, kind: ResourceKind, ref: string, x: number, y: number) {
    const k = resourceKey({ kind, ref });
    const on = state.projects.find((p) => p.resources.some((r) => resourceKey(r) === k));
    const was = on?.resources.find((r) => resourceKey(r) === k);
    /** On that project's canvas and no other's; nothing else changes. */
    const put = (id?: string, r?: PlacedResource) =>
      set({
        projects: state.projects.map((p) => {
          const rest = p.resources.filter((o) => resourceKey(o) !== k);
          if (r && p.id === id) return { ...p, resources: [...rest, r] };
          return rest.length === p.resources.length ? p : { ...p, resources: rest };
        }),
      });
    put(projectId, { ...was, deleted: undefined, kind, ref, x, y, added_at: on?.id === projectId ? was!.added_at : Date.now() });
    try {
      const target = await newer(was);
      await writing(() => workspaceApi.place(projectId, kind, ref, x, y, target), k);
      if (!state.spend.has(k)) void loadSpend();
    } catch (e) {
      put(on?.id, was);
      throw e;
    }
  },
  async unplace(projectId: string, kind: ResourceKind, ref: string) {
    const k = resourceKey({ kind, ref });
    const before = state.projects;
    withProject(projectId, (p) => ({ ...p, resources: p.resources.filter((r) => resourceKey(r) !== k) }));
    try {
      await writing(() => workspaceApi.unplace(projectId, kind, ref), k);
    } catch (e) {
      set({ projects: before });
      throw e;
    }
  },

  /** A resource its product made and placed itself (a service: rolld puts its card where it was asked). */
  added(projectId: string, view: ResourceView, x: number, y: number) {
    const k = resourceKey(view);
    set({ inventory: new Map(state.inventory).set(k, view) });
    withProject(projectId, (p) => ({
      ...p,
      resources: [...p.resources.filter((r) => resourceKey(r) !== k), { kind: view.kind, ref: view.ref, x, y, added_at: Date.now() }],
    }));
    if (!state.spend.has(k)) void loadSpend();
  },
  /** Fresher views of some resources (a service's state, polled while the canvas shows it). */
  refreshViews(views: ResourceView[]) {
    const changed = views.filter((v) => JSON.stringify(state.inventory.get(resourceKey(v))) !== JSON.stringify(v));
    if (!changed.length) return;
    const inventory = new Map(state.inventory);
    for (const v of changed) inventory.set(resourceKey(v), v);
    set({ inventory });
  },
  /** A resource its product deleted (and took off its canvas). */
  forget(kind: ResourceKind, ref: string) {
    const k = resourceKey({ kind, ref });
    const inventory = new Map(state.inventory);
    inventory.delete(k);
    set({ inventory, projects: state.projects.map((p) => ({ ...p, resources: p.resources.filter((r) => resourceKey(r) !== k) })) });
  },

  /** A new resource on the canvas, made only on Deploy; `at`: where it was asked for (else the next free spot). */
  stage(projectId: string, kind: ResourceKind, name: string, at?: { x: number; y: number }, link?: Staged["link"], like?: Like): Staged {
    const p = state.projects.find((q) => q.id === projectId);
    const taken = [...(p?.resources ?? []), ...(state.staged[projectId] ?? [])];
    const s: Staged = { id: `stg_${Math.random().toString(36).slice(2, 10)}`, kind, name, ...(at ?? freeSpot(taken)), phase: "staged", ...(link ? { link } : {}), ...(like ? { like } : {}) };
    set({ staged: { ...state.staged, [projectId]: [...(state.staged[projectId] ?? []), s] } });
    return s;
  },
  updateStaged(projectId: string, id: string, patch: Partial<Staged>) {
    set({ staged: { ...state.staged, [projectId]: (state.staged[projectId] ?? []).map((s) => (s.id === id ? { ...s, ...patch } : s)) } });
  },
  /** What was made and isn't in its project yet keeps a card there that says so, and puts it in. */
  unplaced(projectId: string, kind: ResourceKind, name: string, at: { x: number; y: number }, { ref, called, message: error }: PlaceError) {
    workspace.updateStaged(projectId, workspace.stage(projectId, kind, called ?? name, at).id, { phase: "failed", ref, error });
  },
  unstage(projectId: string, id?: string) {
    set({ staged: { ...state.staged, [projectId]: (state.staged[projectId] ?? []).filter((s) => id !== undefined && s.id !== id) } });
  },

  /**
   * Creates a resource in its product (unless `made` names one already) and places it on the project's canvas, at `at`
   * or the free spot beside it; its ref. A failed placing throws a {@link PlaceError} with the ref.
   */
  async make(projectId: string, kind: ResourceKind, asked: string, at: Spot | (() => Spot), { made, like, lost, tell }: { made?: string; like?: Like; lost?: boolean; tell?: Told } = {}) {
    const { ref, name, outside } = made ? { ref: made, name: asked } : await makeOnce(projectId, kind, asked, like, lost, tell);
    // Its card takes the place of the one that waited for it, and another try places this one.
    if (!made) tell?.({ ref });
    const k = resourceKey({ kind, ref });
    const on = state.projects.find((p) => p.id === projectId);
    const { x, y } = spotNear([...(on?.resources.filter((r) => resourceKey(r) !== k) ?? []), ...(on?.secrets_at ? [on.secrets_at] : [])], typeof at === "function" ? at() : at);
    try {
      // A product that puts what's made on the canvas itself leaves only its spot to say, which more people may.
      const target = await newer(state.projects.flatMap((p) => p.resources).find((r) => resourceKey(r) === k));
      const { missing } = target ? { missing: [k] } : await writing(() => workspaceApi.arrange(projectId, { [k]: { x, y } }), k);
      if (missing.length) await writing(() => workspaceApi.place(projectId, kind, ref, x, y, target), k);
    } catch (e) {
      // rolld tried it first, and its reason is the first one.
      throw new PlaceError(ref, outside ? new Error(outside) : e, name);
    }
    // Known as being made until its product's list is read again, never as missing.
    if (!state.inventory.has(k)) set({ inventory: new Map(state.inventory).set(k, { kind, ref, name, sub: KIND_BLURB[kind], state: "starting", stateLabel: "Creating", meta: "", stats: [], facts: [] }) });
    // The live feed may have brought it already.
    withProject(projectId, (p) => ({ ...p, resources: [...p.resources.filter((r) => resourceKey(r) !== k), { kind, ref, x, y, added_at: Date.now() }] }));
    return ref;
  },

  /**
   * Creates every staged resource (or just `only`) in its product and places it where its card is.
   * Failures stay staged, with the reason. One made but not linked to the service it was asked
   * for from is on the canvas all the same: what went wrong comes back, to be said, with the refs
   * of what was `made` by the ids they were staged under.
   */
  async deploy(projectId: string, only?: string): Promise<{ made: ReadonlyMap<string, string>; unlinked: string[] }> {
    const todo = (state.staged[projectId] ?? []).filter((s) => s.phase !== "creating" && (only === undefined || s.id === only));
    const unlinked: string[] = [];
    const made = new Map<string, string>();
    for (const s of todo) workspace.updateStaged(projectId, s.id, { phase: "creating", error: undefined });
    await Promise.all(
      todo.map(async (s) => {
        // It may have been moved, or joined to an app, while it was being made.
        const now = () => state.staged[projectId]?.find((now) => now.id === s.id) ?? s;
        try {
          const ref = await workspace.make(projectId, s.kind, s.name, now, { made: s.ref, like: s.like, lost: s.lost, tell: (is) => workspace.updateStaged(projectId, s.id, is) });
          const { link, name } = now();
          made.set(s.id, ref);
          workspace.unstage(projectId, s.id);
          if (link) await servicesApi.link(link.service, link.kind, ref, undefined, undefined, link.access).catch((e: unknown) => unlinked.push(`${name} was made, but not linked: ${inWords(errorText(e))}`));
        } catch (e) {
          workspace.updateStaged(projectId, s.id, { phase: "failed", error: cardText(e), ...(e instanceof PlaceError ? { ref: e.ref } : {}) });
        }
      }),
    );
    await refreshInventory().catch(() => {});
    void loadSpend();
    return { made, unlinked };
  },
};

/** The state now, outside React. */
export const workspaceState = () => state;

const subscribe = (l: () => void) => {
  listeners.add(l);
  if (listeners.size === 1) {
    timer = setInterval(tick, KEEP_UP_MS);
    document.addEventListener("visibilitychange", back);
    follow();
    soon();
  }
  return () => {
    listeners.delete(l);
    if (!listeners.size) {
      clearInterval(timer);
      clearTimeout(hiddenTimer);
      document.removeEventListener("visibilitychange", back);
      unfollow();
      soon();
    }
  };
};

const serverState: WorkspaceState = { status: "loading", projects: [], inventory: new Map(), kinds: new Set(), refused: new Set(), spend: new Map(), staged: {} };

/** The workspace, loading it the first time anything asks. */
export function useWorkspace(): WorkspaceState {
  const s = useSyncExternalStore(subscribe, () => state, () => serverState);
  useEffect(() => {
    if (state.status !== "ready" && !loading) void loadWorkspace();
  }, []);
  return s;
}

/** This month's spend for a set of resources: the sum, whether every figure is in yet, and
 *  whether one couldn't be read (`null`: the sum is then a floor, never said as the whole). */
export function spendOf(s: WorkspaceState, resources: Pick<PlacedResource, "kind" | "ref" | "shared_from">[]) {
  let usd = 0;
  let pending = false;
  let unread = false;
  for (const r of resources) {
    if (r.shared_from) continue;
    const v = s.spend.get(resourceKey(r));
    if (v === undefined) pending = true;
    else if (v === null) unread = true;
    else usd += v;
  }
  return { usd, pending, unread };
}
