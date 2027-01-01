/**
 * Desks (docs/desks.md): the dashboard a piece at a time. A desk is a name, an icon and what's on
 * it: everything of the person's own or of an org, or single projects and bots. The sidebar and Home
 * show the current desk's things only, a swipe on the sidebar goes to the next one, and each keeps
 * where the person was on it. They start with one for themselves and one for each org they're in.
 *
 * A desk chooses what to show, never what anyone may do (the API decides that on every request), and
 * deleting one deletes nothing that was on it. They're kept in this browser, for each account.
 *
 * The app's context (`lib/org-scope.ts`) follows the desk: whose billing the sidebar reads, and where
 * a new project goes. Something that sets the context (an org's billing page) goes to a desk with it.
 */

import { createContext, useContext, useEffect, useMemo, useSyncExternalStore } from "react";
import type { PanelView } from "./bots-panel";
import { among, orgsState, setScope, subscribeOrgs, useOrgs, type Scope } from "./org-scope";
import type { IdentityColor } from "./agents-api";
import type { Org } from "./orgs-api";
import type { WorkspaceProject } from "./workspace-api";
import type { ResourceView } from "./workspace-resources";

export interface Desk {
  /** `personal` or an org's id for the ones roll makes, `dsk_…` for the person's own, `new` for the one being made. */
  id: string;
  /** Empty: it's called what its org is. */
  name: string;
  /** One of `components/desks/desk-icons.tsx`'s, by name. Null: its org's picture. */
  icon: string | null;
  /** An emoji in the icon's place. */
  emoji?: string;
  /** Their own picture in its place: a small square one, as a `data:` URL. */
  image?: string;
  /** What its icon and its mark are coloured with. */
  color?: IdentityColor;
  /** Everything of these is on it, what's made later too. */
  all: Scope[];
  /** Single projects and bots, by id. */
  projects: string[];
  bots: string[];
  /** Of `all`'s, the projects and bots that aren't on it. */
  not: string[];
  /** Which of `all` the app's context was, last. */
  scope?: Scope;
  /** A temporary one: when it was made to last, and when it goes (ms). */
  life?: { from: number; to: number };
  /** Whose Home, inbox and Workspaces it has, a row in the sidebar each, where somebody picked that. Else one, of what's on it. */
  shows?: Partial<Record<DeskPage, Of[]>>;
}

/** The pages about everything, which show a part of it. */
export const DESK_PAGES = ["home", "inbox", "agents"] as const;
export type DeskPage = (typeof DESK_PAGES)[number];
/** An owner's things, or everybody's. */
export type Shown = Scope | "all";
/** The same, or what's on the desk. */
export type Of = Shown | "own";

/** Where the person was on a desk: the page, and what stood in the panel beside it. */
export interface DeskPlace {
  href: string;
  panel?: { open: boolean; view: PanelView | null };
}

/** How the switcher shows them: icons, the open one's name too, every name on a rectangle, or a list. */
export const LOOKS = [
  { look: "open", label: "Icons, this one's name" },
  { look: "icons", label: "Icons" },
  { look: "names", label: "Names" },
  { look: "list", label: "List" },
] as const;
export type Look = (typeof LOOKS)[number]["look"];
export interface Switcher {
  look: Look;
  round: boolean;
  /** Over the sidebar's lists and not at its foot. */
  top: boolean;
}
const PLAIN: Switcher = { look: "open", round: false, top: false };

export interface DesksState {
  desks: Desk[];
  current: string;
  /** The one being made (`/dashboard/spaces/new`), kept until it's made. */
  draft: Desk;
  switcher: Switcher;
}

export const NEW = "new";
export const DAY_MS = 86_400_000;
const KEY = "roll.desks";
const WHO = "roll.desks.who";
/** This tab's desk: two tabs can stand on two. */
const TAB = "roll.desk";

