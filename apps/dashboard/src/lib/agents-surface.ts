/** The agents page and its shortcuts share the dashboard router's history. */
import type { RouterHistory } from "@tanstack/react-router";
import { useEffect, useRef, useSyncExternalStore } from "react";
import { browserHistory } from "./browser-history";
import { openAgentsWindow, type AgentsTarget } from "./desktop";
import { parseSearch, stringifySearch } from "./search";

/**
 * What the surface shows: one of its pages alone (`SpacePage`), that page with one conversation or one machine's or
 * project's settings in the side panel (`target` is its canvas key, `m:…` or `p:…`), or the
 * launcher over the canvas: preset to a project or a machine, and opened where something was
 * dropped (`at`, in the surface's coordinates) when it was dragged out of a card. Or the owner's
 * automations in the sheet beside the canvas, a stack (lib/automations-nav.ts): the list (`list`:
 * the automations, every run, or the templates), one automation (`open`: its id) on its overview,
 * its builder (`tab` `edit` or `settings`; `open: "new"` from a `template` is always the builder),
 * its runs or one run (`run`), and a conversation that run started (`thread`).
 */
export type AgentsView =
  | SpacePage
  | { kind: "thread"; thread: string }
  | { kind: "settings"; target: string }
  | { kind: "new"; project?: string; machine?: string; at?: { x: number; y: number } }
  | AutomationsView;

/**
 * The space's own pages, each the canvas with only what it's about: everything, what waits on you,
 * what's running, the machines, one machine, or one project. The rest (a conversation, settings,
 * automations, the launcher) opens beside or over the page it was opened from (`page`).
 */
export type SpacePage = { kind: "canvas" } | { kind: "needs" } | { kind: "running" } | { kind: "machines"; machine?: string } | { kind: "project"; project: string };

/** What the space is called, everywhere it's named (its row in the sidebar, the page's title, ⌘K). */
export const SPACE = "Workspaces";

export const isPage = (v: AgentsView): v is SpacePage => /^(canvas|needs|running|machines|project)$/.test(v.kind);

export interface AutomationsView {
  kind: "automations";
  list?: "runs" | "templates" | "notices";
  open?: string;
  tab?: "edit" | "runs" | "settings";
  run?: string;
  template?: string;
  thread?: string;
}

/** The conversation a view shows: its own, or one opened over a run in the automations sheet. */
export function threadOfView(view: AgentsView): string | null {
  return view.kind === "thread" || view.kind === "automations" ? (view.thread ?? null) : null;
}

export interface AgentsSurface {
  open: boolean;
  view: AgentsView;
  /** The page in the main area: `view` itself, or the one behind what's open. Closing that returns to it. */
  page: SpacePage;
}

const CANVAS: SpacePage = { kind: "canvas" };
let state: AgentsSurface = { open: false, view: CANVAS, page: CANVAS };
const listeners = new Set<() => void>();
let history: RouterHistory; // none on the server
let from: number | undefined;

declare module "@tanstack/react-router" {
  interface HistoryState {
    agentsFrom?: number;
    agentsView?: AgentsView;
    /** The space's page this was opened from: closing it returns there, after a reload too. */
    agentsPage?: SpacePage;
  }
}

/** Subscribe once in the browser. The page changes only after the router accepts a
 * navigation, including links, Back and Forward. Keep launch coordinates and the
 * originating automation tab on their history entry, out of shared URLs. */
export function bindAgentsHistory(h: RouterHistory) {
  history = h;
  function read() {
    const location = h.location;
    const parsed = viewFromPath(location.pathname);
    const saved = location.state.agentsView;
    const view = saved && pathFor(saved) === location.pathname ? saved : parsed;
    if (!view) from = undefined;
    else if (location.state.agentsFrom !== undefined) from = location.state.agentsFrom;
    // A plain link can load this module for the first time. Its opener is the
    // preceding router entry. A direct visit starts at index zero.
    else if (!state.open && !saved && location.state.__TSR_index > 0) from = location.state.__TSR_index - 1;
    const next: AgentsSurface = { open: !!view, view: view ?? CANVAS, page: !view ? CANVAS : isPage(view) ? view : (location.state.agentsPage ?? state.page) };
    if (state.open === next.open && sameView(state.view, next.view)) return;
    state = next;
    for (const l of listeners) l();
  }
  from = undefined;
  read();
  return h.subscribe(read);
}

