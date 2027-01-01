/**
 * Going from one desk to another (lib/desks.ts). A swipe on the sidebar, a mark at its foot, a key and
 * the desktop app's menu all end here: something moves `motion` from one desk to its neighbour (the
 * sidebar's scroller, or a tween where there's none on the screen), whoever draws it follows
 * (components/desks/stage.tsx), and `land` makes it so: the desk, its page and its panel, the way
 * they were left. The page changes once the swipe has settled and never during it: a page draws a
 * sidebar of its own, and a new one under the fingers would end the gesture.
 */

import type { AnyRouter } from "@tanstack/react-router";
import { useState, useSyncExternalStore } from "react";
import { closeTeammate, openTeammate, teammatePanel } from "./bots-panel";
import { changeDesk, deskBefore, deskById, deskName, desksState, isOn, putOn, dropDesk, endDesks, enter, NEW, pagesOf, placeOn, projectOn, putPlace, type Desk, type Scopes } from "./desks";
import { showNotice } from "./notice";
import { orgsState, type Scope } from "./org-scope";
import { workspaceState } from "./workspace-store";

/** Two desks side by side and how far it is from the left one to the right one. */
export interface Motion {
  from: string;
  to: string;
  f: number;
}

let motion: Motion | null = null;
const subs = new Set<() => void>();
export const deskMotion = {
  get: () => motion,
  set(next: Motion | null) {
    if (next === motion || (next && motion && next.from === motion.from && next.to === motion.to && next.f === motion.f)) return;
    motion = next;
    subs.forEach((l) => l());
  },
  subscribe(l: () => void) {
    subs.add(l);
    return () => void subs.delete(l);
  },
};

/** What has to happen as a desk is left and the next one's page comes (the stage's stills). */
export interface Crossing {
  leaving(id: string): void;
  arriving(id: string): void;
}
let crossing: Crossing | null = null;
export const onCrossing = (c: Crossing) => {
  crossing = c;
  return () => void (crossing === c && (crossing = null));
};

let router: AnyRouter | null = null;
export function bindRouter(r: AnyRouter) {
  if (router === r) return;
  router = r;
  r.subscribe("onRendered", () => setAway(false));
}

/** On the way to another desk's page: the one still drawn is the desk's that was left. */
let away = false;
/** How many times they set out for another desk's page. */
let trips = 0;
const awaySubs = new Set<() => void>();
function setAway(v: boolean) {
  if (v) trips++;
  if (away === v) return;
  away = v;
  awaySubs.forEach((l) => l());
}
export const deskAway = {
  get: () => away,
  subscribe(l: () => void) {
    awaySubs.add(l);
    return () => void awaySubs.delete(l);
  },
};
/** Whether this is still a part of the page that was left. What the next page draws was made on the way there: that's no longer it. */
export function useDeskAway() {
  const [born] = useState(() => trips);
  return useSyncExternalStore(deskAway.subscribe, () => away && born < trips, () => false);
}

const here = () => location.pathname + location.search;
export const HOME = "/dashboard";
const SPACES = "/dashboard/spaces/";
export const deskSettings = (id: string) => SPACES + encodeURIComponent(id);
export const NEW_DESK = deskSettings(NEW);
/** The desk a page makes or changes. */
const settingsOf = (path: string) => (path.startsWith(SPACES) ? decodeURIComponent(path.slice(SPACES.length).replace(/\/$/, "")) : "");
/** A page about desks, or one that's passed through: no place to come back to. */
const passing = (path: string) => !!settingsOf(path) || /^\/dashboard\/orgs\/new(\/|$)/.test(path);
/** The history entry that's open, as the router has it: the window's own catches up a moment later. */
const entry = () => (router?.latestLocation.state as { __TSR_key?: string } | undefined)?.__TSR_key;
/** The desk each page in the tab's history was opened on: Back goes to that one too. */
const entries = new Map<string, string>();

