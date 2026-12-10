/**
 * A tab in a page's bar (a repo's, an owner's, a package's): the current one has a line under what
 * it says, as wide as its icon, label and count and no wider.
 */
export const tabLink = (active: boolean) =>
  `relative flex h-11 shrink-0 items-center gap-1.5 px-2.5 text-[13.5px] outline-none transition-colors duration-150 after:absolute after:inset-x-2.5 after:bottom-0 after:h-0.5 after:rounded-full after:bg-fg after:transition-opacity after:duration-150 focus-visible:text-fg focus-visible:outline-2 focus-visible:-outline-offset-4 focus-visible:outline-line-2 focus-visible:outline-solid rounded-lg ${
    active ? "font-medium text-fg" : "text-muted after:opacity-0 hover:text-fg"
  }`;