/** Everything of one owner, and what roll makes for each. */
export const auto = (scope: Scope): Desk => ({ id: scope, name: "", icon: null, all: [scope], projects: [], bots: [], not: [] });
const blank = (): Desk => ({ id: NEW, name: "", icon: null, all: [], projects: [], bots: [], not: [] });

const SERVER: DesksState = { desks: [auto("personal")], current: "personal", draft: blank(), switcher: PLAIN };
let state: DesksState = SERVER;
let who: string | null = null;
/** The scopes a desk was made for once: one that was deleted isn't made again. */
let made: string[] = [];
let places: Record<string, DeskPlace | undefined> = {};
/** The desk before the draft, to go back to. */
let before = "personal";
const listeners = new Set<() => void>();
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => void listeners.delete(l);
};

const strings = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);
/** A desk as it was kept, or null for anything that isn't one. */
function readDesk(v: unknown): Desk | null {
  if (!v || typeof v !== "object") return null;
  const d = v as Partial<Desk>;
  if (typeof d.id !== "string" || !d.id || d.id === NEW) return null;
  const shows = Object.fromEntries(DESK_PAGES.flatMap((p) => {
    const rows = strings(d.shows?.[p]).filter((of) => of === "own" || of === "personal" || (of === "all" && p !== "agents") || of.startsWith("org_"));
    return rows.length ? [[p, rows as Of[]]] : [];
  }));
  const life = d.life && typeof d.life.from === "number" && typeof d.life.to === "number" ? { from: d.life.from, to: d.life.to } : undefined;
  return {
    id: d.id,
    name: typeof d.name === "string" ? d.name : "",
    icon: typeof d.icon === "string" && /^[a-z]{2,20}$/.test(d.icon) ? d.icon : null,
    all: strings(d.all).filter((s): s is Scope => s === "personal" || s.startsWith("org_")),
    projects: strings(d.projects),
    bots: strings(d.bots),
    not: strings(d.not),
    ...(typeof d.emoji === "string" && d.emoji && { emoji: d.emoji.slice(0, 32) }),
    ...(typeof d.image === "string" && /^data:image\/(webp|png);base64,/.test(d.image) && { image: d.image }),
    ...(typeof d.color === "string" && /^[a-z]+$/.test(d.color) && { color: d.color }),
    ...(d.scope && { scope: d.scope }),
    ...(life && { life }),
    ...(Object.keys(shows).length > 0 && { shows }),
  };
}

function stored(key: string, tab = false): string | null {
  try {
    return (tab ? sessionStorage : localStorage).getItem(key);
  } catch {
    return null;
  }
}
function store(key: string, value: string, tab = false) {
  try {
    (tab ? sessionStorage : localStorage).setItem(key, value);
  } catch {
    // No storage (a private window): the desks last until the page closes.
  }
}

const keep = () => {
  if (who) store(`${KEY}:${who}`, JSON.stringify({ desks: state.desks, switcher: state.switcher, made, places, last: state.current === NEW ? before : state.current }));
};
function set(next: Partial<DesksState>) {
  state = { ...state, ...next };
  keep();
  listeners.forEach((l) => l());
}

/** What this browser keeps for `account`. */
function open(account: string) {
  who = account;
  let v: { desks?: unknown; switcher?: Partial<Switcher>; made?: unknown; places?: unknown; last?: unknown } = {};
  try {
    v = JSON.parse(stored(`${KEY}:${account}`) ?? "{}") ?? {};
  } catch {
    // Garbled: start again.
  }
  const desks = (Array.isArray(v.desks) ? v.desks : []).flatMap((d) => readDesk(d) ?? []);
  made = strings(v.made);
  places = v.places && typeof v.places === "object" ? (v.places as typeof places) : {};
  if (!desks.length) [desks[0], made] = [auto("personal"), ["personal"]];
  const wanted = [stored(TAB, true), typeof v.last === "string" ? v.last : null, orgsState().scope].find((id) => desks.some((d) => d.id === id));
  before = wanted ?? desks[0].id;
  const w = v.switcher;
  const switcher = { look: LOOKS.find((l) => l.look === w?.look)?.look ?? PLAIN.look, round: w?.round === true, top: w?.top === true };
  state = { ...state, desks, switcher, current: before };
}

