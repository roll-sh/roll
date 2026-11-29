/**
 * `.env` text read as roll reads it: `roll_secrets_ref::parse_dotenv` (crates/roll-secrets-ref),
 * rule for rule, so the secrets paste's preview, roll apps' paste and raw editor and the VS Code
 * extension read a file as the server and the CLI do (docs/secrets.md, "Quoting"). It imports
 * nothing: apps/vscode imports this file too.
 */

/**
 * One `KEY=value`. Lines are 1-based; `from` is where the value starts on `line` (at its opening
 * quote), `to` where it ends on `endLine` (after its closing quote).
 */
export type DotenvEntry = { line: number; endLine: number; key: string; value: string; comment: string; from: number; to: number };

/** A line that can't be read, and why (never its text: it may hold a value). */
export type DotenvBad = { line: number; error: string };

const KEY = /^[A-Za-z_][A-Za-z0-9_]{0,255}$/;
const ESCAPES: Record<string, string> = { "\\": "\\", '"': '"', $: "$", "`": "`", n: "\n", r: "\r", t: "\t" };

/**
 * A `.env` file's entries and bad lines, in the file's order:
 * - `KEY=value`, an optional `export `, `#` comments (an entry's is the line before) and blank lines;
 * - a value in single quotes is literal, line breaks included;
 * - in double quotes `\\`, `\"`, `\$` and `` \` `` are the character, `\r` a carriage return, `\n`
 *   and `\t` a line break and a tab (which files written before roll's quoting have), and a
 *   backslash before anything else stays, as in a shell; line breaks are as written;
 * - only a comment may follow a closing quote;
 * - any other value is trimmed and ends at ` #`.
 *
 * A quote nothing closes is its opening line's error; the lines after it are still read. A key
 * set twice is two entries.
 */
export function readDotenv(text: string): (DotenvEntry | DotenvBad)[] {
  // As Rust's `str::lines`: split at `\n`, a `\r` before it dropped, no last empty line.
  const lines = text.split("\n").map((l) => (l.endsWith("\r") ? l.slice(0, -1) : l));
  if (lines.at(-1) === "") lines.pop();
  const out: (DotenvEntry | DotenvBad)[] = [];
  let comment = "";
  let i = 0;
  while (i < lines.length) {
    const raw = lines[i];
    const line = ++i;
    // Only the start (a BOM too): a quoted value may end its first line with spaces.
    let t = raw.trimStart();
    if (!t.trimEnd()) {
      comment = "";
      continue;
    }
    if (t.startsWith("#")) {
      comment = t.slice(1).trim();
      continue;
    }
    if (t.startsWith("export ")) t = t.slice(7).trimStart();
    const eq = t.indexOf("=");
    const key = t.slice(0, Math.max(eq, 0)).trim();
    const rest = t.slice(eq + 1).trimStart();
    const from = raw.length - rest.length;
    let read: { value: string; endLine: number; to: number } | string;
    if (eq < 0) read = "expected KEY=value";
    else if (!KEY.test(key)) read = "a key is a letter or _ then letters, digits and _, at most 256 characters";
    else if (rest[0] === '"' || rest[0] === "'") {
      read = quoted(rest[0], rest.slice(1), lines, i);
      // On its first line the quote's end is counted from after the opening quote.
      if (typeof read !== "string" && read.endLine === line) read.to += from + 1;
    } else {
      const cut = rest.indexOf(" #");
      const value = (cut < 0 ? rest : rest.slice(0, cut)).trimEnd();
      read = { value, endLine: line, to: from + value.length };
    }
    if (typeof read === "string") out.push({ line, error: read });
    else {
      out.push({ line, endLine: read.endLine, key, value: read.value, comment, from, to: read.to });
      i = read.endLine;
    }
    comment = "";
  }
  return out;
}

/**
 * A quoted value, from just after its opening quote `q` (on the line before `lines[next]`) to its
 * closing one, over as many lines as it takes: the value, the 1-based line it closes on and where
 * on it the closing quote ends; or why it can't be read.
 */
function quoted(q: string, first: string, lines: string[], next: number): { value: string; endLine: number; to: number } | string {
  let value = "";
  let line = first;
  for (let n = next; ; n++) {
    for (let at = 0; at < line.length; at++) {
      const c = line[at];
      if (c === q) return /^\s*$|^\s+#/.test(line.slice(at + 1)) ? { value, endLine: n, to: at + 1 } : "only a comment may follow a quoted value";
      if (c !== "\\" || q === "'") value += c;
      else if (at + 1 === line.length) value += c;
      else value += ESCAPES[line[++at]] ?? `\\${line[at]}`;
    }
    if (n >= lines.length) return q === '"' ? "the double quote isn't closed" : "the single quote isn't closed";
    line = lines[n];
    value += "\n";
  }
}
