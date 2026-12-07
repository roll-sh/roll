/**
 * The teammate panel (docs/code/bots.md §10.2): a bot, or what bots wait on the viewer for, docked
 * at the right of every dashboard page and opened from the sidebar's Bots section. It belongs to the
 * shell, not to a route: one store, so the sidebar, the panel and the links into it agree, and it
 * stays open (on the same bot) while the viewer moves around the dashboard. What needs the whole
 * window (a long session, a lead's goal, new bot, the owner's settings) has an address under
 * `/app/bots/…`: the panel expanded. Those addresses are what links from pull requests, issues,
 * Slack and mail open; inside the shell a link to a bot opens the panel instead (`components/link`).
 *
 * Small and dependency-free: every page's `Link` reads it.
 */

import { createContext, useEffect, useSyncExternalStore } from "react";

/** A bot's panes, the panel's and its expanded page's. "now" is what it's doing (its live session, or a chat). */
export type PanelTab = "now" | "sessions" | "instructions" | "memory" | "settings" | "audit";
export const PANEL_TABS: readonly PanelTab[] = ["now", "sessions", "instructions", "memory", "settings", "audit"];

export type PanelView =
  /** One bot: a pane, or one of its sessions in the Now pane. */
  | { kind: "bot"; owner: string; handle: string; tab?: PanelTab; session?: string }
  /** Needs you: every request waiting on the viewer. */
  | { kind: "inbox" };

export interface PanelState {
  open: boolean;
  view: PanelView | null;
  /** Where the viewer was when they expanded the panel to its page, to shrink back to. */
  back: { from: string; to: string } | null;
}

/** The tab remembers whether the panel was open and on what, so a reload (or a link opened in it) finds it as it was. */
const KEPT = "roll.teammate";
function kept(): PanelState {
  try {
    const v: unknown = typeof sessionStorage === "undefined" ? null : JSON.parse(sessionStorage.getItem(KEPT) ?? "null");
    if (v && typeof v === "object" && "view" in v) {
      const { open, view } = v as { open?: unknown; view?: PanelView | null };
      if (view && (view.kind === "inbox" || (view.kind === "bot" && typeof view.owner === "string" && typeof view.handle === "string"))) return { open: open === true, view, back: null };
    }
  } catch {
    // Storage blocked or garbled: start closed.
  }
  return { open: false, view: null, back: null };
}

let state: PanelState = kept();
const listeners = new Set<() => void>();
function set(next: Partial<PanelState>) {
  state = { ...state, ...next };
  try {
    sessionStorage.setItem(KEPT, JSON.stringify({ open: state.open, view: state.view }));
  } catch {
    // Not kept; it still works for this page.
  }
  listeners.forEach((l) => l());
}
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => void listeners.delete(l);
};
const SERVER: PanelState = { open: false, view: null, back: null };

export const teammatePanel = { subscribe, get: () => state };

export function useTeammatePanel(): PanelState {
  return useSyncExternalStore(subscribe, () => state, () => SERVER);
}

/** Open the panel on `view` (beside the page; a sheet on narrow windows). */
export function openTeammate(view: PanelView) {
  set({ open: true, view });
}

export function closeTeammate() {
  if (state.open) set({ open: false });
}

/** Show `tab` (and no particular session) on the bot the panel shows. */
export function setPanelTab(tab: PanelTab) {
  if (state.view?.kind === "bot") set({ view: { ...state.view, tab, session: undefined } });
}

/** Show one of the shown bot's sessions in its Now pane (`undefined`: back to what it's doing now). */
export function setPanelSession(session: string | undefined) {
  if (state.view?.kind === "bot") set({ view: { ...state.view, tab: "now", session } });
}

const e = encodeURIComponent;
export const botAppHref = (owner: string, handle: string, tab?: PanelTab) => `/app/bots/${e(owner)}/${e(handle)}${tab && tab !== "now" ? `?tab=${tab}` : ""}`;
export const sessionHref = (owner: string, handle: string, id: string) => `${botAppHref(owner, handle)}/sessions/${e(id)}`;
export const INBOX_HREF = "/app/bots/inbox";

/** The panel's view as a page: its expanded address. */
export function panelHref(view: PanelView): string {
  if (view.kind === "inbox") return INBOX_HREF;
  return view.session ? sessionHref(view.owner, view.handle, view.session) : botAppHref(view.owner, view.handle, view.tab);
}