/** The scope a project or a repository's owner is in: an org the person isn't in counts as their own. */
export const scopeOfOwner = (owner: string | null | undefined, orgs: readonly Pick<Org, "id">[], ready = true): Scope =>
  owner?.startsWith("org_") && (!ready || orgs.some((o) => o.id === owner)) ? (owner as Scope) : "personal";
/** The same for a bot's, which goes by its name. */
export const scopeOfName = (name: string, orgs: readonly Pick<Org, "id" | "name">[]): Scope => (orgs.find((o) => o.name.toLowerCase() === name.toLowerCase())?.id as Scope | undefined) ?? "personal";

/** Whose a thing is: one scope, or for a project that's shared with orgs all it's in (`scopesOfProject`). */
export type Scopes = Scope | readonly Scope[];
const holds = (d: Desk, of: Scopes) => [of].flat().some((s) => d.all.includes(s as Scope));

/** Whether a project or a bot (by its id, of `scope`) is on the desk. */
export const isOn = (desk: Desk, kind: "projects" | "bots", id: string, scope: Scopes): boolean => desk[kind].includes(id) || (holds(desk, scope) && !desk.not.includes(id));

type Orgs = Pick<ReturnType<typeof orgsState>, "orgs" | "status">;
/** While the orgs aren't read yet (or couldn't be), an owner is known by the desks. */
const ownScope = (p: Pick<WorkspaceProject, "owner">, o: Orgs): Scope => scopeOfOwner(p.owner, o.orgs, o.status === "ready" || (o.status === "error" && !state.desks.some((d) => d.all.includes(p.owner as Scope))));
type Shared = Pick<WorkspaceProject, "owner" | "role" | "shared_with">;
/** Every scope a project is in: its owner's first, then the orgs it's shared with. Somebody else's is only in the orgs that brought it. */
export function scopesOfProject(p: Shared, o: Orgs): [Scope, ...Scope[]] {
  const own = ownScope(p, o);
  const [first, ...more] = (p.shared_with ?? []).map((s) => s.id as Scope).filter((s) => s !== own && o.orgs.some((x) => x.id === s));
  if (!first) return [own];
  return own !== "personal" || !p.owner || p.role === undefined || p.role === "owner" ? [own, first, ...more] : [first, ...more];
}
/** The one of them it's listed under. */
export const scopeOfProject = (p: Shared, o: Orgs): Scope => scopesOfProject(p, o)[0];
export const projectOn = (desk: Desk, p: Shared & Pick<WorkspaceProject, "id">, o: Orgs): boolean => isOn(desk, "projects", p.id, scopesOfProject(p, o));
export const botOn = (desk: Desk, b: { id: string; owner: string }, o: Orgs): boolean => isOn(desk, "bots", b.id, scopeOfName(b.owner, o.orgs));

/** What's on a desk of all there is: its projects, their resources, and the person's own that are in no project where it holds those. */
export const onDesk = (desk: Desk, all: WorkspaceProject[], inventory: Map<string, ResourceView>, o: Orgs) => among(all, inventory, (p) => projectOn(desk, p, o), desk.all.includes("personal"));

/** The projects a resource (by its ref, or a project by its id) is in. */
export const projectsWith = (ref: string | null, projects: readonly WorkspaceProject[]) => (ref ? projects.filter((p) => p.id === ref || p.resources.some((r) => r.ref === ref)) : []);

/** The context that goes with a desk. */
export const contextOf = (d: Desk): Scope => (d.scope && d.all.includes(d.scope) ? d.scope : d.all.includes("personal") ? "personal" : (d.all[0] ?? "personal"));

