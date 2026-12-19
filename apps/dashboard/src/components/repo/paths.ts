/** URL builders for the public repo pages. Revisions and path segments are encoded; slashes kept. */

const seg = (path: string) => path.split("/").filter(Boolean).map(encodeURIComponent).join("/");

export const repoHref = (repo: string) => `/${repo}`;
export const treeHref = (repo: string, rev: string, path = "") =>
  `/${repo}/tree/${encodeURIComponent(rev)}${path ? `/${seg(path)}` : ""}`;
export const blobHref = (repo: string, rev: string, path: string) => `/${repo}/blob/${encodeURIComponent(rev)}/${seg(path)}`;
/** A file edited in the browser (GitHub's address), or deleted; a new one made, or files uploaded, in folder `path`. */
export const editHref = (repo: string, rev: string, path: string, mode: "edit" | "new" | "delete" | "upload" = "edit") =>
  `/${repo}/edit/${encodeURIComponent(rev)}/${seg(path)}${mode === "edit" ? "" : `${mode === "delete" || !path ? "" : "/"}?${mode}=1`}`;
export const commitsHref = (repo: string, rev: string, path?: string) =>
  `/${repo}/commits/${encodeURIComponent(rev)}${path ? `?path=${encodeURIComponent(path)}` : ""}`;
/** Each part of a tag encoded (a tag may hold `/`). */
const tagPath = (tag: string) => tag.split("/").map(encodeURIComponent).join("/");
export const releasesHref = (repo: string) => `/${repo}/releases`;
/** A repo's milestones (`?state=closed` the closed ones), one by its number, or the writers' form. */
export const milestonesHref = (repo: string, closed?: boolean) => `/${repo}/milestones${closed ? "?state=closed" : ""}`;
export const milestoneHref = (repo: string, number: number | "new") => `/${repo}/milestones/${number}`;
export const releaseHref = (repo: string, tag: string) => `/${repo}/releases/tag/${tagPath(tag)}`;
export const newReleaseHref = (repo: string, tag?: string) => `/${repo}/releases/new${tag ? `?tag=${encodeURIComponent(tag)}` : ""}`;
export const branchesHref = (repo: string, tab?: "tags") => `/${repo}/branches${tab ? "?tab=tags" : ""}`;
export const changesetHref = (repo: string, id: string) => `/${repo}/changeset/${encodeURIComponent(id)}`;
/** Two revisions compared (GitHub's `/compare/base...head`): each encoded, `...` between them. */
export const compareHref = (repo: string, base: string, head: string) => `/${repo}/compare/${encodeURIComponent(base)}...${encodeURIComponent(head)}`;
/** A compare page's address read back: what's before the first `...` (git refuses `..` in a ref
 *  name) and after it; null without one. */
export function compareSpec(splat: string): { base: string; head: string } | null {
  const at = splat.indexOf("...");
  if (at <= 0 || at + 3 >= splat.length) return null;
  return { base: splat.slice(0, at), head: splat.slice(at + 3) };
}
export const changeHref = (repo: string, number: number | string) => `/${repo}/changes/${number}`;
export const workHref = (repo: string, number: number | string) => `/${repo}/work/${number}`;
export const runHref = (repo: string, n: number) => `/${repo}/ci/${n}`;
