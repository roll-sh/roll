/**
 * The workspace as the dashboard holds it: projects (rolld's `/v1/workspace`), every product's
 * resources, this month's spend per placed resource, and each project's staged additions (new
 * resources that exist only here until Deploy creates them). One store for the sidebar, the home
 * page and the canvas, so a card dragged on the canvas moves in the sidebar's map too.
 */

import { useEffect, useSyncExternalStore } from "react";
import type { LinkKind } from "./apps-api";
import { servicesApi } from "./apps-services";
import { workspaceApi, type ResourceKind, type WorkspaceIcon, type WorkspaceProject } from "./workspace-api";
import {
  createResource,
  freeSpot,
  loadInventory,
  monthOf,
  resourceKey,
  spentThisMonth,
  type ResourceView,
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
  /** Asked for from a service's card: linked to it as soon as it's made (the canvas joins them meanwhile). */
  link?: { service: string; kind: LinkKind };
}

export interface WorkspaceState {
  status: "loading" | "ready" | "error";
  error?: string;
  projects: WorkspaceProject[];
  inventory: Map<string, ResourceView>;
  /** The kinds whose product this rolld runs (what Add offers). */
  kinds: Set<ResourceKind>;
  /** The kinds whose list this person was refused: their placed cards aren't missing. */
  refused?: Set<ResourceKind>;
  /** The kinds whose list failed otherwise: their cards aren't missing, only not read. */
  unread?: Set<ResourceKind>;
  /** USD this month per `kind:ref`; absent while loading, null when the product couldn't say. */
  spend: Map<string, number | null>;
  staged: Record<string, Staged[]>;
}

// Staged additions live in this browser until Deploy makes them, so a reload keeps them.
const STAGED_KEY = "roll.workspace.staged";

