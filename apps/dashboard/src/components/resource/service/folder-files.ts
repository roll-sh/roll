import { bundleOf, MAX_BYTES, MAX_FILE_BYTES } from "@/lib/bundle";
import { namedLikeSecret, sorted, type Kept, type Left, type Node } from "@/lib/folder-rules";
import { formatBytes } from "@/lib/roll-api";

/** A folder somebody chose or dropped. None of it is sent before they saw what goes. */
export type Folder = { name: string; files: Kept[]; /** What stays, as `roll up` has it. */ left: Left[]; /** Named like a key, a login or a database: each stays until somebody says it goes. */ odd: string[]; also: string[] };

const cut = (names: string[]) => (names.length > 4 ? [...names.slice(0, 3), `${names.length - 3} more`] : names);
export const listed = (names: string[]) => new Intl.ListFormat("en-GB").format(cut(names));
export const filesOf = (n: number) => `${n.toLocaleString("en")} ${n === 1 ? "file" : "files"}`;

export async function folderOf({ name, nodes }: { name: string; nodes: Node[] }): Promise<Folder> {
  const { files, left } = await sorted(nodes);
  // .DS_Store is the Mac's own, in every folder: nobody misses it.
  return { name, files, left: left.filter((l) => !l.path.endsWith(".DS_Store")), odd: files.map((f) => f.path).filter(namedLikeSecret).sort(), also: [] };
}

/** What goes, and why it can't when it can't. */
export function going({ files: all, odd, also }: Folder): { files: Kept[]; bytes: number; no?: string } {
  const stays = new Set(odd.filter((path) => !also.includes(path)));
  const files = all.filter((f) => !stays.has(f.path));
  const bytes = files.reduce((n, f) => n + f.file.size, 0);
  const big = files.find((f) => f.file.size > MAX_FILE_BYTES);
  const no = !files.length
    ? "There's nothing in it to deploy."
    : files.length === 1 && /\.(zip|t?gz|tar|rar|7z)$/i.test(files[0].path)
      ? "That's an archive. Unpack it, then choose the folder."
      : big
        ? `${big.path} is ${formatBytes(big.file.size)}. One file can be ${formatBytes(MAX_FILE_BYTES)} at most.`
        : bytes > MAX_BYTES
          ? `It's ${formatBytes(bytes)}, and a browser can send ${formatBytes(MAX_BYTES)}. Deploy it from a repository instead.`
          : undefined;
  return { files, bytes, no };
}

/** What roll looks for at the top of a folder to tell how it's built (crates/apps-build, `NothingDetected`). */
const STARTS = /^(Dockerfile|Procfile|package\.json|deno\.jsonc?|requirements\.txt|pyproject\.toml|go\.(mod|work)|Cargo\.toml|Gemfile|composer\.json|index\.php|pom\.xml|build\.gradle(\.kts)?|.+\.(cs|fs|vb)proj|.+\.sln|mix\.exs|build\.sbt|project\.clj|deps\.edn|gleam\.toml|Package\.swift|pubspec\.yaml|index\.html|start\.sh|main\.py|app\.py)$/;
/** Nothing at its top says how it's built. It can still be tried: roll may know more by then than this page does. */
export const unlikely = (files: readonly Kept[]) => !files.some((f) => STARTS.test(f.path));

/** The .env whose values this environment most likely runs with. */
export const envOf = ({ left }: Folder, env: string) => {
  const all = left.filter((l) => l.env);
  return [`.env.${env}`, ".env"].map((name) => all.find((l) => l.path === name)).find(Boolean) ?? all.find((l) => !l.path.includes("/"));
};

/** It as it's sent. The browser reads the files only now. */
export async function packed(folder: Folder): Promise<Blob> {
  try {
    return (await bundleOf(going(folder).files)).body;
  } catch (e) {
    throw e instanceof DOMException && /NotFound|NotReadable/.test(e.name) ? new Error("Something in the folder changed since you chose it. Choose it again.") : e;
  }
}
