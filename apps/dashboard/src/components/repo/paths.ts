/** URL builders for the public repo pages. Revisions and path segments are encoded; slashes kept. */

const seg = (path: string) => path.split("/").filter(Boolean).map(encodeURIComponent).join("/");

export const repoHref = (repo: string) => `/${repo}`;
export const treeHref = (repo: string, rev: string, path = "") =>
  `/${repo}/tree/${encodeURIComponent(rev)}${path ? `/${seg(path)}` : ""}`;
export const blobHref = (repo: string, rev: string, path: string) => `/${repo}/blob/${encodeURIComponent(rev)}/${seg(path)}`;
export const commitsHref = (repo: string, rev: string, path?: string) =>
  `/${repo}/commits/${encodeURIComponent(rev)}${path ? `?path=${encodeURIComponent(path)}` : ""}`;
/** Each part of a tag encoded (a tag may hold `/`). */
const tagPath = (tag: string) => tag.split("/").map(encodeURIComponent).join("/");
export const releasesHref = (repo: string) => `/${repo}/releases`;
export const releaseHref = (repo: string, tag: string) => `/${repo}/releases/tag/${tagPath(tag)}`;
export const newReleaseHref = (repo: string, tag?: string) => `/${repo}/releases/new${tag ? `?tag=${encodeURIComponent(tag)}` : ""}`;
export const branchesHref = (repo: string, tab?: "tags") => `/${repo}/branches${tab ? "?tab=tags" : ""}`;
export const changesetHref = (repo: string, id: string) => `/${repo}/changeset/${encodeURIComponent(id)}`;
export const changeHref = (repo: string, number: number | string) => `/${repo}/changes/${number}`;
export const runHref = (repo: string, n: number) => `/${repo}/ci/${n}`;
