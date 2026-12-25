import { trail, within } from "../folder";

/** A deleted file: in the trash, or in a versioned bucket marked as deleted with its versions still there. */
export type Gone = {
  key: string;
  path: string;
  bytes?: number;
  at: number;
  until?: number;
  /** Another file has its name now: this one was written over. */
  replaced?: boolean;
};
/** Files of one folder that were deleted together. */
export type Together = { folder: string; files: Gone[]; from: number; to: number; bytes: number };

/** A large folder is deleted a thousand files at a time, so its files are this far apart at most (ms). */
const apart = 1000;

/** The folder all of these are in. */
function shared(files: readonly Gone[]) {
  let folder = within(files[0].path);
  for (const f of files) while (!f.path.startsWith(folder)) folder = within(folder.slice(0, -1));
  return folder;
}

/** `gone`, newest first, with what was deleted together from one folder as one. */
export function together(gone: readonly Gone[]): (Gone | Together)[] {
  const out: (Gone | Together)[] = [];
  const put = (files: Gone[]) => {
    const folder = files.length > 1 ? shared(files) : "";
    if (folder) return void out.push({ folder, files, from: files.at(-1)!.at, to: files[0].at, bytes: files.reduce((n, f) => n + (f.bytes ?? 0), 0) });
    // Several folders at once: one each.
    const tops = new Map<string, Gone[]>();
    for (const f of files) {
      const top = within(f.path) && trail(within(f.path))[0];
      if (files.length > 1 && top) tops.set(top, [...(tops.get(top) ?? []), f]);
      else out.push(f);
    }
    tops.forEach((of) => (of.length > 1 ? put(of) : out.push(of[0])));
  };
  let run: Gone[] = [];
  const end = () => {
    if (run.length) put(run);
    run = [];
  };
  for (const g of gone) {
    // One that was written over wasn't deleted with anything.
    if (g.replaced) {
      out.push(g);
      continue;
    }
    if (run.length && run.at(-1)!.at - g.at > apart) end();
    run.push(g);
  }
  end();
  const at = (x: Gone | Together) => ("files" in x ? x.to : x.at);
  return out.sort((x, y) => at(y) - at(x));
}