/** Refuse a navigation immediately so Back restores the editing URL too. Discard
 * retries the same navigation after the editor releases its guard. */
export function useLeaveGuard(dirty: boolean, hold: (resume: () => void) => void) {
  const latest = useRef(hold);
  useEffect(() => {
    latest.current = hold;
  });
  useEffect(() => {
    if (!dirty) return;
    return history.block({
      blockerFn: ({ currentLocation, nextLocation, action }) => {
        latest.current(() => {
          if (action === "PUSH") history.push(nextLocation.href, nextLocation.state);
          else if (action === "REPLACE") history.replace(nextLocation.href, nextLocation.state);
          else history.go(nextLocation.state.__TSR_index - currentLocation.state.__TSR_index);
        });
        return true;
      },
    });
  }, [dirty]);
}

/** What a view says, whatever the order its fields were set in; one that's undefined says nothing. */
const said = (v: AgentsView) => JSON.stringify(Object.entries(v).filter(([, x]) => x !== undefined).sort());
export const sameView = (a: AgentsView, b: AgentsView) => said(a) === said(b);

export const agentsSurface = {
  subscribe(fn: () => void) {
    listeners.add(fn);
    return () => void listeners.delete(fn);
  },
  get: () => state,
};

/** In the desktop app's main window the canvas lives in a separate window, which shows the person's own: another owner's (`of`) open here. */
export function showAgents(view: AgentsView = state.view, of?: string) {
  const target: AgentsTarget = view.kind === "thread" ? view : { kind: view.kind === "new" || view.kind === "settings" ? view.kind : "canvas" };
  if (!of && openAgentsWindow(target)) return;
  setAgentsView(view, of);
}

export function hideAgents() {
  const index = history.location.state.__TSR_index;
  if (from !== undefined && from < index) history.go(from - index);
  else history.push("/dashboard");
}

/** Only the agents' owner (`of`: another one) and demo options travel between views. */
export function agentsHref(view: AgentsView, search = history.location.search, of?: string) {
  const { demo, still, owner } = parseSearch(search);
  return pathFor(view) + stringifySearch({ demo, still, owner: of ?? owner });
}

/** Show another owner's agents, from their first page (`null`: the person's own). */
export const showOwner = (owner: string | null, replace = false) => {
  if (replace) history.replace(history.location.pathname + stringifySearch({ ...parseSearch(history.location.search), owner: owner ?? undefined }), history.location.state);
  else history.push(pathFor(CANVAS) + stringifySearch({ owner: owner ?? undefined }), { agentsView: CANVAS, agentsFrom: from });
};

/** Whether a view is about whoever's agents they are, not one thing of somebody's: a link to a thing that names no owner is to the person's own. */
export const anyones = (v: AgentsView) =>
  v.kind === "canvas" || v.kind === "needs" || v.kind === "running" || v.kind === "new" || (v.kind === "machines" && !v.machine) || (v.kind === "settings" && v.target === "owner") || (v.kind === "automations" && !v.open && !v.run);

export function setAgentsView(view: AgentsView, of?: string) {
  if (state.open && sameView(view, state.view)) return;
  history.push(agentsHref(view, undefined, of), state.open ? { agentsView: view, agentsFrom: from, agentsPage: state.page } : { agentsView: view, agentsFrom: history.location.state.__TSR_index });
}

/** Whether what's open was opened from one of the space's pages, not straight from elsewhere. */
export const openedFromPage = () => history?.location.state.agentsPage !== undefined;

/** Close what's open beside the page. */
export const closeAgentsView = () => setAgentsView(state.page);

export function useAgentsSurface(): AgentsSurface {
  return useSyncExternalStore(agentsSurface.subscribe, agentsSurface.get, agentsSurface.get);
}

