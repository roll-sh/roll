import { parseChangeQuery } from "./change-query";

/**
 * The lists' Sort menu (GitHub's): each order is the search's `sort:` qualifier
 * (`change-query.ts` reads it), so the address, the search box and the API say the same. Kept out
 * of `change-query.ts`, which the list routes' entry stubs load on every page.
 */

/** The orders the lists' Sort menu offers (GitHub's), as their `sort:` qualifier. */
export const SORTS: { value: string; label: string }[] = [
  { value: "created-desc", label: "Newest" },
  { value: "created-asc", label: "Oldest" },
  { value: "comments-desc", label: "Most commented" },
  { value: "comments-asc", label: "Least commented" },
  { value: "updated-desc", label: "Recently updated" },
  { value: "updated-asc", label: "Least recently updated" },
];

/** The search `q` with its `sort:` qualifier replaced (`value` null: none, the list's own order). */
export function withSort(q: string | undefined, value: string | null): string {
  const rest = (q ?? "").replace(/(^|\s)sort:\S+/gi, " ").replace(/\s+/g, " ").trim();
  return [rest, value ? `sort:${value}` : ""].filter(Boolean).join(" ");
}

/** The `sort:` qualifier a search names (`created-desc` for a bare `sort:created`), if any. */
export function sortIn(q: string | undefined): string | null {
  const s = parseChangeQuery(q);
  return s.sort ? `${s.sort}-${s.direction ?? "desc"}` : null;
}

