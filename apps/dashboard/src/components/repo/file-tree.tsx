import { ChevronRight, File, FileSymlink, Folder, FolderGit2, PanelLeftClose, PanelLeftOpen } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { Link } from "@/components/link";
import { codeApi, type TreeEntry } from "@/lib/code-api";
import { blobHref, treeHref } from "./paths";

/** Directories read so far, by `repo@rev:path`: going from file to file never asks twice. */
const listed = new Map<string, Promise<TreeEntry[]>>();
function list(repo: string, rev: string, path: string) {
  const key = `${repo}@${rev}:${path}`;
  let p = listed.get(key);
  if (!p) {
    p = codeApi.tree(repo, rev, path).then(
      (t) => [...t.entries].sort((a, b) => Number(b.kind === "dir") - Number(a.kind === "dir") || a.name.localeCompare(b.name, "en", { numeric: true })),
      (e) => {
        listed.delete(key);
        throw e;
      },
    );
    listed.set(key, p);
  }
  return p;
}

// Whether the tree is open: this browser's choice, kept (a convenience, so a failed read is "open").
const KEY = "roll.repo.tree";
const changed = new Set<() => void>();
function readOpen() {
  try {
    return localStorage.getItem(KEY) !== "0";
  } catch {
    return true;
  }
}
function setOpen(open: boolean) {
  try {
    localStorage.setItem(KEY, open ? "1" : "0");
  } catch {
    // Storage off: the choice lasts this page.
  }
  changed.forEach((f) => f());
}
const subscribe = (f: () => void) => {
  changed.add(f);
  return () => changed.delete(f);
};

/** The ancestors of `path` (and it, for a directory): what opens to show where you are. */
const ancestors = (path: string, dir: boolean) => {
  const parts = path.split("/").filter(Boolean);
  const n = dir ? parts.length : parts.length - 1;
  return Array.from({ length: n }, (_, i) => parts.slice(0, i + 1).join("/"));
};

/**
 * The repository's files beside a file or a directory on wide screens, as GitHub has it: open
 * to where you are, every directory read when it's first opened, the current entry marked. It
 * folds away to a button (kept per browser); phones never see it (the breadcrumbs do its job).
 */
export function FileTree({ repo, rev, path, dir }: { repo: string; rev: string; path: string; dir: boolean }) {
  const open = useSyncExternalStore(subscribe, readOpen, () => true);
  if (!open) {
    return (
      <div className="hidden shrink-0 xl:block">
        <button
          type="button"
          onClick={() => setOpen(true)}
          aria-label="Show the file tree"
          title="Show the file tree"
          className="sticky top-24 grid size-9 place-items-center rounded-lg border border-line bg-panel text-subtle transition-colors hover:border-line-2 hover:text-fg"
        >
          <PanelLeftOpen className="size-4" />
        </button>
      </div>
    );
  }
  return (
    <aside aria-label="Files" className="hidden w-72 shrink-0 xl:block">
      <div className="sticky top-24 flex max-h-[calc(100svh-7rem)] flex-col overflow-hidden rounded-xl border border-line bg-panel">
        <div className="flex h-10 shrink-0 items-center gap-2 border-b border-line pr-1.5 pl-3.5 text-[12.5px]">
          <span className="font-medium">Files</span>
          <button
            type="button"
            onClick={() => setOpen(false)}
            aria-label="Hide the file tree"
            title="Hide the file tree"
            className="ml-auto grid size-7 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.05] hover:text-fg"
          >
            <PanelLeftClose className="size-4" />
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto py-1.5 [scrollbar-width:thin]">
          <Level repo={repo} rev={rev} dir="" depth={0} current={path} openAt={ancestors(path, dir)} />
        </div>
      </div>
    </aside>
  );
}

function Level({ repo, rev, dir, depth, current, openAt }: { repo: string; rev: string; dir: string; depth: number; current: string; openAt: string[] }) {
  const [entries, setEntries] = useState<TreeEntry[] | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let alive = true;
    list(repo, rev, dir).then(
      (e) => alive && setEntries(e),
      () => alive && setFailed(true),
    );
    return () => {
      alive = false;
    };
  }, [repo, rev, dir]);
  const pad = { paddingLeft: 10 + depth * 14 };
  if (failed) return <p className="py-1 text-[12px] text-subtle" style={pad}>Couldn&apos;t read this folder.</p>;
  if (!entries)
    return (
      <div className="space-y-1.5 py-1" style={pad} aria-hidden>
        {[60, 45, 70].map((w) => (
          <div key={w} className="h-3 rounded bg-panel-2" style={{ width: `${w}%` }} />
        ))}
      </div>
    );
  return (
    <ul>
      {entries.map((e) => (
        <Row key={e.path} repo={repo} rev={rev} entry={e} depth={depth} current={current} openAt={openAt} />
      ))}
    </ul>
  );
}

function Row({ repo, rev, entry: e, depth, current, openAt }: { repo: string; rev: string; entry: TreeEntry; depth: number; current: string; openAt: string[] }) {
  const isDir = e.kind === "dir";
  const [expanded, setExpanded] = useState(() => isDir && openAt.includes(e.path));
  const here = e.path === current;
  const ref = useRef<HTMLAnchorElement>(null);
  useEffect(() => {
    if (here) ref.current?.scrollIntoView({ block: "nearest" });
  }, [here]);
  const Icon = isDir ? Folder : e.kind === "symlink" ? FileSymlink : e.kind === "submodule" ? FolderGit2 : File;
  return (
    <li>
      <div className={`group flex h-7 items-center rounded-md mx-1.5 transition-colors ${here ? "bg-fg/[0.08] text-fg" : "text-muted hover:bg-fg/[0.04] hover:text-fg"}`} style={{ paddingLeft: 4 + depth * 14 }}>
        {isDir ? (
          <button
            type="button"
            onClick={() => setExpanded((x) => !x)}
            aria-label={expanded ? `Fold ${e.name}` : `Open ${e.name}`}
            aria-expanded={expanded}
            className="grid size-5 shrink-0 place-items-center text-subtle hover:text-fg"
          >
            <ChevronRight className={`size-3.5 transition-transform duration-150 motion-reduce:transition-none ${expanded ? "rotate-90" : ""}`} />
          </button>
        ) : (
          <span className="size-5 shrink-0" />
        )}
        <Link
          ref={ref}
          href={isDir ? treeHref(repo, rev, e.path) : blobHref(repo, rev, e.path)}
          onClick={() => isDir && setExpanded(true)}
          aria-current={here ? "page" : undefined}
          title={e.path}
          className="flex min-w-0 flex-1 items-center gap-1.5 py-1 pr-2 text-[12.5px]"
        >
          <Icon className={`size-4 shrink-0 ${isDir ? "text-muted" : "text-subtle"}`} {...(isDir ? { fill: "currentColor", fillOpacity: 0.12 } : {})} />
          <span className="truncate">{e.name}</span>
        </Link>
      </div>
      {isDir && expanded && <Level repo={repo} rev={rev} dir={e.path} depth={depth + 1} current={current} openAt={openAt} />}
    </li>
  );
}
