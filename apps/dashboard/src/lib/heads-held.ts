/**
 * Every bot's head stands still while something slides under a hand (`bot-head.ts` moves them), and goes
 * on from where it was: Safari puts a scroller back on its snap point whenever anything in it is drawn
 * anew. A file of its own, so that holding them doesn't load what moves them.
 */
export const heads = { held: false, free: null as (() => void) | null };

export function holdHeads(on: boolean) {
  if (heads.held === on) return;
  heads.held = on;
  if (!on) heads.free?.();
}
