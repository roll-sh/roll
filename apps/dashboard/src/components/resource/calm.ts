/** The canvas's cards as the frame finds them, whoever draws them: the canvas, a card, and what on it a page also shows. */
const canvas = "[data-canvas]";
const card = "[data-card-key]";
export const canvasOf = () => document.querySelector<HTMLElement>(canvas);
export const cardOf = (key: string) => document.querySelector<HTMLElement>(`${canvas} [data-card-key="${CSS.escape(key)}"]`);
/** Which card an event is about. */
export const cardAt = (e: Event) => (e.target as Element).closest?.<HTMLElement>(`${canvas} ${card}`)?.dataset.cardKey;

/** The cards somebody can see now. */
export function inView() {
  const stage = canvasOf()?.getBoundingClientRect();
  if (!stage) return [];
  return [...document.querySelectorAll<HTMLElement>(`${canvas} ${card}`)]
    .filter((el) => {
      const r = el.getBoundingClientRect();
      return r.right > stage.left && r.left < stage.right && r.bottom > stage.top && r.top < stage.bottom;
    })
    .map((el) => el.dataset.cardKey!);
}

let last = 0;
if (typeof window !== "undefined") for (const type of ["pointermove", "pointerdown", "wheel", "keydown"]) window.addEventListener(type, () => (last = performance.now()), { capture: true, passive: true });
const idle = (run: () => void) => (typeof requestIdleCallback === "function" ? requestIdleCallback(run) : setTimeout(run, 60));

/** Waits until nobody has done anything for a moment, nothing moves and the browser has nothing to do. */
export const calm = () =>
  new Promise<void>((go) => {
    const look = () =>
      idle(() => {
        const wait = last + 300 - performance.now();
        if (wait > 0 || document.hidden || document.querySelector(".rp-page[data-moving]")) setTimeout(look, Math.max(60, document.hidden ? 1000 : wait));
        else go();
      });
    look();
  });
