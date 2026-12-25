import type { Refusal } from "./doing";

let hears: ((no: Refusal) => boolean) | undefined;
/**
 * What's changed in `run` tells `hear` when it's refused, and not the notice: that's said where it was typed
 * or pressed. `hear` answers whether it's still there to say so. One inside another leaves it to the outer
 * one, which is what was used.
 */
export function heard(hear: (no: Refusal) => boolean, run: () => void) {
  const was = hears;
  hears ??= hear;
  try {
    run();
  } finally {
    hears = was;
  }
}
/** Who hears a refusal of what's changed right now. */
export const hearing = () => hears;
