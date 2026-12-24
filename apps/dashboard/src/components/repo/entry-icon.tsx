import { File, FileArchive, FileCode2, FileCog, FileImage, FileJson2, FileLock2, FileSymlink, FileTerminal, FileText, Folder, FolderGit2, FolderOpen, type LucideIcon } from "lucide-react";
import type { EntryKind, TreeEntry } from "@/lib/code-api";

const KINDS: [RegExp, LucideIcon][] = [
  [/(\.lock|-lock\.(json|ya?ml)|\.sum)$/i, FileLock2],
  [/\.(png|jpe?g|gif|webp|avif|svg|ico|bmp)$/i, FileImage],
  [/\.(zip|tar|gz|tgz|bz2|xz|7z|jar|wasm|bin|pdf|woff2?|ttf|otf)$/i, FileArchive],
  [/^(readme|licen[sc]e|copying|notice|authors|changelog|contributing|code_of_conduct|security)(\..*)?$|\.(md|markdown|mdx|txt|rst|adoc)$/i, FileText],
  [/\.(sh|bash|zsh|fish|ps1|bat|cmd)$|^(makefile|justfile|dockerfile.*)$/i, FileTerminal],
  [/\.(json|jsonc|json5|ya?ml|toml|xml|csv|tsv)$/i, FileJson2],
  [/^\.|\.(ini|conf|cfg|env)$/i, FileCog],
];

/** What a file is, from its name: prose, data, a script, a picture, a lock file, settings, or code. */
function fileIcon(name: string): LucideIcon {
  for (const [re, icon] of KINDS) if (re.test(name)) return icon;
  return name.includes(".") ? FileCode2 : File;
}

/** Directories first, then by name, numbers in order (`v2` before `v10`). */
export const byKindThenName = (a: TreeEntry, b: TreeEntry) => Number(b.kind === "dir") - Number(a.kind === "dir") || a.name.localeCompare(b.name, "en", { numeric: true });

/** An entry's icon: a folder (open when it is), a submodule, a link, or the kind of file its name says. */
export function EntryIcon({ kind, name, open = false }: { kind: EntryKind; name: string; open?: boolean }) {
  if (kind === "dir") {
    const Dir = open ? FolderOpen : Folder;
    return <Dir className="size-4 shrink-0 text-(--folder)" fill="currentColor" fillOpacity={open ? 0.3 : 1} />;
  }
  const Icon = kind === "symlink" ? FileSymlink : kind === "submodule" ? FolderGit2 : fileIcon(name);
  return <Icon className="size-4 shrink-0 text-subtle" />;
}
