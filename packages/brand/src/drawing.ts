import { useEffect, type DependencyList } from "react";

/**
 * What every canvas draws through. A browser can refuse a canvas at any moment (Safari's
 * `createPattern` throws when it can't have the picture back), and an error thrown in an effect
 * takes the whole page with it. A drawing is never worth the page: here a throw stops that drawing,
 * is said once, and everything around it stays.
 */

/** Wraps a function a drawing runs later (a frame, a resize): once any of them threw, none runs again. */
export type Guard = <A extends unknown[]>(run: (...args: A) => void) => (...args: A) => void;

let tell: ((error: unknown) => void) | undefined;
const said = new Set<string>();

/** Who hears of a drawing that stopped (the dashboard sends it to its server). */
export function onStoppedDrawing(to: (error: unknown) => void) {
  tell = to;
}

/** Once per page load for one error, however many drawings and frames run into it. */
function say(error: unknown) {
  const what = String(error);
  if (said.has(what)) return;
  said.add(what);
  console.error(error);
  tell?.(error);
}

/** One drawing's guard. `stopped` runs when it stops: put back what stood in for it. */
export function drawing(stopped?: () => void): Guard {
  let over = false;
  return (run) =>
    (...args) => {
      if (over) return;
      try {
        run(...args);
      } catch (error) {
        over = true;
        say(error);
        stopped?.();
      }
    };
}

/** `useEffect` for a canvas: its setup is guarded, and with it every function it passes through `guard`. */
export function useDrawing(draw: (guard: Guard) => void | (() => void), deps: DependencyList, stopped?: () => void) {
  useEffect(() => {
    let end: void | (() => void);
    const guard = drawing(stopped);
    guard(() => {
      end = draw(guard);
    })();
    return () => {
      if (typeof end === "function") end();
    };
  }, deps);
}

/** `tile` repeated as a fill, or null where the browser won't make one: draw it another way then. */
export function tiled(ctx: CanvasRenderingContext2D, tile: HTMLCanvasElement): CanvasPattern | null {
  try {
    return ctx.createPattern(tile, "repeat");
  } catch (error) {
    say(error);
    return null;
  }
}