/** Whose things need no saying on a desk: the one it holds everything of. Where several meet, each says whose it is. */
export const ownerOf = (d: Desk, orgs: readonly unknown[]): Scope | null => (d.all.length === 1 ? d.all[0] : orgs.length ? null : "personal");

/** What a page of a desk shows: what's on it, or what somebody picked for that page. */
export function shownOn(d: Desk, of: Of | undefined, o: Orgs): Desk {
  if (!of || of === "own") return d;
  if (of !== "all") return auto(of);
  const all: Scope[] = o.status === "ready" ? ["personal", ...o.orgs.map((x) => x.id as Scope)] : [...new Set(state.desks.flatMap((x) => x.all))];
  return { ...auto("personal"), id: "all", all };
}

/** What a desk is called: its own name, else its one org's. */
export function deskName(d: Desk, orgs: readonly Pick<Org, "id" | "name" | "display_name">[]): string {
  if (d.name.trim()) return d.name.trim();
  if (d.id === NEW) return "New space";
  const only = d.all.length === 1 ? d.all[0] : null;
  if (only === "personal") return "Personal";
  const org = orgs.find((o) => o.id === only);
  return org ? org.display_name || org.name : "Space";
}

/** "Ends in 3 days", for a temporary one. */
export function endsIn(d: Desk, now = Date.now()): string | null {
  if (!d.life) return null;
  const left = d.life.to - now;
  const hours = Math.ceil(left / 3_600_000);
  return left <= 0 ? "Ended" : hours <= 1 ? "Ends within the hour" : hours < 24 ? `Ends in ${hours} hours` : hours <= 36 ? "Ends tomorrow" : `Ends in ${Math.round(hours / 24)} days`;
}

// ── standing on one ──

/** Stand on a desk. Going there with its page is `lib/desk-switch.ts`'s. */
export function enter(id: string) {
  if (id === state.current) return;
  if (id === NEW) before = state.current;
  else if (!state.desks.some((d) => d.id === id)) return;
  set({ current: id });
  if (id === NEW) return;
  if (who) store(TAB, id, true);
  const scope = contextOf(state.desks.find((d) => d.id === id)!);
  if (scope !== orgsState().scope) setScope(scope);
}

export const desksState = () => state;
export const deskBefore = () => (state.desks.some((d) => d.id === before) ? before : state.desks[0].id);
export const deskById = (s: DesksState, id: string): Desk | undefined => (id === NEW ? s.draft : s.desks.find((d) => d.id === id));
/** Somebody picked its picture. */
export const hasLook = (d: Desk) => !!(d.icon || d.emoji || d.image);
/** Somebody gave the one being made something: a thing, a name or a look. */
export const begun = (d: Desk) => !!(d.all.length || d.projects.length || d.bots.length || d.name.trim() || hasLook(d) || d.color);
/** Whose things the sidebar shows for `id`: until the one being made has any, it stays on the one they came from. */
export const shownDesk = (s: DesksState, id: string): Desk | undefined => deskById(s, id === NEW && !begun(s.draft) ? deskBefore() : id);
/** Side by side, as they're swiped through; the one being made after the last. */
export const pagesOf = (s: DesksState): Desk[] => (s.desks.length > 1 || s.current === NEW ? [...s.desks, s.draft] : s.desks);

export const placeOn = (id: string): DeskPlace | undefined => places[id];
export function putPlace(id: string, place: Partial<DeskPlace>) {
  places = { ...places, [id]: { href: "/dashboard", ...places[id], ...place } };
  keep();
}

// ── changing them ──

export type DeskChange = Partial<Pick<Desk, "name" | "icon" | "emoji" | "image" | "color" | "all" | "projects" | "bots" | "not" | "life" | "shows">>;
export function changeDesk(id: string, change: DeskChange) {
  if (id === NEW) return set({ draft: { ...state.draft, ...change } });
  set({ desks: state.desks.map((d) => (d.id === id ? { ...d, ...change } : d)) });
}

