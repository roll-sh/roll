/**
 * The app's context (docs/orgs.md): the person's own namespace or one of their orgs, for what belongs
 * to one of them (whose billing shows, where a new project goes). It goes with the desk they're on
 * (`lib/desks.ts`), which says what the lists show. One store for the orgs the person is in, read once and again after
 * anything changes them (making an org, accepting an invite, leaving).
 *
 * The context is a per-browser convenience (localStorage): it chooses what to show, never what
 * anyone may do, which the API decides on every request.
 */

import { createContext, useContext, useEffect, useMemo, useSyncExternalStore } from "react";
import type { Repo } from "./code-api";
import { orgsApi, type Org } from "./orgs-api";
import type { WorkspaceProject } from "./workspace-api";
import { placedIn, resourceKey } from "./resource-key";
import type { ResourceView } from "./workspace-resources";

/** `personal`, or an org's id (`org_…`). */
export type Scope = "personal" | `org_${string}`;

export interface OrgsState {
  status: "loading" | "ready" | "error";
  orgs: Org[];
  scope: Scope;
}

const KEY = "roll.app.scope";

function saved(): Scope {
  try {
    const v = typeof localStorage === "undefined" ? null : localStorage.getItem(KEY);
    return v && v.startsWith("org_") ? (v as Scope) : "personal";
  } catch {
    return "personal";
  }
}

let state: OrgsState = { status: "loading", orgs: [], scope: "personal" };
let started = false;
let loading: Promise<void> | null = null;
const listeners = new Set<() => void>();
const serverState: OrgsState = state;

function set(next: Partial<OrgsState>) {
  state = { ...state, ...next };
  listeners.forEach((l) => l());
}

/** Read the person's orgs (again). A context naming an org they've left goes back to personal. */
export function loadOrgs(): Promise<void> {
  loading ??= orgsApi
    .list()
    .then(
      (orgs) => {
        const sorted = [...orgs].sort((a, b) => a.name.localeCompare(b.name));
        set({ status: "ready", orgs: sorted, scope: state.scope !== "personal" && !sorted.some((o) => o.id === state.scope) ? "personal" : state.scope });
      },
      () => set({ status: "error" }),
    )
    .finally(() => {
      loading = null;
    });
  return loading;
}

/** Show `scope`'s things in the app. */
export function setScope(scope: Scope) {
  try {
    if (scope === "personal") localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, scope);
  } catch {
    // No storage (a private window): the context lasts until the page closes.
  }
  set({ scope });
}

/** An org the person just made or joined, in the list at once; `use` makes it the context too. */
export function addOrg(org: Org, use = false) {
  const orgs = [...state.orgs.filter((o) => o.id !== org.id), org].sort((a, b) => a.name.localeCompare(b.name));
  set({ orgs, status: "ready" });
  if (use) setScope(org.id as Scope);
}

/** For tests: back to the start. */
export function resetOrgs(next: Partial<OrgsState> = {}) {
  started = false;
  loading = null;
  state = { status: "loading", orgs: [], scope: "personal", ...next };
  listeners.forEach((l) => l());
}

/** The store as it is now, outside React. */
export const orgsState = () => state;

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};
/** Each time the orgs or the context change (the desks follow: `lib/desks.ts`). */
export const subscribeOrgs = subscribe;

/** The context of a part that's drawn for another desk than the one they're on (components/desks/ahead.tsx). */
export const ScopeOf = createContext<Scope | null>(null);

export function useOrgs(): OrgsState {
  const of = useContext(ScopeOf);
  const s = useSyncExternalStore(subscribe, () => state, () => serverState);
  useEffect(() => {
    if (started) return;
    started = true;
    // The context kept from last time, once the browser is here (never during the server's render).
    if (state.scope === "personal") {
      const kept = saved();
      if (kept !== "personal") set({ scope: kept });
    }
    void loadOrgs();
  }, []);
  return useMemo(() => (of && of !== s.scope ? { ...s, scope: of } : s), [s, of]);
}

/** The org the context names, if it's one the person is in. */
export function scopedOrg(s: Pick<OrgsState, "orgs" | "scope">): Org | null {
  return s.scope === "personal" ? null : (s.orgs.find((o) => o.id === s.scope) ?? null);
}

/**
 * Whether a project is in the context: an org's are those in its namespace; personal is everything
 * else the person sees (their own, the operator's, other people's they were invited to).
 */
export function projectInScope(p: Pick<WorkspaceProject, "owner">, scope: Scope): boolean {
  const owner = p.owner ?? "";
  return scope === "personal" ? !owner.startsWith("org_") : owner === scope;
}

/** Whose a project is, for a row that isn't the context's own: a picture's `name` (none: someone else's) and what to call them. */
export interface Whose {
  kind: "org" | "me" | "person";
  name: string | null;
  label: string;
}

/**
 * Who a project belongs to, when that isn't who the sidebar stands in: another org (one the person
 * isn't in too, for a project they were invited to), themselves while they're in an org, or
 * another person. `null` for the context's own, which needs no saying.
 */
