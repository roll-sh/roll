/**
 * Editing a file in the browser (GitHub's pencil): what can be edited, how its text goes back as it
 * came (line endings), and where a new file goes.
 */

/** Files past this are edited in a checkout, not a text box. */
export const EDIT_MAX_BYTES = 1_000_000;

export type Editable = { text: string; crlf: boolean } | { why: string };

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
  // A text box reads every line break as `\n`: one written with `\r\n` throughout goes back so.
  const crlf = /\r\n/.test(text) && !/(^|[^\r])\n/.test(text);
  return { text: crlf ? text.replace(/\r\n/g, "\n") : text, crlf };
}

/** The text to write: line endings as the file had them. */
export const saved = (text: string, crlf: boolean) => (crlf ? text.replace(/\r?\n/g, "\r\n") : text);

/** A new file's path from its folder and the name typed (which may hold folders: `docs/a.md`), or why not. */
export function newFilePath(dir: string, name: string): { path: string } | { why: string } {
  const n = name.trim();
  if (!n) return { why: "Name the file." };
  const parts = n.split("/");
  if (n.endsWith("/") || parts.some((p) => !p || p === "." || p === "..")) return { why: "A name can't have empty, `.` or `..` parts, or end in `/`." };
  if (parts.includes(".git")) return { why: "Nothing goes in `.git`." };
  return { path: dir ? `${dir}/${n}` : n };
}

export const commitTitle = (path: string, created: boolean) => `${created ? "Create" : "Update"} ${path.split("/").pop()}`;
