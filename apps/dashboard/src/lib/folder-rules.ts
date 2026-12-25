import { envFile, SKIP } from "./bundle";

/**
 * What of a folder is deployed, as `roll up` decides it (`walk` in crates/roll-cli/src/apps.rs, the `ignore` crate's
 * rules): never `.git`, `node_modules` or a `.env`, and not what `.gitignore`, `.ignore`, `.dockerignore` and
 * `.rollignore` leave out, in any folder of it. A browser sees nothing above the folder, so a monorepo's own
 * `.gitignore` counts only when the monorepo is what's chosen.
 */

/** A file or a folder, read only when it's needed: a `node_modules` alone can hold 100,000 files. */
export type Node = { name: string; file?: () => Promise<File>; list?: () => Promise<Node[]> };
export type Kept = { path: string; file: File };
/** What stays, once for a whole folder. `why` is the ignore file that says so; none: it's never sent. */
export type Left = { path: string; folder: boolean; why?: string; /** A `.env`, which can be read here. */ env?: () => Promise<File> };

type Token = { any: "star" | "deep" | "one" } | { set: (c: string) => boolean } | { is: string };
export type Pattern = { from: string; not: boolean; folders: boolean; tokens: Token[]; /** Without a wildcard it's only compared. */ plain?: string };

