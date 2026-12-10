/** Past this many rows a list has a search (a project's members, a repo's issues, a project's flows). */
export const FIND_FROM = 8;

/** Whether any of `texts` has what was typed (any case, spaces at its ends ignored); nothing typed matches all. */
export function found(find: string, ...texts: (string | number | null | undefined)[]): boolean {
  const q = find.trim().toLowerCase();
  return !q || texts.some((t) => t != null && String(t).toLowerCase().includes(q));
}
