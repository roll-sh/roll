/**
 * The teammate panel (docs/code/bots.md §10.2): a bot, or what bots wait on the viewer for, docked
 * at the right of every dashboard page and opened from the sidebar's Bots section. It belongs to the
 * shell, not to a route: one store, so the sidebar, the panel and the links into it agree, and it
 * stays open (on the same bot) while the viewer moves around the dashboard. What needs the whole
 * window (a long session, a lead's goal, new bot, the owner's settings) has an address under
 * `/dashboard/bots/…`: the panel expanded. Those addresses are what links from pull requests, issues,
 * Slack and mail open; inside the shell a link to a bot opens the panel instead (`components/link`).
 *
 * Small and dependency-free: every page's `Link` reads it.
 */

import { createContext, useEffect, useSyncExternalStore } from "react";

/**
 * What slides over a bot's chat (the viewer's one conversation with it): nothing, its profile (at
 * one of its groups), or the list of its work on issues and pull requests.
 */
export type PanelPane = "chat" | "profile" | "work";

export type PanelView =
  /** One bot: the viewer's chat with it, with its profile or its work over it. */
  | { kind: "bot"; owner: string; handle: string; pane?: PanelPane; group?: string; turn?: string }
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

/** Slide the profile (at `group`) or the work list over the shown bot's chat ("chat": back to it). */
export function setPanelPane(pane: PanelPane, group?: string) {
  if (state.view?.kind === "bot") set({ view: { kind: "bot", owner: state.view.owner, handle: state.view.handle, ...(pane === "chat" ? {} : { pane }), ...(group ? { group } : {}) } });
}

const e = encodeURIComponent;
export const botAppHref = (owner: string, handle: string) => `/dashboard/bots/${e(owner)}/${e(handle)}`;
export const sessionHref = (owner: string, handle: string, id: string) => `${botAppHref(owner, handle)}/sessions/${e(id)}`;
export const INBOX_HREF = "/dashboard/bots/inbox";
/** One turn of the viewer's chat with a bot: its expanded address, landing on that turn (`#turn-btn_…`). */
export const turnHref = (owner: string, handle: string, turn: string) => `${botAppHref(owner, handle)}#turn-${e(turn)}`;
/** The turn an address lands on (`#turn-btn_…`), if any. */
export const turnOfHash = (hash: string): string | undefined => /^#?turn-([\w-]+)$/.exec(hash)?.[1];

/** The panel's view as a page: its expanded address (its profile at `?settings=`). */
export function panelHref(view: PanelView): string {
  if (view.kind === "inbox") return INBOX_HREF;
  const at = view.pane === "profile" ? `?settings=${e(view.group ?? "look")}` : "";
  return botAppHref(view.owner, view.handle) + at;
}

const PAGE = /^\/dashboard\/bots\/([^/?#]+)\/([^/?#]+)\/?$/;
const PROFILE = /^\/([^/?#@]+)\/@([^/?#]+)\/?$/;

/**
 * The view a dashboard address opens in the panel, or null for anything the panel doesn't show
 * (a session's work, a goal, new bot, settings: those need the window). A bot's profile
 * (`/{owner}/@{handle}`) opens the panel only on a bot the viewer works with (`knows`); anyone
 * else's stays a page.
 */
export function panelViewOf(href: string, knows: (owner: string, handle: string) => boolean = knownBot): PanelView | null {
  const [path] = href.split("#")[0].split("?");
  if (path === INBOX_HREF || path === `${INBOX_HREF}/`) return { kind: "inbox" };
  const m = PAGE.exec(path);
  if (m) {
    const [, o, h] = m;
    if (["inbox", "new", "settings"].includes(o)) return null;
    const turn = turnOfHash(href.split("#")[1] ?? "");
    return { kind: "bot", owner: decodeURIComponent(o), handle: decodeURIComponent(h), ...(turn ? { turn } : {}) };
  }
  const p = PROFILE.exec(path);
  if (p) {
    const owner = decodeURIComponent(p[1]);
    const handle = decodeURIComponent(p[2]);
    return knows(owner, handle) ? { kind: "bot", owner, handle } : null;
  }
  return null;
}

/**
 * Whether `pathname` is the panel expanded: a bot's chat, Needs you. The panel is the page there,
 * so it isn't docked too, and links on it go where they say. A session's work, a lead's goal, new
 * bot and the owner's settings are pages of their own, with the panel beside them.
 */
export const isExpandedPage = (pathname: string) => panelViewOf(pathname, () => false) !== null;

// ── what the shell tells it ──

/**
 * Inside the dashboard's frame (its pages and the panel itself), a link to a bot opens the panel
 * instead of leaving the page (`components/link`); public pages outside it keep their links.
 */
export const PanelLinks = createContext(false);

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

/** The dock and the space beside the page share a width, even during a drag. */
export const DEFAULT_PANEL_WIDTH = 540;
export const ROOM = `calc(var(--teammate-width, ${DEFAULT_PANEL_WIDTH}px) + 8px)`;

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
  else go(back?.from ?? "/dashboard");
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
  return a.owner.toLowerCase() === c.owner.toLowerCase() && a.handle.toLowerCase() === c.handle.toLowerCase() && (a.pane ?? "chat") === (c.pane ?? "chat");
}