const PAGE = /^\/app\/bots\/([^/?#]+)\/([^/?#]+)\/?(?:sessions\/([^/?#]+))?\/?$/;
const PROFILE = /^\/([^/?#@]+)\/@([^/?#]+)\/?$/;

/**
 * The view a dashboard address opens in the panel, or null for anything the panel doesn't show
 * (a goal, new bot, settings: those need the window). A bot's profile (`/{owner}/@{handle}`)
 * opens the panel only on a bot the viewer works with (`knows`); anyone else's stays a page.
 */
export function panelViewOf(href: string, knows: (owner: string, handle: string) => boolean = knownBot): PanelView | null {
  const [path, query = ""] = href.split("#")[0].split("?");
  if (path === INBOX_HREF || path === `${INBOX_HREF}/`) return { kind: "inbox" };
  const m = PAGE.exec(path);
  if (m) {
    const [, o, h, session] = m;
    if (["inbox", "new", "settings"].includes(o)) return null;
    const owner = decodeURIComponent(o);
    const handle = decodeURIComponent(h);
    if (session) return { kind: "bot", owner, handle, tab: "now", session: decodeURIComponent(session) };
    const tab = new URLSearchParams(query).get("tab") as PanelTab | null;
    return { kind: "bot", owner, handle, tab: tab && PANEL_TABS.includes(tab) ? tab : "now" };
  }
  const p = PROFILE.exec(path);
  if (p) {
    const owner = decodeURIComponent(p[1]);
    const handle = decodeURIComponent(p[2]);
    return knows(owner, handle) ? { kind: "bot", owner, handle, tab: "now" } : null;
  }
  return null;
}

/**
 * Whether `pathname` is the panel expanded: a bot's page, one of its sessions, Needs you. The panel
 * is the page there, so it isn't docked too, and links on it go where they say. A lead's goal, new
 * bot and the owner's settings are pages of their own, with the panel beside them.
 */
export const isExpandedPage = (pathname: string) => panelViewOf(pathname, () => false) !== null;

// ── what the shell tells it ──

/**
 * Inside the dashboard's frame (its pages and the panel itself), a link to a bot opens the panel
 * instead of leaving the page (`components/link`); public pages outside it keep their links.
 */
export const InShell = createContext(false);

let known: (owner: string, handle: string) => boolean = () => false;
/** The team's store says which bots the viewer works with (`bots-team.ts`). */
export function setKnownBots(fn: (owner: string, handle: string) => boolean) {
  known = fn;
}
const knownBot = (owner: string, handle: string) => known(owner, handle);

/**
 * Whether a dashboard frame (`AppShell`) is on the page: the panel and the team's streams live at
 * the document's root so a navigation never closes them, and they show only inside the frame. A
 * page change unmounts one frame and mounts the next; the root waits a moment before it believes
 * the frame is gone.
 */
let shells = 0;
const shellListeners = new Set<() => void>();
export function shellMounted(): () => void {
  shells++;
  shellListeners.forEach((l) => l());
  return () => {
    shells--;
    shellListeners.forEach((l) => l());
  };
}
/** A page frame that hosts the panel (the dashboard's, and a public page's for someone signed in): it's there while `on`. */
export function useHostsPanel(on = true) {
  useEffect(() => (on ? shellMounted() : undefined), [on]);
}

/** Whether the panel is docked beside the page at `pathname` (the page makes room for it where it stays wide enough: `AppShell`, `PublicShell`). */
export function useDocked(pathname: string): boolean {
  const s = useTeammatePanel();
  return s.open && !!s.view && !isExpandedPage(pathname);
}

/** The room a frame makes for the docked panel (its 460 px and the 8 px gap), growing with its slide. */
export const ROOM = 468;

export const shellPresence = {
  subscribe(l: () => void) {
    shellListeners.add(l);
    return () => void shellListeners.delete(l);
  },
  get: () => shells > 0,
};

/**
 * Expand the panel to its page: remember where the viewer was, so shrinking comes back there (Back
 * in the browser does the same). Returns the address to go to.
 */
export function expandTeammate(view: PanelView, from: string): string {
  const to = panelHref(view);
  set({ back: { from, to }, view, open: true });
  return to;
}

/**
 * Shrink an expanded page back into the panel: the panel opens on `view`, and the viewer goes back
 * where they expanded it from (history's Back when that's the page before this one), or Home.
 */
export function shrinkTeammate(view: PanelView, here: string, go: (href: string) => void) {
  const back = state.back;
  set({ open: true, view, back: null });
  if (back && back.to === here && typeof history !== "undefined" && history.length > 1) history.back();
  else go(back?.from ?? "/app");
}

/** For tests. */
export function resetTeammatePanel(next: Partial<PanelState> = {}) {
  state = { open: false, view: null, back: null };
  set(next);
}

export function sameView(a: PanelView | null, b: PanelView | null): boolean {
  if (!a || !b) return a === b;
  if (a.kind !== b.kind) return false;
  if (a.kind === "inbox") return true;
  const c = b as typeof a;
  return a.owner.toLowerCase() === c.owner.toLowerCase() && a.handle.toLowerCase() === c.handle.toLowerCase() && (a.tab ?? "now") === (c.tab ?? "now") && a.session === c.session;
}
