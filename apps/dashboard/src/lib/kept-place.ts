import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type RefObject } from "react";
import { subscribeToken } from "./code-token";

/**
 * How a part of the page is. `grey`: only its stand-in is there. `partly`: it's there, and some of
 * its figures are on their way. `lost`: some of it couldn't be read, so it says nothing of how high
 * the part is.
 */
export type Is = "grey" | "partly" | "here" | "lost" | "none";
/** `top`: as high as it got on its way to `h`, where that was more (grey stand-ins can take a line more than the figures). */
type Place = { of: string; w: number; h: number; top?: number };

const KEPT = "roll.home.places";
// Whoever comes next has other things.
subscribeToken(() => {
  try {
    localStorage.removeItem(KEPT);
  } catch {
    // No storage: nothing was kept.
  }
});
function kept(): Record<string, Place | undefined> {
  try {
    return JSON.parse(localStorage.getItem(KEPT) ?? "{}") || {};
  } catch {
    return {};
  }
}
function keep(part: string, place: Place) {
  const all = kept();
  const was = all[part];
  if (was?.of === place.of && was.w === place.w && was.h === place.h && was.top === place.top) return;
  try {
    localStorage.setItem(KEPT, JSON.stringify({ ...all, [part]: place }));
  } catch {
    // No storage (a private window): each visit goes by the stand-in's own height.
  }
}

/** What a part was `of` the last time in this browser: undefined where it wasn't there yet or isn't known. */
export const lastOf = (part: string): string | undefined => kept()[part]?.of;
/** Whether it may come: only what had nothing to show the last time gets no place. */
export const mayCome = (part: string): boolean => kept()[part]?.h !== 0;

/**
 * For the server's HTML, right behind such a part of `<view>/<name>`: gives it its place before the page is drawn,
 * which its own code would do only once that's here. The view is the desk this tab is on (`lib/desks.ts`).
 */
export const placeScript = (name: string, first: number) =>
  `try{(function(s,u){var p=(JSON.parse(s.getItem("${KEPT}"))||{})[(sessionStorage.getItem("roll.desk")||s.getItem("roll.app.scope")||"personal")+"/${name}"];if(!p||p.h)u.style.height=(p&&[0,p.w].includes(u.offsetWidth)?p.top||p.h:${first})+"px"})(localStorage,document.currentScript.previousElementSibling)}catch(e){}`;

/** Room that's kept for this visit only: a picture of the page leaves it out (`lib/desk-stills.ts`), as the next visit does. */
function keepRoom(at: HTMLElement, h: number) {
  at.style.minHeight = `${h}px`;
  at.dataset.room = "";
}

const never = () => () => {};
/** While the page is still as the server drew it, which knows nothing of this browser: not the last visit, nor whose Home it was. */
export const useEarly = () => useSyncExternalStore(never, () => false, () => true);

/** What stood in each list, and in what order. */
const order = new Map<string, readonly string[]>();
subscribeToken(() => order.clear());
/**
 * Each of them where it stands: what has stood for a second isn't pushed aside by what comes in later, which is put behind
 * it, nor by a visit elsewhere: `list` stands the same when they come back.
 */
export function useInPlace<T extends { key: string }>(list: string, all: readonly T[]): T[] {
  const stood = order.get(list) ?? [];
  const at = ({ key }: T) => (stood.includes(key) ? stood.indexOf(key) : stood.length);
  const now = [...all].sort((a, b) => at(a) - at(b));
  const keys = now.map((t) => t.key).join("\n");
  useEffect(() => {
    // Nothing yet, as while it's read, is no order.
    if (!keys) return;
    const id = setTimeout(() => order.set(list, keys.split("\n")), 1_000);
    return () => clearTimeout(id);
  }, [list, keys]);
  return now;
}

/**
 * Keeps a part of the page in its place while it's read, so nothing under it moves once it's here:
 * it's as high as the last time in this browser, where the page is as wide and the part is `of` as
 * much, and what comes in never makes it lower than what stood there. What had nothing to show the
 * last time gets no place, unless it was `of` something else. `says`: what's in it, where more of that may come and still fit in its place. `first`: how
 * high most of them are, for one that was never here. When nothing comes, that room goes with the visit.
 */
export function usePlace<E extends HTMLElement = HTMLElement>(part: string, is: Is, of = "", says = "", first = 0): RefObject<E | null> {
  const el = useRef<E>(null);
  const early = useEarly();
  const stood = useRef<{ part: string; w: number; h: number; /** Without the place kept for it. */ own: number; /** Some of it was still to come. */ waits: boolean }>(undefined);
  useLayoutEffect(() => {
    const at = el.current;
    if (early) return;
    if (is === "none") keep(part, { of, w: 0, h: 0 });
    if (!at) return;
    if (is === "none") {
      const { current: was } = stood;
      if (was?.waits && was.part === part) keepRoom(at, was.h);
      return;
    }
    let most = { w: 0, h: 0 };
    const lay = () => {
      const { style } = at;
      style.display = style.height = style.minHeight = style.overflow = "";
      const [w, h] = [at.offsetWidth, at.offsetHeight];
      const last = kept()[part];
      const same = !!last && last.of === of && last.w === w;
      const before = stood.current?.part === part && stood.current.w === w ? stood.current : undefined;
      const gone = !!last && !last.h && last.of === of;
      const room = same ? (last.top ?? last.h) : gone ? 0 : first;
      if (is === "grey") {
        if (gone) style.display = "none";
        else if (room) [style.height, style.overflow] = [`${room}px`, "hidden"];
      } else if (is === "partly") {
        if (room > h) keepRoom(at, room);
      } else {
        // As high as it got at this width: a narrower window's is another height.
        most = { w, h: most.w === w ? Math.max(most.h, h) : h };
        // It came to the same again, so it was as high on the way.
        const top = Math.max(before?.own ?? 0, same && last.h === most.h ? room : 0);
        if (is === "here") keep(part, { of, ...most, ...(top > most.h && { top }) });
        // How high it was on the way counts once: what goes away after that takes its room with it.
        if (is === "here" && before) [before.own, before.waits] = [0, false];
        if (before && before.h > h) keepRoom(at, before.h);
        return;
      }
      stood.current = { part, w, h: at.offsetHeight, own: is === "partly" ? Math.max(before?.own ?? 0, h) : 0, waits: true };
    };
    lay();
    // Its width changes with the window, and with what's beside the page.
    const seen = new ResizeObserver(lay);
    seen.observe(at);
    return () => seen.disconnect();
  }, [early, part, is, of, says, first]);
  return el;
}

/**
 * The place of a part whose lines come one by one (`says`: all of them so far), the last asked for once
 * `all` is there: those get two seconds. Another part shown instead (its view was switched to) has its own two.
 * `first`: how high most are, for one that was never here and that has lines to come.
 */
export function useLinesPlace<E extends HTMLElement = HTMLElement>(part: string, says: string, all: boolean, first = 0): RefObject<E | null> {
  const [had, set] = useState(all ? part : null);
  const [came, setCame] = useState({ part, all });
  if (came.part !== part) setCame({ part, all });
  const settled = had === part;
  useEffect(() => {
    // Left, so coming back starts anew.
    if (had !== null && had !== part) return set(null);
    if (!all || had === part) return;
    const id = setTimeout(() => set(part), 2_000);
    return () => clearTimeout(id);
  }, [all, had, part]);
  return usePlace<E>(part, says ? (settled ? "here" : "partly") : settled ? "none" : "grey", "", says, came.all ? 0 : first);
}