const plain = (glob: string) => !/[*?[\\]/.test(glob);

/** `[a-z]` from its opening bracket; undefined when nothing closes it. */
function setAt(glob: string, at: number): { token: Token; end: number } | undefined {
  let i = at + 1;
  const not = glob[i] === "!" || glob[i] === "^";
  if (not) i++;
  const ranges: [string, string][] = [];
  for (let first = true; ; first = false) {
    let c = glob[i++];
    if (c === undefined) return undefined;
    if (c === "]" && !first) break;
    if (c === "\\") c = glob[i++] ?? "\\";
    if (glob[i] === "-" && glob[i + 1] !== undefined && glob[i + 1] !== "]") {
      ranges.push([c, glob[i + 1]]);
      i += 2;
    } else ranges.push([c, c]);
  }
  return { token: { set: (c) => c !== "/" && ranges.some(([a, b]) => c >= a && c <= b) !== not }, end: i };
}

function tokensOf(glob: string): Token[] {
  const out: Token[] = [];
  for (let i = 0; i < glob.length; ) {
    if ((i === 0 || glob[i - 1] === "/") && glob.startsWith("**/", i)) {
      out.push({ any: "deep" });
      i += 3;
    } else if (glob[i] === "*") {
      while (glob[i] === "*") i++;
      out.push({ any: "star" });
    } else if (glob[i] === "?") {
      out.push({ any: "one" });
      i++;
    } else {
      const set = glob[i] === "[" ? setAt(glob, i) : undefined;
      if (set) {
        out.push(set.token);
        i = set.end;
      } else {
        if (glob[i] === "\\" && i + 1 < glob.length) i++;
        out.push({ is: glob[i++] });
      }
    }
  }
  return out;
}

/** An ignore file's lines, in its order: the last one that matches decides. */
export function patternsOf(text: string, from: string): Pattern[] {
  return text
    .replace(/^\uFEFF/, "")
    .split(/\r?\n/)
    .flatMap((line) => {
      if (line.startsWith("#")) return [];
      let glob = line.replace(/(?<!\\)\s+$/, "");
      const not = glob.startsWith("!");
      if (not) glob = glob.slice(1);
      const rooted = glob.startsWith("/");
      if (rooted) glob = glob.slice(1);
      const folders = glob.endsWith("/");
      if (folders) glob = glob.slice(0, -1);
      if (!glob) return [];
      // Without a slash in it, a name counts in every folder below.
      if (!rooted && !glob.includes("/")) glob = "**/" + glob;
      // All that's in it, and not the folder itself.
      if (glob.endsWith("/**")) glob = glob.slice(0, -1);
      const name = glob.startsWith("**/") ? glob.slice(3) : glob;
      return [{ from, not, folders, tokens: tokensOf(glob), plain: plain(name) ? glob : undefined }];
    });
}

/** Whether `path` is one of the pattern's. Every place it can be in is followed at once, so no pattern takes long. */
export function matches({ tokens, plain }: Pattern, path: string): boolean {
  if (plain !== undefined) return plain.startsWith("**/") ? path === plain.slice(3) || path.endsWith(plain.slice(2)) : path === plain;
  const n = tokens.length;
  let at = new Set<number>();
  const reach = (into: Set<number>, i: number) => {
    into.add(i);
    const t = tokens[i];
    // Either of them can stand for nothing.
    if (t && "any" in t && t.any !== "one") reach(into, i + 1);
  };
  reach(at, 0);
  // `deep` stands for whole folders: what's after it starts right after a slash.
  for (const c of path) {
    const next = new Set<number>();
    for (const i of at) {
      const t = tokens[i];
      if (!t) continue;
      if ("is" in t) {
        if (t.is === c) reach(next, i + 1);
      } else if ("set" in t) {
        if (t.set(c)) reach(next, i + 1);
      } else if (t.any === "one") {
        if (c !== "/") reach(next, i + 1);
      } else if (t.any === "star") {
        if (c !== "/") reach(next, i);
      } else if (c === "/") reach(next, i);
      else next.add(i);
    }
    if (!next.size) return false;
    at = next;
  }
  return at.has(n);
}

/** One folder's ignore files, the ones that count more first. */
type Level = { at: string; kinds: Pattern[][] };
const KINDS = [[".dockerignore", ".rollignore"], [".ignore"], [".gitignore"]];

/** The line that decides about `path`: by kind first, then the nearest folder, then the last line. */
function ruleOf(levels: Level[], path: string, folder: boolean): Pattern | undefined {
  for (let kind = 0; kind <= KINDS.length; kind++)
    for (let l = levels.length - 1; l >= 0; l--) {
      const { at, kinds } = levels[l];
      const hit = kinds[kind].findLast((p) => (folder || !p.folders) && matches(p, path.slice(at.length)));
      if (hit) return hit;
    }
}

const textOf = async (nodes: Node[], name: string) => (await (await nodes.find((n) => n.name === name)?.file?.())?.text()) ?? "";

export async function sorted(root: Node[]): Promise<{ files: Kept[]; left: Left[] }> {
  const files: Kept[] = [];
  const left: Left[] = [];
  const walk = async (nodes: Node[], at: string, above: Level[]) => {
    const info = await nodes.find((n) => n.name === ".git")?.list?.().then((git) => git.find((n) => n.name === "info")?.list?.());
    const kinds = await Promise.all(KINDS.map(async (names) => (await Promise.all(names.map(async (name) => patternsOf(await textOf(nodes, name), name)))).flat()));
    const levels = [...above, { at, kinds: [...kinds, patternsOf(info ? await textOf(info, "exclude") : "", ".git/info/exclude")] }];
    for (const n of nodes) {
      const path = at + n.name;
      const folder = !!n.list;
      if (SKIP.has(n.name)) {
        left.push({ path, folder });
        continue;
      }
      if (envFile(n.name)) {
        left.push({ path, folder, env: n.file });
        continue;
      }
      const rule = ruleOf(levels, path, folder);
      if (rule && !rule.not) left.push({ path, folder, why: rule.from });
      else if (n.list) await walk(await n.list(), path + "/", levels);
      else files.push({ path, file: await n.file!() });
    }
  };
  await walk(root, "", []);
  return { files, left };
}

/** What a folder picker gives (every file, by its path) as a folder. */
export function pickedFolder(all: Iterable<File>): { name: string; nodes: Node[] } {
  type Dir = Map<string, Dir | File>;
  const top: Dir = new Map();
  for (const file of all) {
    const parts = file.webkitRelativePath.split("/");
    let dir = top;
    for (const p of parts.slice(0, -1)) {
      const there = dir.get(p);
      if (there instanceof Map) dir = there;
      else dir.set(p, (dir = new Map()));
    }
    dir.set(parts.at(-1)!, file);
  }
  const nodes = (dir: Dir): Node[] => [...dir].map(([name, x]) => (x instanceof Map ? { name, list: async () => nodes(x) } : { name, file: async () => x }));
  const [name, dir] = [...top][0] ?? ["", new Map()];
  return { name, nodes: dir instanceof Map ? nodes(dir) : [] };
}

/** What was dropped as a folder. The entries are taken at once: after the drop they're gone. */
export async function droppedFolder(items: DataTransferItemList): Promise<{ name: string; nodes: Node[] }> {
  const node = (e: FileSystemEntry): Node =>
    e.isFile
      ? { name: e.name, file: () => new Promise((ok, no) => (e as FileSystemFileEntry).file(ok, no)) }
      : {
          name: e.name,
          list: async () => {
            const reader = (e as FileSystemDirectoryEntry).createReader();
            const out: Node[] = [];
            // It reads in batches until one comes back empty.
            for (;;) {
              const batch = await new Promise<FileSystemEntry[]>((ok, no) => reader.readEntries(ok, no));
              if (!batch.length) return out;
              out.push(...batch.map(node));
            }
          },
        };
  const nodes = Array.from(items).flatMap((i) => i.webkitGetAsEntry?.() ?? []).map(node);
  const [one] = nodes;
  return nodes.length === 1 && one.list ? { name: one.name, nodes: await one.list() } : { name: "Files", nodes };
}

/** Whether a file is named as one that usually holds a key, a login or a database. Only its name is looked at. */
export function namedLikeSecret(path: string): boolean {
  const name = path.split("/").at(-1)!.toLowerCase();
  if (name.endsWith(".pub")) return false;
  return (
    /\.(pem|key|p12|pfx|jks|keystore|tfvars|tfstate|dump|sqlite3?|db)$/.test(name) ||
    /^id_(rsa|ecdsa|ed25519|dsa)/.test(name) ||
    [".npmrc", ".pypirc", ".netrc", ".dockercfg", ".git-credentials", ".pgpass", ".htpasswd", "secrets.yml", "secrets.yaml"].includes(name) ||
    /^(credentials|client_secret.*|service[-_]?account.*|.*-firebase-adminsdk-.*)\.json$/.test(name) ||
    /(^|[-_.])(dump|backup)([-_.].*)?\.(sql|sql\.gz|bak|gz|zip|tar)$/.test(name) ||
    /\.sql\.gz$/.test(name)
  );
}