/** Pick what `page` shows on a desk, once for each of `rows`. */
export function showOn(id: string, page: DeskPage, rows: Of[]) {
  const shows = { ...deskById(state, id)?.shows, [page]: rows };
  if (rows.join() === "own" || !rows.length) delete shows[page];
  changeDesk(id, { shows: Object.keys(shows).length ? shows : undefined });
}

export const changeSwitcher = (change: Partial<Switcher>) => set({ switcher: { ...state.switcher, ...change } });

/** The draft becomes a desk: last, and its id. */
export function makeDesk(): string {
  const id = `dsk_${[...crypto.getRandomValues(new Uint8Array(8))].map((b) => b.toString(16).padStart(2, "0")).join("")}`;
  const { draft } = state;
  // Its days count from now, not from when somebody chose them.
  const life = draft.life && { from: Date.now(), to: Date.now() + (draft.life.to - draft.life.from) };
  set({ desks: [...state.desks, { ...draft, id, name: draft.name.trim(), life }], draft: blank() });
  return id;
}

/** Take a desk away, nothing that's on it. The way back, or null for the last one, which stays. */
export function dropDesk(id: string): (() => void) | null {
  const at = state.desks.findIndex((d) => d.id === id);
  if (at < 0 || state.desks.length < 2) return null;
  const desk = state.desks[at];
  const next = state.desks[at + 1] ?? state.desks[at - 1];
  if (state.current === id) enter(next.id);
  if (before === id) before = next.id;
  set({ desks: state.desks.filter((d) => d.id !== id) });
  return () => {
    if (state.desks.some((d) => d.id === id)) return;
    const desks = [...state.desks];
    desks.splice(Math.min(at, desks.length), 0, desk);
    set({ desks });
  };
}

/** Put them in another order. */
export function orderDesks(ids: readonly string[]) {
  const by = new Map(state.desks.map((d) => [d.id, d]));
  const desks = ids.flatMap((id) => by.get(id) ?? []);
  if (desks.length === state.desks.length) set({ desks });
}

/** Put a project or a bot on a desk, or take it off. */
export function putOn(id: string, kind: "projects" | "bots", item: string, scope: Scopes, on: boolean) {
  const d = deskById(state, id);
  if (!d || isOn(d, kind, item, scope) === on) return;
  const without = (l: string[]) => l.filter((x) => x !== item);
  if (holds(d, scope)) changeDesk(id, { [kind]: without(d[kind]), not: on ? without(d.not) : [...d.not, item] });
  else changeDesk(id, { [kind]: on ? [...d[kind], item] : without(d[kind]) });
}

/** Put everything of `scope` on a desk (`items`: what's there now), or take all of it off. */
export function putAll(id: string, scope: Scope, on: boolean, items: readonly string[]) {
  const d = deskById(state, id);
  if (!d) return;
  const rest = (l: string[]) => l.filter((x) => !items.includes(x));
  changeDesk(id, { all: on ? [...d.all.filter((s) => s !== scope), scope] : d.all.filter((s) => s !== scope), projects: rest(d.projects), bots: rest(d.bots), not: rest(d.not) });
}

/** Something was just made here: it's on the desk it was made on, or on its org's. */
export function madeHere(kind: "projects" | "bots", item: string, scope: Scope) {
  const d = deskById(state, state.current === NEW ? before : state.current);
  if (d && d.id.startsWith("dsk_")) putOn(d.id, kind, item, scope, true);
  else setScope(scope);
}

/** The temporary ones whose time is up, taken away. */
export function endDesks(now = Date.now()): { desk: Desk; back: () => void }[] {
  return state.desks.flatMap((desk) => {
    if (!desk.life || desk.life.to > now) return [];
    const undo = dropDesk(desk.id);
    // Its last one can't go: it stays for good.
    if (!undo) return changeDesk(desk.id, { life: undefined }), [];
    return [{ desk, back: () => (undo(), changeDesk(desk.id, { life: undefined })) }];
  });
}

// ── following the orgs ──

