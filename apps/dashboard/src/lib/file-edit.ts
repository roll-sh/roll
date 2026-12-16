/**
 * Editing a file in the browser (GitHub's pencil): what can be edited, how its text goes back as it
 * came (line endings), and where a new file goes.
 */

/** Files past this are edited in a checkout, not a text box. */
export const EDIT_MAX_BYTES = 1_000_000;

/** How the file's text goes back: line endings, and a byte order mark it started with. */
export interface Ending {
  crlf: boolean;
  bom: boolean;
  /** It mixes `\r\n` and `\n`: a text box can't keep them, so it saves with `\n` (and says so). */
  mixed: boolean;
}

export type Editable = ({ text: string } & Ending) | { why: string };

/** A file's bytes as text to edit, or why they can't be: too big, binary, or not UTF-8. */
export function editable(bytes: Uint8Array): Editable {
  if (bytes.length > EDIT_MAX_BYTES) return { why: "It's too large to edit here (over 1 MB): edit it in a checkout." };
  if (bytes.subarray(0, 8000).includes(0)) return { why: "It's a binary file." };
  let text: string;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return { why: "It isn't UTF-8 text." };
  }
  // The decoder drops a byte order mark: it goes back as it came.
  const bom = bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf;
  // A text box reads every line break as `\n`: one written with `\r\n` throughout goes back so.
  const some = /\r\n/.test(text);
  const bare = /(^|[^\r])\n/.test(text);
  const crlf = some && !bare;
  return { text: some ? text.replace(/\r\n/g, "\n") : text, crlf, bom, mixed: some && bare };
}

/** The text to write: line endings and a byte order mark as the file had them. */
export const saved = (text: string, e: Pick<Ending, "crlf" | "bom">) => (e.bom ? "\ufeff" : "") + (e.crlf ? text.replace(/\r?\n/g, "\r\n") : text);

/** What Tab indents with: a tab where the file (or its kind: Makefiles, Go) uses tabs, else its own
 *  step of spaces (the smallest indent it has, two or four), else two. */
export function indentUnit(text: string, path: string): string {
  if (/(^|\/)(GNUm|M)akefile$|\.(go|mk)$/.test(path) || /^\t/m.test(text)) return "\t";
  let least = Infinity;
  for (const m of text.matchAll(/^( +)\S/gm)) least = Math.min(least, m[1].length);
  return least >= 4 && least !== Infinity ? "    " : "  ";
}

/**
 * Tab (and Shift+Tab) in the editor, as a replacement of `text` from `from` to `to` with `insert`
 * (made through the browser, so it can be undone) and the selection after. A caret indents where it
 * is; a selection over lines indents (or outdents) each line, never replacing it.
 */
export function tabEdit(text: string, start: number, end: number, unit: string, out: boolean): { from: number; to: number; insert: string; select: [number, number] } {
  if (!out && start === end) return { from: start, to: end, insert: unit, select: [start + unit.length, start + unit.length] };
  // The selection's first line (`lastIndexOf` at -1 would look at index 0).
  const from = start === 0 ? 0 : text.lastIndexOf("\n", start - 1) + 1;
  // A selection ending at a line's start leaves that line out.
  const last = end > start && text[end - 1] === "\n" ? end - 1 : end;
  const stop = text.indexOf("\n", last);
  const to = stop === -1 ? text.length : stop;
  const lines = text.slice(from, to).split("\n");
  // Outdenting spaces takes off as many as the unit is wide (a tab: four).
  const width = unit === "\t" ? 4 : unit.length;
  const changed = lines.map((l) => {
    if (!out) return l ? unit + l : l;
    if (l.startsWith("\t")) return l.slice(1);
    const spaces = /^ */.exec(l)![0].length;
    return l.slice(Math.min(spaces, width));
  });
  const insert = changed.join("\n");
  // The first line's shift moves the selection's start (never before its line); the end moves by
  // everything, never before the start: a caret stays a caret.
  const firstShift = changed[0].length - lines[0].length;
  const a = Math.max(from, start + firstShift);
  // The end moves with its own line: by what the lines before it changed, and by its line's own
  // shift, never back past that line's start.
  const lastStart = from + changed.slice(0, -1).reduce((n, l) => n + l.length + 1, 0);
  const lastOld = from + lines.slice(0, -1).reduce((n, l) => n + l.length + 1, 0);
  const lastShift = changed[changed.length - 1].length - lines[lines.length - 1].length;
  const b = start === end ? a : Math.max(a, lastStart + Math.max(0, end - lastOld + lastShift));
  return { from, to, insert, select: [a, b] };
}

/** A new file's path from its folder and the name typed (which may hold folders: `docs/a.md`), or why not. */
export function newFilePath(dir: string, name: string): { path: string } | { why: string } {
  const n = name.trim();
  if (!n) return { why: "Name the file." };
  const parts = n.split("/");
  if (n.endsWith("/") || parts.some((p) => !p || p === "." || p === "..")) return { why: "A name can't have empty, `.` or `..` parts, or end in `/`." };
  if (parts.includes(".git")) return { why: "Nothing goes in `.git`." };
  return { path: dir ? `${dir}/${n}` : n };
}

/** What a commit is called when its message is left empty (GitHub's); `from`: the file it renames. */
export function commitTitle(mode: "edit" | "new" | "delete" | "upload", paths: string[], from?: string): string {
  const name = (paths[0] ?? "").split("/").pop();
  if (mode === "upload") return paths.length === 1 ? `Add ${name}` : "Add files via upload";
  if (mode === "edit" && from && from !== paths[0]) return `Rename ${from.split("/").pop()} to ${name}`;
  return `${mode === "new" ? "Create" : mode === "delete" ? "Delete" : "Update"} ${name}`;
}

/** Uploads: one file and all of them at most (the API takes 32 MiB a file and 64 MiB a request, in base64). */
export const UPLOAD_FILE_MAX = 25 * 1024 * 1024;
export const UPLOAD_MAX = 40 * 1024 * 1024;

/** Bytes as base64 (`content_b64`), in slices so a big file doesn't overflow the call stack. */
export function toBase64(bytes: Uint8Array): string {
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
}

/** Why a set of uploads can't go (too big, a name a folder can't hold, or one a folder or link here
 *  has: a file can't take its place), or null. */
export function uploadProblem(files: { name: string; size: number }[], here: { name: string; kind: string }[] = []): string | null {
  const big = files.find((f) => f.size > UPLOAD_FILE_MAX);
  if (big) return `${big.name} is over 25 MB: add it from a checkout.`;
  if (files.reduce((n, f) => n + f.size, 0) > UPLOAD_MAX) return "Together they're over 40 MB: add them in parts, or from a checkout.";
  const bad = files.find((f) => f.name !== f.name.trim() || "why" in newFilePath("", f.name));
  if (bad) return `${bad.name} can't be a file's name here.`;
  const taken = files.find((f) => here.some((e) => e.name === f.name && e.kind !== "file"));
  return taken ? `There's a folder or link called ${taken.name} here: a file can't take its place.` : null;
}