export function whoseProject(p: Pick<WorkspaceProject, "owner" | "org" | "shared_with">, s: { orgs: readonly Org[]; scope: Scope | null }, me: { id: string; handle: string } | null): Whose | null {
  const owner = p.owner ?? "";
  if (owner.startsWith("org_")) {
    if (owner === s.scope) return null;
    const org = s.orgs.find((o) => o.id === owner) ?? p.org;
    return org ? { kind: "org", name: org.name, label: org.display_name || org.name } : { kind: "person", name: null, label: "Shared with you" };
  }
  // The operator's are everyone's who sees them.
  if (!owner || !me) return null;
  if (owner !== me.id) {
    const by = (p.shared_with?.find((x) => x.id === s.scope) ?? p.shared_with?.[0])?.by;
    return { kind: "person", name: by ?? null, label: by ? `Shared by ${by}` : "Shared with you" };
  }
  return s.scope === "personal" ? null : { kind: "me", name: me.handle, label: me.handle };
}

/** The same for a bot, which knows its owner by name. */
export function whoseBot(owner: string, s: { orgs: readonly Org[]; scope: Scope | null }, me: string | null): Whose | null {
  const same = (name: string) => name.toLowerCase() === owner.toLowerCase();
  const org = s.orgs.find((o) => same(o.name));
  if (org) return org.id === s.scope ? null : { kind: "org", name: org.name, label: org.display_name || org.name };
  return me && same(me) && s.scope !== "personal" ? { kind: "me", name: me, label: me } : null;
}

/** Whether a repository is in the context: under the org's name, or anyone's in the person's own. */
export function repoInScope(r: Pick<Repo, "owner">, scope: Scope, orgs: Pick<Org, "id" | "name">[]): boolean {
  return scope === "personal" || orgs.find((o) => o.id === scope)?.name === r.owner;
}

/**
 * What a context's Home reads: its projects, the resources on them (and, in the person's own, what's
 * on no project), what's on no project, and whether a project's secrets are its to list (one the
 * workspace doesn't know, such as a deleted one, is the person's own). An org's Home shows nothing
 * of a person's own, and theirs nothing of an org's.
 */
export function inContext(all: WorkspaceProject[], inventory: Map<string, ResourceView>, scope: Scope) {
  return among(all, inventory, (p) => projectInScope(p, scope), scope === "personal");
}

/** The same for any of the projects (a desk's); `personal`: with what's the person's own and on no project. */
export function among(all: WorkspaceProject[], inventory: Map<string, ResourceView>, own: (p: WorkspaceProject) => boolean, personal: boolean) {
  const projects = all.filter(own);
  const placed = placedIn(all);
  const ours = placedIn(projects);
  const known = new Set(all.map((p) => p.id));
  const scoped = new Set(projects.map((p) => p.id));
  // A branch whose parent (or its parent's parent) a project holds is that resource's (a preview's
  // copy, a dev branch), not a stray: counted, never listed as "Not in a project".
  const underPlaced = (v: ResourceView) => {
    let at: ResourceView | undefined = v;
    for (let hops = 0; at?.parent && hops < 8; hops++) {
      const up = resourceKey({ kind: at.kind, ref: at.parent });
      if (placed.has(up)) return true;
      at = inventory.get(up);
    }
    return false;
  };
  // What an app in a project is built from is that project's too, whether it has a card or not.
  const built = new Set([...placed].flatMap((key) => inventory.get(key)?.builds ?? []));
  const unplaced = personal ? [...inventory.values()].filter((v) => !placed.has(resourceKey(v))) : [];
  return {
    projects,
    inventory: new Map([...inventory].filter(([k]) => ours.has(k) || (personal && !placed.has(k)))),
    loose: unplaced.filter((v) => v.kind !== "ci" && !underPlaced(v) && !(v.kind === "repo" && built.has(v.ref))),
    /** How many resources are branches of a project's resource (counted in `inventory`, not listed). */
    branches: unplaced.filter(underPlaced).length,
    shows: (project: string) => scoped.has(project) || (personal && !known.has(project)),
  };
}

/**
 * A page about one owner selects its context (Vercel's team in the URL): an org's billing is that
 * org's, so the sidebar and Home follow. A project's page doesn't: the sidebar lists it wherever
 * it's from, saying whose it is (`whoseProject`), and stays as it was. `owner` is `usr_…` (or
 * `"me"`) for the person's own (`"personal"`), `org_…` for an org they're in; `null` says nothing yet. Anything else
 * (an org they aren't in, still loading) leaves the context as it is.
 */
export function useFollowScope(owner: string | null | undefined) {
  const orgs = useOrgs();
  const want: Scope | null = owner == null ? null : owner.startsWith("org_") ? (orgs.orgs.some((o) => o.id === owner) ? (owner as Scope) : null) : "personal";
  useEffect(() => {
    if (want && want !== state.scope) setScope(want);
  }, [want]);
}