const projectAt = (href: string) => {
  const id = /^\/dashboard\/projects\/([^/?#]+)/.exec(href)?.[1];
  return id ? workspaceState().projects.find((p) => p.id === decodeURIComponent(id)) : undefined;
};
/** A project's page is a desk's place only while the project is on it. */
const stillOn = (id: string, href: string) => {
  const project = projectAt(href);
  const desk = desksState().desks.find((d) => d.id === id);
  return !project || !desk || projectOn(desk, project, orgsState());
};

/** The page a desk opens on: where it was left, while that's still on it. */
export function pageFor(id: string): string {
  if (id === NEW) return NEW_DESK;
  const place = placeOn(id);
  return place && stillOn(id, place.href) ? place.href : HOME;
}

/** The page that's open now: it's the desk's place, or it says which desk it belongs on. */
export function deskHere(place: string, key = entry()) {
  const s = desksState();
  const path = place.split("?")[0];
  const was = key ? entries.get(key) : undefined;
  const about = settingsOf(path);
  if (about) enter(about);
  else if (was && was !== s.current && was !== NEW && s.desks.some((d) => d.id === was)) enter(was);
  else {
    if (s.current === NEW) enter(deskBefore());
    const project = projectAt(path);
    const now = desksState();
    // Opened from a search or a link: over to a desk it's on, if it's on one.
    if (project && !now.desks.some((d) => d.id === now.current && projectOn(d, project, orgsState()))) {
      const on = now.desks.find((d) => projectOn(d, project, orgsState()));
      if (on) enter(on.id);
    }
  }
  const { current } = desksState();
  if (key) entries.set(key, current);
  if (current !== NEW && !passing(path)) putPlace(current, { href: place });
}

/** Stand on `id` now, with its page (`href`: another than it was left on) and its panel. */
export function land(id: string, href?: string) {
  const { current } = desksState();
  if (id === current && !href) return deskMotion.set(null);
  const { open, view } = teammatePanel.get();
  if (id !== current) {
    crossing?.leaving(current);
    if (current !== NEW) putPlace(current, { panel: { open, view } });
    enter(id);
    crossing?.arriving(id);
  }
  const place = placeOn(id);
  const to = href ?? pageFor(id);
  if (id !== current) {
    if (place?.panel?.open && place.panel.view) openTeammate(place.panel.view);
    else closeTeammate();
  }
  deskMotion.set(null);
  if (to !== here()) {
    setAway(!!router);
    void router?.navigate({ href: to });
  } else {
    const key = entry();
    if (key) entries.set(key, id);
  }
}

const still = () => typeof matchMedia !== "undefined" && matchMedia("(prefers-reduced-motion: reduce)").matches;
export const SLIDE_MS = 340;
/** The drawer's curve, near enough: quick away, long to settle. */
const eased = (t: number) => 1 - (1 - t) ** 3.4;

let run = 0;
/** Move something from 0 to 1, drawn each frame; a newer one, or `stopSlide`, ends it where it is. */
export function slide(draw: (at: number) => void, done: () => void) {
  const mine = ++run;
  const from = performance.now();
  const step = () => {
    if (mine !== run) return;
    const t = Math.min(1, (performance.now() - from) / SLIDE_MS);
    draw(eased(t));
    // The last frame is on the screen before what comes after it, which may take longer than a frame.
    requestAnimationFrame(t < 1 ? step : () => mine === run && done());
  };
  requestAnimationFrame(step);
}
export const stopSlide = () => void run++;

/** The sidebar's own way there: it scrolls. False where it isn't on the screen. */
type Pager = (id: string) => boolean;
const pagers = new Set<Pager>();
export const holdPager = (p: Pager) => {
  pagers.add(p);
  return () => void pagers.delete(p);
};

/** Where a slide that's under way ends. */
let heading: string | null = null;
export const headTo = (id: string | null) => void (heading = id);

/** Go to a desk, the way a swipe would. */
export function goDesk(id: string) {
  // One key after another: on from where the last one was going.
  if (heading) {
    const to = heading;
    stopSlide();
    heading = null;
    if (to === id) return land(id);
    land(to);
  }
  const s = desksState();
  const pages = pagesOf(s);
  const [a, b] = [s.current, id].map((x) => pages.findIndex((d) => d.id === x));
  if (id === s.current || a < 0) return;
  if (b < 0) return id === NEW ? land(NEW) : undefined;
  if (still()) return land(id);
  heading = id;
  if ([...pagers].some((p) => p(id))) return;
  const [from, to] = b > a ? [s.current, id] : [id, s.current];
  slide(
    (at) => deskMotion.set({ from, to, f: b > a ? at : 1 - at }),
    () => ((heading = null), land(id)),
  );
}

/** The next one or the one before; `NEW` isn't among them: a key held down doesn't start making one. */
export function stepDesk(by: 1 | -1) {
  const { desks, current: on } = desksState();
  const current = heading ?? on;
  const at = current === NEW ? desks.length : desks.findIndex((d) => d.id === current);
  const to = desks[at + by];
  if (to) goDesk(to.id);
}

/** Take a desk away and go on to the one beside it. Only the desk goes, and it can be had back. */
export function removeDesk(desk: Desk) {
  const { desks, current } = desksState();
  if (desks.length < 2) return showNotice({ text: "Your last space stays." });
  const at = desks.findIndex((d) => d.id === desk.id);
  const on = desk.id === current;
  if (on) land((desks[at + 1] ?? desks[at - 1]).id);
  const undo = dropDesk(desk.id);
  if (!undo) return;
  showNotice({
    text: `${deskName(desk, orgsState().orgs)} is off your spaces. Everything in it stays.`,
    action: { label: "Undo", run: () => (undo(), on && goDesk(desk.id)) },
  });
}

/** The temporary desks whose time is up go, and say so. */
export function endOnTime() {
  const now = Date.now();
  const { desks, current } = desksState();
  const over = desks.filter((d) => d.life && d.life.to <= now);
  if (!over.length) return;
  const next = desks.find((d) => !over.includes(d));
  if (next && over.some((d) => d.id === current)) land(next.id);
  for (const { desk, back } of endDesks(now)) {
    showNotice({ text: `${deskName(desk, orgsState().orgs)} has ended. Everything in it stays.`, action: { label: "Keep the space", run: () => (back(), changeDesk(desk.id, { life: undefined })) }, stays: true });
  }
}

/** Dropped on a space's mark: it's on that one too. On the mark of a new one, that's made with it. */
export function dropOn(to: string, kind: "projects" | "bots", id: string, scope: Scopes, name: string) {
  if (to === NEW) return newWith(kind, id, scope);
  const desk = deskById(desksState(), to);
  if (!desk) return;
  const on = deskName(desk, orgsState().orgs);
  if (isOn(desk, kind, id, scope)) return showNotice({ text: `${name} is on ${on} already.` });
  putOn(to, kind, id, scope, true);
  showNotice({ text: `${name} is on ${on} now.`, action: { label: "Undo", run: () => putOn(to, kind, id, scope, false) } });
}

export function newWith(kind: "projects" | "bots", id: string, scope: Scopes) {
  putOn(NEW, kind, id, scope, true);
  goDesk(NEW);
}
