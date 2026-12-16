/**
 * A diff's files as a tree (GitHub's file tree beside a pull request's diff): folders first, then
 * files, each by name; a folder holding only a folder reads as one (`src/components/code`).
 */

export type DiffTreeNode =
  | { kind: "dir"; name: string; path: string; children: DiffTreeNode[] }
  | { kind: "file"; name: string; path: string };

type Dir = { files: Map<string, string>; dirs: Map<string, Dir> };

/** The tree of `paths` (files' paths, `/`-separated). */
export function diffTree(paths: string[]): DiffTreeNode[] {
  const root: Dir = { files: new Map(), dirs: new Map() };
  for (const path of paths) {
    const parts = path.split("/");
    let at = root;
    for (const part of parts.slice(0, -1)) {
      let next = at.dirs.get(part);
      if (!next) at.dirs.set(part, (next = { files: new Map(), dirs: new Map() }));
      at = next;
    }
    at.files.set(parts[parts.length - 1], path);
  }
  return nodes(root, "");
}

function nodes(d: Dir, prefix: string): DiffTreeNode[] {
  const byName = (a: [string, unknown], b: [string, unknown]) => a[0].localeCompare(b[0]);
  const dirs = [...d.dirs].sort(byName).map(([name, sub]): DiffTreeNode => {
    // A folder holding only a folder: one row for the run.
    let label = name;
    let at = sub;
    while (at.files.size === 0 && at.dirs.size === 1) {
      const [[next, inner]] = [...at.dirs];
      label += `/${next}`;
      at = inner;
    }
    const path = prefix + label;
    return { kind: "dir", name: label, path, children: nodes(at, `${path}/`) };
  });
  const files = [...d.files].sort(byName).map(([name, path]): DiffTreeNode => ({ kind: "file", name, path }));
  return [...dirs, ...files];
}

/** `tree` with only the files whose path holds `filter` (any case), and the folders they're in. */
export function filterTree(tree: DiffTreeNode[], filter: string): DiffTreeNode[] {
  const f = filter.trim().toLowerCase();
  if (!f) return tree;
  return tree.flatMap((n): DiffTreeNode[] => {
    if (n.kind === "file") return n.path.toLowerCase().includes(f) ? [n] : [];
    const children = filterTree(n.children, f);
    return children.length ? [{ ...n, children }] : [];
  });
}