function savedStaged(): Record<string, Staged[]> {
  try {
    const raw = typeof localStorage === "undefined" ? null : localStorage.getItem(STAGED_KEY);
    const saved = raw ? (JSON.parse(raw) as Record<string, Staged[]>) : {};
    // One that was being made when the page went away is staged again (Deploy says if it exists).
    return Object.fromEntries(Object.entries(saved).map(([p, list]) => [p, list.map((s) => ({ ...s, phase: s.phase === "creating" ? "staged" : s.phase }))]));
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
async function writing<T>(f: () => Promise<T>): Promise<T> {
  pending++;
  writes++;
  try {
    return await f();
  } finally {
    pending--;
    writes++;
  }
}

function set(next: Partial<WorkspaceState>) {
  if (next.staged && next.staged !== state.staged) saveStaged(next.staged);
  state = { ...state, ...next };
  for (const l of listeners) l();
}

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A resource its product made that couldn't be placed on the canvas: `ref` exists. */
export class PlaceError extends Error {
  constructor(
    readonly ref: string,
    cause: unknown,
  ) {
    super(`made, but not placed on the canvas: ${errorText(cause)}`);
  }
}

function withProject(id: string, f: (p: WorkspaceProject) => WorkspaceProject) {
  set({ projects: state.projects.map((p) => (p.id === id ? f(p) : p)) });
}

// Each placed resource's spend arrives on its own, often milliseconds apart: they're shown together,
// those within 50 ms in one update, so a project of eight resources isn't eight renders of Home.
const arrivedSpend = new Map<string, number | null>();
let spendFlush: ReturnType<typeof setTimeout> | null = null;
function flushSpend() {
  if (spendFlush) clearTimeout(spendFlush);
  spendFlush = null;
  if (!arrivedSpend.size) return;
  const spend = new Map(state.spend);
  for (const [k, v] of arrivedSpend) spend.set(k, v);
  arrivedSpend.clear();
  set({ spend });
}

/** `again`: every placed resource's, not only those not read yet (the month goes on). */
async function loadSpend(again = false) {
  const month = monthOf(new Date());
  const placed = state.projects.flatMap((p) => p.resources.map((r) => ({ ...r, project: p.id }))).filter((r) => again || (!state.spend.has(resourceKey(r)) && !arrivedSpend.has(resourceKey(r))));
  await Promise.all(
    placed.map(async (r) => {
      const v = await spentThisMonth(r.kind, r.ref, month, r.project).catch(() => null);
      arrivedSpend.set(resourceKey(r), v);
      spendFlush ??= setTimeout(flushSpend, 50);
    }),
  );
  flushSpend();
}

export function loadWorkspace(): Promise<void> {
  loading ??= (async () => {
    try {
      lastRead = Date.now();
      const [projects, inv] = await Promise.all([workspaceApi.projects(), loadInventory()]);
      const ids = new Set(projects.map((p) => p.id));
      const staged = Object.fromEntries(Object.entries(state.staged).filter(([id]) => ids.has(id)));
      set({ status: "ready", error: undefined, projects, inventory: inv.views, kinds: inv.kinds, refused: inv.refused ?? new Set(), unread: inv.unread ?? new Set(), staged });
      void loadSpend();
    } catch (e) {
      set({ status: "error", error: errorText(e) });
    } finally {
      loading = null;
    }
  })();
  return loading;
}

// ── keeping up ──
// What a teammate, the CLI or an agent makes, and every resource's state, change without this tab:
// read again when the tab comes back and once a minute while it's visible (Vercel revalidates on
// focus). A failed read keeps what's shown; the next one tries again.

const KEEP_UP_MS = 60_000;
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
    const [projects, read] = await Promise.all([workspaceApi.projects(), loadInventory()]);
    if (pending || writes !== seq || state.status !== "ready" || loading) return;
    const inv = keepUnread(read);
    const ids = new Set(projects.map((p) => p.id));
    const staged = Object.keys(state.staged).every((id) => ids.has(id)) ? state.staged : Object.fromEntries(Object.entries(state.staged).filter(([id]) => ids.has(id)));
    set({
      projects: same(state.projects, projects) ? state.projects : projects,
      inventory: sameViews(state.inventory, inv.views) ? state.inventory : inv.views,
      kinds: same([...state.kinds], [...inv.kinds]) ? state.kinds : inv.kinds,
      refused: same([...(state.refused ?? [])], [...(inv.refused ?? [])]) ? state.refused : (inv.refused ?? new Set()),
      unread: same([...(state.unread ?? [])], [...(inv.unread ?? [])]) ? state.unread : (inv.unread ?? new Set()),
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
  if (document.visibilityState === "visible" && Date.now() - lastRead >= KEEP_UP_MS) void keepUp();
};
const back = () => {
  if (document.visibilityState === "visible" && Date.now() - lastRead >= BACK_MS) void keepUp();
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
  const inv = keepUnread(await loadInventory());
  set({ inventory: inv.views, kinds: inv.kinds, refused: inv.refused ?? new Set(), unread: inv.unread ?? new Set() });
}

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
  async removeProject(id: string, confirm?: string) {
    await writing(() => workspaceApi.remove(id, confirm));
    const { [id]: _, ...staged } = state.staged;
    set({ projects: state.projects.filter((p) => p.id !== id), staged });
  },

  /** Moves a card (or adds a resource), at once on screen; the server's answer settles it. */
  async place(projectId: string, kind: ResourceKind, ref: string, x: number, y: number) {
    const k = resourceKey({ kind, ref });
    const before = state.projects;
    const now = Date.now();
    set({
      projects: state.projects.map((p) => {
        const rest = p.resources.filter((r) => resourceKey(r) !== k);
        if (p.id !== projectId) return rest.length === p.resources.length ? p : { ...p, resources: rest };
        const old = p.resources.find((r) => resourceKey(r) === k);
        return { ...p, resources: [...rest, { kind, ref, x, y, added_at: old?.added_at ?? now }] };
      }),
    });
    try {
      await writing(() => workspaceApi.place(projectId, kind, ref, x, y));
      if (!state.spend.has(k)) void loadSpend();
    } catch (e) {
      set({ projects: before });
      throw e;
    }
  },
  async unplace(projectId: string, kind: ResourceKind, ref: string) {
    const k = resourceKey({ kind, ref });
    const before = state.projects;
    withProject(projectId, (p) => ({ ...p, resources: p.resources.filter((r) => resourceKey(r) !== k) }));
    try {
      await writing(() => workspaceApi.unplace(projectId, kind, ref));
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
  stage(projectId: string, kind: ResourceKind, name: string, at?: { x: number; y: number }, link?: Staged["link"]): Staged {
    const p = state.projects.find((q) => q.id === projectId);
    const taken = [...(p?.resources ?? []), ...(state.staged[projectId] ?? [])];
    const s: Staged = { id: `stg_${Math.random().toString(36).slice(2, 10)}`, kind, name, ...(at ?? freeSpot(taken)), phase: "staged", ...(link ? { link } : {}) };
    set({ staged: { ...state.staged, [projectId]: [...(state.staged[projectId] ?? []), s] } });
    return s;
  },
  updateStaged(projectId: string, id: string, patch: Partial<Staged>) {
    set({ staged: { ...state.staged, [projectId]: (state.staged[projectId] ?? []).map((s) => (s.id === id ? { ...s, ...patch } : s)) } });
  },
  unstage(projectId: string, id?: string) {
    set({ staged: { ...state.staged, [projectId]: (state.staged[projectId] ?? []).filter((s) => id !== undefined && s.id !== id) } });
  },

  /** Creates a resource in its product (unless `made` names one already) and places it on the project's canvas at `at`; its ref. A failed placing throws a {@link PlaceError} with the ref. */
  async make(projectId: string, kind: ResourceKind, name: string, at: { x: number; y: number }, made?: string) {
    const ref = made ?? (await createResource(kind, name, projectId));
    try {
      await writing(() => workspaceApi.place(projectId, kind, ref, at.x, at.y));
    } catch (e) {
      throw new PlaceError(ref, e);
    }
    withProject(projectId, (p) => ({ ...p, resources: [...p.resources, { kind, ref, x: at.x, y: at.y, added_at: Date.now() }] }));
    return ref;
  },

  /**
   * Creates every staged resource (or just `only`) in its product and places it where its card is.
   * Failures stay staged, with the reason. One made but not linked to the service it was asked
   * for from is on the canvas all the same: what went wrong comes back, to be said.
   */
  async deploy(projectId: string, only?: string): Promise<string[]> {
    const todo = (state.staged[projectId] ?? []).filter((s) => s.phase !== "creating" && (only === undefined || s.id === only));
    const unlinked: string[] = [];
    for (const s of todo) workspace.updateStaged(projectId, s.id, { phase: "creating", error: undefined });
    await Promise.all(
      todo.map(async (s) => {
        try {
          const ref = await workspace.make(projectId, s.kind, s.name, s, s.ref);
          workspace.unstage(projectId, s.id);
          if (s.link) await servicesApi.link(s.link.service, s.link.kind, ref).catch((e: unknown) => unlinked.push(`${s.name} was made, but not linked: ${errorText(e)}`));
        } catch (e) {
          workspace.updateStaged(projectId, s.id, { phase: "failed", error: errorText(e), ...(e instanceof PlaceError ? { ref: e.ref } : {}) });
        }
      }),
    );
    await refreshInventory().catch(() => {});
    void loadSpend();
    return unlinked;
  },
};

/** The state now, outside React. */
export const workspaceState = () => state;

const subscribe = (l: () => void) => {
  listeners.add(l);
  if (listeners.size === 1) {
    timer = setInterval(tick, KEEP_UP_MS);
    document.addEventListener("visibilitychange", back);
  }
  return () => {
    listeners.delete(l);
    if (!listeners.size) {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", back);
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
export function spendOf(s: WorkspaceState, resources: { kind: ResourceKind; ref: string }[]) {
  let usd = 0;
  let pending = false;
  let unread = false;
  for (const r of resources) {
    const v = s.spend.get(resourceKey(r));
    if (v === undefined) pending = true;
    else if (v === null) unread = true;
    else usd += v;
  }
  return { usd, pending, unread };
}