function follow() {
  const { orgs, scope, status } = orgsState();
  if (status === "ready") {
    const mine: Scope[] = ["personal", ...orgs.map((o) => o.id as Scope)];
    const missing = mine.filter((s) => !made.includes(s));
    // An org they left takes its own desk with it, and its things off the others.
    const left = (s: Scope) => !mine.includes(s);
    const kept = state.desks.filter((d) => !(left(d.id as Scope) && d.id.startsWith("org_"))).map((d) => {
      const theirs = (of: string) => of.startsWith("org_") && left(of as Scope);
      const shows = Object.entries(d.shows ?? {}).flatMap(([page, rows]) => (rows.every(theirs) ? [] : [[page, rows.filter((of) => !theirs(of))]]));
      return !d.all.some(left) && !Object.values(d.shows ?? {}).flat().some(theirs) ? d : { ...d, all: d.all.filter((s) => !left(s)), shows: shows.length ? Object.fromEntries(shows) : undefined };
    });
    if (missing.length || kept.length !== state.desks.length || kept.some((d, i) => d !== state.desks[i])) {
      made = [...made.filter((s) => mine.includes(s as Scope)), ...missing];
      const desks = [...kept, ...missing.map(auto)];
      if (!desks.length) desks.push(auto("personal"));
      set({ desks, current: state.current === NEW || desks.some((d) => d.id === state.current) ? state.current : desks[0].id });
    }
  }
  const at = deskById(state, state.current);
  if (!at || at.id === NEW || contextOf(at) === scope) return;
  if (at.all.includes(scope)) return set({ desks: state.desks.map((d) => (d === at ? { ...d, scope } : d)) });
  const to = state.desks.find((d) => d.id === scope) ?? state.desks.find((d) => d.all.includes(scope));
  if (to) enter(to.id);
}
subscribeOrgs(follow);

/** The desks of `account`, once it's known who's here. */
export function openDesks(account: string) {
  if (who === account) return;
  open(account);
  store(WHO, account);
  const scope = contextOf(deskById(state, state.current)!);
  if (orgsState().scope !== scope) setScope(scope);
  follow();
  set({});
}

let watched = false;
/** Read what's kept for whoever was here last, before the session says who it is. */
function start() {
  if (watched) return;
  watched = true;
  const last = stored(WHO);
  if (last && !who) openDesks(last);
  addEventListener("storage", (e) => {
    if (!who || e.key !== `${KEY}:${who}` || !e.newValue) return;
    // Another tab changed them: the same desks here, and this tab stays where it is.
    const { current } = state;
    open(who);
    state = { ...state, current: current === NEW || state.desks.some((d) => d.id === current) ? current : state.current };
    listeners.forEach((l) => l());
  });
}

export function useDesks(): DesksState {
  const s = useSyncExternalStore(subscribe, () => state, () => SERVER);
  useOrgs();
  useEffect(start, []);
  return s;
}

/** The desk a part of the page is drawn for: its neighbours stand beside the current one in the sidebar. */
export const DeskOf = createContext<string | null>(null);
/** The page a part belongs to, and whose things it shows (components/desks/showing.tsx). */
export const PageOf = createContext<{ page: DeskPage; of: Of } | null>(null);
/** What's shown here: the desk's things, or what was picked for this page of it. */
export function useDesk(): Desk {
  const [desk, at, orgs] = [useSpace(), useContext(PageOf), useOrgs()];
  return useMemo(() => shownOn(desk, at?.of, orgs), [desk, at?.of, orgs]);
}
/** The desk itself, whatever its page shows. */
export function useSpace(): Desk {
  const s = useDesks();
  return shownDesk(s, useContext(DeskOf) ?? s.current) ?? s.desks[0];
}

/** For tests. */
export function resetDesks(account?: string) {
  [state, who, made, places, before, watched] = [{ ...SERVER, draft: blank() }, null, [], {}, "personal", true];
  if (account) openDesks(account);
  listeners.forEach((l) => l());
}
