/** The agents page and its shortcuts share the dashboard router's history. */
import type { RouterHistory } from "@tanstack/react-router";
import { useEffect, useRef, useSyncExternalStore } from "react";
import { browserHistory } from "./browser-history";
import { openAgentsWindow, type AgentsTarget } from "./desktop";
import { parseSearch, stringifySearch } from "./search";

/**
 * What the surface shows: the canvas alone, the canvas with one conversation or one machine's or
 * project's settings in the side panel (`target` is its canvas key, `m:…` or `p:…`), or the
 * launcher over the canvas: preset to a project or a machine, and opened where something was
 * dropped (`at`, in the surface's coordinates) when it was dragged out of a card. Or the owner's
 * automations in the sheet beside the canvas, a stack (lib/automations-nav.ts): the list (`list`:
 * the automations, every run, or the templates), one automation (`open`: its id) on its overview,
 * its builder (`tab` `edit` or `settings`; `open: "new"` from a `template` is always the builder),
 * its runs or one run (`run`), and a conversation that run started (`thread`).
 */
export type AgentsView =
  | { kind: "canvas" }
  | { kind: "thread"; thread: string }
  | { kind: "settings"; target: string }
  | { kind: "new"; project?: string; machine?: string; at?: { x: number; y: number } }
  | AutomationsView;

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
}

let state: AgentsSurface = { open: false, view: { kind: "canvas" } };
const listeners = new Set<() => void>();
let history: RouterHistory;
let from: number | undefined;

declare module "@tanstack/react-router" {
  interface HistoryState {
    agentsFrom?: number;
    agentsView?: AgentsView;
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
    const next: AgentsSurface = { open: !!view, view: view ?? { kind: "canvas" } };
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

export const sameView = (a: AgentsView, b: AgentsView) => {
  if (a.kind !== b.kind) return false;
  if (a.kind === "thread") return a.thread === (b as typeof a).thread;
  if (a.kind === "settings") return a.target === (b as typeof a).target;
  if (a.kind === "new") {
    const c = b as typeof a;
    return a.project === c.project && a.machine === c.machine && a.at?.x === c.at?.x && a.at?.y === c.at?.y;
  }
  if (a.kind === "automations") {
    const c = b as AutomationsView;
    return a.list === c.list && a.open === c.open && a.tab === c.tab && a.run === c.run && a.template === c.template && a.thread === c.thread;
  }
  return true;
};

export const agentsSurface = {
  subscribe(fn: () => void) {
    listeners.add(fn);
    return () => void listeners.delete(fn);
  },
  get: () => state,
};

if (browserHistory) bindAgentsHistory(browserHistory);

/** In the desktop app's main window the canvas lives in a separate window. */
export function showAgents(view: AgentsView = state.view) {
  const target: AgentsTarget = view.kind === "thread" ? view : { kind: view.kind === "automations" ? "canvas" : view.kind };
  if (openAgentsWindow(target)) return;
  setAgentsView(view);
}

export function hideAgents() {
  const index = history.location.state.__TSR_index;
  if (from !== undefined && from < index) history.go(from - index);
  else history.push("/dashboard");
}

/** Only the agents' owner and demo options travel between views. */
export function agentsHref(view: AgentsView, search = history.location.search) {
  const { demo, still, owner } = parseSearch(search);
  return pathFor(view) + stringifySearch({ demo, still, owner });
}

export function setAgentsView(view: AgentsView) {
  if (state.open && sameView(view, state.view)) return;
  history.push(agentsHref(view), { agentsView: view, agentsFrom: state.open ? from : history.location.state.__TSR_index });
}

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

export function pathFor(view: AgentsView): string {
  switch (view.kind) {
    case "canvas":
      return "/dashboard/agents";
    case "new":
      return "/dashboard/agents/new";
    case "settings":
      return `/dashboard/agents/settings/${encodeURIComponent(view.target)}`;
    case "thread":
      return `/dashboard/agents/${encodeURIComponent(view.thread)}`;
    case "automations": {
      const e = encodeURIComponent;
      if (!view.open && view.run) return `/dashboard/agents/automations/runs/${e(view.run)}${view.thread ? `/${e(view.thread)}` : ""}`;
      if (!view.open) return view.list ? `/dashboard/agents/automations/${view.list}` : "/dashboard/agents/automations";
      if (view.open === "new") return view.template ? `/dashboard/agents/automations/new/${e(view.template)}` : "/dashboard/agents/automations/new";
      const base = `/dashboard/agents/automations/${e(view.open)}`;
      if (view.tab === "edit" || view.tab === "settings") return `${base}/${view.tab}`;
      if (view.tab === "runs") return view.run ? `${base}/runs/${e(view.run)}${view.thread ? `/${e(view.thread)}` : ""}` : `${base}/runs`;
      return base;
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

/** For tests. */
export function resetAgentsSurface() {
  state = { open: false, view: { kind: "canvas" } };
  for (const l of listeners) l();
}
