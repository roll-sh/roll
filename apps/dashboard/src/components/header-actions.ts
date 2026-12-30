/**
 * The header's right end on the public and marketing pages: two plain buttons, as tall as the
 * header's search. Signed out, `Sign in` outlined and `Get started` filled; signed in, `Dashboard`
 * outlined beside the viewer's portrait, or alone and filled on the marketing pages.
 */
const ACTION =
  "flex h-8 shrink-0 items-center rounded-lg px-3 text-[13px] font-medium tracking-[-0.01em] outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/70";

export const ACTION_QUIET = `${ACTION} border border-line-2 text-fg hover:bg-panel-2`;
export const ACTION_GO = `${ACTION} bg-fg text-bg ring-offset-2 ring-offset-bg hover:bg-fg/85`;
