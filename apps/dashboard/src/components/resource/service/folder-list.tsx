import { useMemo, useState } from "react";
import { ChevronRight } from "lucide-react";
import { formatBytes } from "@/lib/roll-api";
import type { Kept } from "@/lib/folder-rules";
import { filesOf, going, type Folder } from "./folder-files";

type Dir = { files: { name: string; bytes: number }[]; dirs: Map<string, Dir>; count: number; bytes: number };
function treeOf(files: Kept[]): Dir {
  const empty = (): Dir => ({ files: [], dirs: new Map(), count: 0, bytes: 0 });
  const top = empty();
  for (const { path, file } of files) {
    const parts = path.split("/");
    const name = parts.pop()!;
    let at = top;
    for (const p of parts) {
      let next = at.dirs.get(p);
      if (!next) at.dirs.set(p, (next = empty()));
      next.count++;
      next.bytes += file.size;
      at = next;
    }
    at.files.push({ name, bytes: file.size });
  }
  return top;
}
const byName = (a: string, b: string) => a.localeCompare(b, "en", { numeric: true });
const FIRST = 200;

/** What goes and what stays, a folder at a time: some have thousands of files. */
export function FolderList({ folder }: { folder: Folder }) {
  const { files, tree } = useMemo(() => {
    const { files } = going(folder);
    return { files, tree: treeOf(files) };
  }, [folder]);
  const stays = [...folder.odd.filter((path) => !folder.also.includes(path)).map((path) => ({ path, folder: false, why: "May hold secrets" })), ...folder.left.map((l) => ({ ...l, why: l.why ?? "Never sent" }))].sort((a, b) => byName(a.path, b.path));
  return (
    <div className="ap-holds" role="group" aria-label="What goes and what stays" tabIndex={-1}>
      {files.length > 0 && <h4>Goes</h4>}
      <Inside dir={tree} />
      {stays.length > 0 && <h4>Stays with you</h4>}
      <Some of={stays}>
        {(l) => (
          <li key={l.path} data-stays="">
            <span title={l.path}>{l.path + (l.folder ? "/" : "")}</span>
            <small>{l.why}</small>
          </li>
        )}
      </Some>
    </div>
  );
}

function Some<T>({ of, children }: { of: readonly T[]; children: (x: T) => React.ReactNode }) {
  const [n, more] = useState(FIRST);
  return (
    <ul>
      {of.slice(0, n).map(children)}
      {of.length > n && (
        <li>
          <button type="button" onClick={() => more(n + 1000)}>
            {(of.length - n).toLocaleString("en")} more
          </button>
        </li>
      )}
    </ul>
  );
}

type Row = { name: string; dir?: Dir; bytes: number };
function Inside({ dir }: { dir: Dir }) {
  const rows: Row[] = [...[...dir.dirs].sort(([a], [b]) => byName(a, b)).map(([name, dir]) => ({ name, dir, bytes: dir.bytes })), ...dir.files.toSorted((a, b) => byName(a.name, b.name))];
  return <Some of={rows}>{(r) => (r.dir ? <Sub key={r.name + "/"} name={r.name} dir={r.dir} /> : <li key={r.name}><span title={r.name}>{r.name}</span><small>{formatBytes(r.bytes)}</small></li>)}</Some>;
}
function Sub({ name, dir }: { name: string; dir: Dir }) {
  const [open, set] = useState(false);
  return (
    <li>
      <button type="button" aria-expanded={open} onClick={() => set(!open)}>
        <ChevronRight />
        <span title={name}>{name}</span>
        <small>
          {filesOf(dir.count)}, {formatBytes(dir.bytes)}
        </small>
      </button>
      {open && <Inside dir={dir} />}
    </li>
  );
}
