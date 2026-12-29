/**
 * What each desk's page looked like as it was left (lib/desk-switch.ts), to show while a swipe goes
 * back to it, and small in the overview of them all. A copy of the page's own elements, canvases'
 * pictures and scrolled places too, so it's drawn in the theme and the size of now. Only in this
 * tab's memory, and gone when somebody else signs in.
 */
import { subscribeToken } from "./code-token";

export interface Still {
  el: HTMLElement;
  /** The panel's own edge, which is outside of what moves. */
  line: number;
  /** How wide and high the page's panel was, and how far it was scrolled past the window's top. */
  width: number;
  height: number;
  top: number;
  /** Where the page itself was scrolled to, for it to stand there again. */
  scroll: { window: number; panel: number };
}

const stills = new Map<string, Still>();
/** The desks that keep one: the last few. */
const KEEP = 6;
/** A page of more than this many elements isn't copied: that would be felt. */
const MOST = 6000;
/** The sidebar's middle of a desk that was left with something opened in it (its places): what stands there when they come back. */
const sides = new Map<string, HTMLElement>();
subscribeToken(() => {
  stills.clear();
  sides.clear();
});

export const PAGE = '[data-scroll-restoration-id="page"]';
export const pagePanel = () => document.querySelector<HTMLElement>(PAGE);
/** Whether something in it is still on its way. A line that only keeps its room (`StepsLine`) says so for good. */
export const isComing = (page: HTMLElement | null) => [...(page?.querySelectorAll(".skeleton-in, [aria-busy='true']") ?? [])].some((el) => !el.closest('[data-room="all"]'));
export const stillOf = (id: string): Still | undefined => stills.get(id);
export const sideOf = (id: string): HTMLElement | undefined => sides.get(id);
export const forgetStill = (id: string) => void stills.delete(id);

/** What the copy must not have: it's a picture. */
const LIVE = "script, iframe, video, audio, object, embed, dialog";
const NAMES = ["id", "name", "for", "autofocus", "aria-controls", "aria-labelledby", "aria-describedby", "data-scroll-restoration-id", "data-testid"];

/** A copy that's only to look at. */
function copied(from: HTMLElement): HTMLElement {
  const el = from.cloneNode(true) as HTMLElement;
  el.querySelectorAll(LIVE).forEach((x) => x.remove());
  for (const x of [el, ...el.querySelectorAll<HTMLElement>("*")]) for (const n of NAMES) x.removeAttribute(n);
  return el;
}

/** The sidebar's middle as it stands on desk `id`, while something is opened in it. */
export function takeSide(id: string) {
  const all = document.querySelectorAll<HTMLElement>(`[data-desk-pager] [data-desk="${CSS.escape(id)}"] [data-inside]`);
  const from = [...all].find((el) => el.offsetWidth);
  if (!from) return void sides.delete(id);
  const at = from.querySelector("[data-scroll]")?.scrollTop;
  const el = copied(from);
  el.dataset.deskStill = "";
  if (at) el.dataset.wasAt = String(at);
  sides.set(id, el);
}

/** `page` as it stands now (the open one's panel), copied for desk `id`. */
export function takeStill(id: string, page = pagePanel()) {
  if (!page || !page.offsetWidth || page.getElementsByTagName("*").length > MOST) return forgetStill(id);
  const el = page.cloneNode(true) as HTMLElement;
  const [was, now] = [page.querySelectorAll<HTMLElement>("*"), el.querySelectorAll<HTMLElement>("*")];
  was.forEach((from, i) => {
    const to = now[i];
    if (from instanceof HTMLCanvasElement && to instanceof HTMLCanvasElement && from.width && from.height) {
      try {
        to.width = from.width;
        to.height = from.height;
        to.getContext("2d")?.drawImage(from, 0, 0);
      } catch {
        // A canvas the browser won't hand out: blank in the picture.
      }
    }
    if ((from instanceof HTMLInputElement || from instanceof HTMLTextAreaElement) && from.type !== "password") to.setAttribute("value", from.value);
    if (from.scrollTop || from.scrollLeft) to.dataset.wasAt = `${from.scrollTop} ${from.scrollLeft}`;
  });
  el.querySelectorAll(LIVE).forEach((x) => x.remove());
  for (const x of [el, ...el.querySelectorAll<HTMLElement>("*")]) for (const n of NAMES) x.removeAttribute(n);
  // Room that was kept for that visit alone (`usePlace`), and how far a swipe had moved it: the next one has neither.
  for (const x of el.querySelectorAll<HTMLElement>("[data-room]")) x.dataset.room === "all" ? x.remove() : (x.style.minHeight = "");
  for (const x of el.children) (x as HTMLElement).style?.removeProperty("translate");
  el.removeAttribute("style");
  delete el.dataset.deskMoving;
  delete el.dataset.pictured;
  el.dataset.deskStill = "";
  const box = page.getBoundingClientRect();
  stills.delete(id);
  stills.set(id, { el, line: page.clientLeft, width: page.offsetWidth, height: page.offsetHeight, top: Math.max(0, -box.top), scroll: { window: window.scrollY, panel: page.scrollTop } });
  for (const old of stills.keys()) if (stills.size > KEEP) stills.delete(old);
}

/** Its inner scrollers where they were: only once it's in the document can they be. */
export function scrollStill(s: Still) {
  s.el.scrollTop = s.scroll.panel;
  for (const x of s.el.querySelectorAll<HTMLElement>("[data-was-at]")) {
    const [top, left] = (x.dataset.wasAt ?? "").split(" ").map(Number);
    if (top) x.scrollTop = top;
    if (left) x.scrollLeft = left;
  }
}
