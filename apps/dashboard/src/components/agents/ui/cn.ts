/** Join class names, skipping falsy ones (T3's `cn` without tailwind-merge: put overrides last and don't fight a base class). */
export function cn(...parts: (string | false | null | undefined)[]): string {
  return parts.filter(Boolean).join(" ");
}

/** `base` then the caller's class, which Base UI lets be a function of the part's state. */
export function mergeClass<S>(base: string, extra: string | ((state: S) => string | undefined) | undefined): string | ((state: S) => string) {
  if (typeof extra === "function") return (state: S) => cn(base, extra(state));
  return cn(base, extra);
}

/** The surface every dropdown shares (globals.css, `.pop`): no line around it, told from the page by its fill and its shadow. */
export const glass = "pop";

/** How they grow out of their trigger and go (globals.css). */
export const popupMotion = "drop-motion";

/** A row in a menu, select or list (T3's item: 28px, a neutral fill when highlighted). */
export const itemRow =
  "flex min-h-7 pointer-coarse:min-h-10 cursor-pointer select-none items-center gap-2 rounded-sm px-2 py-1 text-[13px] text-fg outline-none data-highlighted:bg-fg/[0.08] data-disabled:pointer-events-none data-disabled:cursor-not-allowed data-disabled:opacity-60 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-3.5 [&>svg:not([class*='text-'])]:text-muted";