/** Connect and Shares have their own routes alongside the canvas. */
export function viewFromPath(path: string): AgentsView | null {
  const m = /^\/dashboard\/agents(?:\/([^?#]*))?$/.exec(path);
  if (!m) return null;
  if (!m[1]) return { kind: "canvas" };
  let parts: string[];
  try {
    parts = m[1].split("/").map(decodeURIComponent);
  } catch {
    return null;
  }
  const [first, target] = parts;
  if (first === "connect" || first === "shares") return null;
  if (first === "new") return { kind: "new" };
  if (first === "needs" || first === "running") return { kind: first };
  if (first === "machines") return { kind: first, ...(target && { machine: target }) };
  if (first === "project" && target) return { kind: first, project: target };
  if (first === "settings" && target) return { kind: "settings", target };
  if (first === "automations") return automationsFromPath(parts.slice(1));
  return { kind: "thread", thread: first };
}

function automationsFromPath(p: string[]): AutomationsView {
  const v: AutomationsView = { kind: "automations" };
  if (!p.length) return v;
  if (p[0] === "runs" && p[1]) return { ...v, list: "runs", tab: "runs", run: p[1], ...(p[2] ? { thread: p[2] } : {}) };
  if (p[0] === "runs" || p[0] === "templates" || p[0] === "notices") return p.length === 1 ? { ...v, list: p[0] } : v;
  if (p[0] === "new") return p[1] ? { ...v, open: "new", template: p[1] } : { ...v, open: "new" };
  const open = { ...v, open: p[0] };
  if (p[1] === "edit" || p[1] === "settings") return { ...open, tab: p[1] };
  if (p[1] === "runs") return p[2] ? { ...open, tab: "runs", run: p[2], ...(p[3] ? { thread: p[3] } : {}) } : { ...open, tab: "runs" };
  return open;
}

export const pathFor = (view: AgentsView): string => ["/dashboard/agents", ...partsOf(view)].map((p, i) => (i ? encodeURIComponent(p) : p)).join("/");

/** A view's path under the space's own, piece by piece (`viewFromPath` reads it back). */
function partsOf(view: AgentsView): string[] {
  switch (view.kind) {
    case "canvas":
      return [];
    case "needs":
    case "running":
    case "new":
      return [view.kind];
    case "machines":
      return view.machine ? [view.kind, view.machine] : [view.kind];
    case "project":
      return [view.kind, view.project];
    case "settings":
      return [view.kind, view.target];
    case "thread":
      return [view.thread];
    case "automations": {
      const { kind, open, tab, run } = view;
      const ran = run ? ["runs", run, ...(view.thread ? [view.thread] : [])] : [];
      if (!open) return [kind, ...(run ? ran : view.list ? [view.list] : [])];
      if (open === "new") return [kind, open, ...(view.template ? [view.template] : [])];
      return [kind, open, ...(tab === "runs" ? (run ? ran : [tab]) : tab ? [tab] : [])];
    }
  }
}

/** ⌘N or ⌘⇧O (Ctrl elsewhere): a new agent, T3's `chat.new` bindings. */
export function isNewAgentKey(e: KeyboardEvent): boolean {
  if (!(e.metaKey || e.ctrlKey) || e.altKey) return false;
  const k = e.key.toLowerCase();
  return (k === "n" && !e.shiftKey) || (k === "o" && e.shiftKey);
}

/** The new-agent shortcut to show: ⌘N on a Mac; elsewhere Ctrl+N is the browser's new window, so Ctrl+Shift+O. */
export function newAgentHint(platform: string): string {
  return /Mac|iPhone|iPad/.test(platform) ? "⌘N" : "Ctrl+Shift+O";
}

// Last: a reload reads its view at once, with everything above it.
if (browserHistory) bindAgentsHistory(browserHistory);

/** For tests. */
export function resetAgentsSurface() {
  state = { open: false, view: CANVAS, page: CANVAS };
  for (const l of listeners) l();
}
