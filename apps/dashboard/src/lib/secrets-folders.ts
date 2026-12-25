import type { Grid, Grids } from "./secrets-api";

type Read = <T>(path: string) => Promise<T>;

/** The folders one answer has. `half`: there are others, so nothing may be said of all of them. */
export type Folders = { grids: Grid[]; half: boolean };

/**
 * A project's folders, as many as an answer holds at a time. Where a server can't go on after those, the others
 * are only read when somebody opens them (`oneFolder`), never one after the other: a folder read by itself counts as a use of what it takes in from
 * another project or an approved import, and an old one must not look used because a page was open.
 */
export async function foldersOf(project: string, read: Read): Promise<Folders> {
  const all = `/v1/secrets/projects/${encodeURIComponent(project)}/grid?all=true`;
  const first = await read<Grids | Grid>(all);
  // A server from before `all` takes it for a question about the top folder.
  if (!("grids" in first)) return { grids: [first], half: first.folders.length > 0 };
  const grids = [...first.grids];
  for (let more = first.truncated; more; ) {
    const last = grids.at(-1)?.path;
    const next = last === undefined ? undefined : await read<Grids | Grid>(`${all}&after=${encodeURIComponent(last)}`).catch(() => undefined);
    // It couldn't be read, or this server is from before `all`, or from before `after` and begins again.
    if (!next || !("grids" in next) || next.grids.some((g) => g.path <= last!)) return { grids, half: true };
    grids.push(...next.grids);
    more = next.truncated;
    if (more && !next.grids.length) return { grids, half: true };
  }
  return { grids, half: false };
}

/** Every folder, or an error: for whatever counts what's in them, or says who loses something. */
export async function everyFolder(project: string, read: Read): Promise<Grid[]> {
  const { grids, half } = await foldersOf(project, read);
  if (half) throw new Error("There are more folders in Secrets than were read");
  return grids;
}

export const oneFolder = (project: string, path: string, read: Read) => read<Grid>(`/v1/secrets/projects/${encodeURIComponent(project)}/grid?path=${encodeURIComponent(path)}`);
