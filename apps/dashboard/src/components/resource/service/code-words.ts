/** What an editor needs to know of a function's files: their words, and what Tab and Enter do. No React. */

export type Word = { text: string; from: number; /** One of `globals.css`' classes for code. */ look?: string };

const KEYS = new Set(
  "abstract as async await break case catch class const continue debugger declare default delete do else enum export extends finally for from function get if implements import in infer instanceof interface is keyof let namespace new of override private protected public readonly return satisfies set static super switch this throw try type typeof var void while with yield".split(" "),
);
const FIXED = new Set(["true", "false", "null", "undefined", "NaN", "Infinity"]);
// A comment, a string or a template, a regular expression (only where a value can start), a number, a name.
const CODE = /(\/\/[^\n]*|\/\*[\s\S]*?(?:\*\/|$))|("(?:\\.|[^"\\\n])*"?|'(?:\\.|[^'\\\n])*'?|`(?:\\[\s\S]|[^`\\])*`?)|((?<=(?:^|[=(,:[!&|?{};>\n]|\breturn)\s*)\/(?![*/])(?:\\.|\[(?:\\.|[^\]\\\n])*\]|[^/\\\n[])+\/[a-z]*)|(\b(?:0[xob][\da-f_]+|\d[\d_]*(?:\.\d+)?(?:e[+-]?\d+)?)n?\b)|([A-Za-z_$][\w$]*)/gi;
const JSONS = /("(?:\\.|[^"\\\n])*"?)(?=(\s*:)?)|(-?\b\d[\d.]*(?:e[+-]?\d+)?\b)|\b(true|false|null)\b/gi;

/** Past this a file has no colours, so that typing in it stays quick. */
const COLOURED = 60_000;
const isJson = (path: string) => /\.json$/i.test(path);
const isCode = (path: string) => /\.[cm]?[jt]sx?$/i.test(path);

/** A file as words, each with its look. Every character is in one of them. */
export function wordsOf(text: string, path: string): Word[] {
  if (text.length > COLOURED || !(isJson(path) || isCode(path))) return text ? [{ text, from: 0 }] : [];
  const all: Word[] = [];
  let at = 0;
  const put = (to: number, look?: string) => {
    if (to > at) all.push({ text: text.slice(at, to), from: at, look });
    at = to;
  };
  for (const m of text.matchAll(isJson(path) ? JSONS : CODE)) {
    const look = isJson(path) ? (m[1] ? (m[2] ? "sh-property" : "sh-string") : m[3] ? "sh-number" : "sh-constant") : codeLook(m, text);
    if (!look) continue;
    put(m.index);
    put(m.index + (m[0].length || 1), look);
  }
  put(text.length);
  return all;
}
function codeLook(m: RegExpExecArray, text: string): string | undefined {
  const [all, note, string, pattern, number] = m;
  if (note) return "sh-comment";
  if (string) return "sh-string";
  if (pattern) return "sh-escape";
  if (number) return "sh-number";
  const before = text[m.index - 1];
  if (before !== "." && KEYS.has(all)) return "sh-keyword";
  if (FIXED.has(all)) return "sh-constant";
  if (/^\s*\(/.test(text.slice(m.index + all.length, m.index + all.length + 20))) return "sh-function";
  return /^[A-Z][a-z]/.test(all) ? "sh-type" : undefined;
}

export type Edit = { from: number; to: number; put: string; /** What's selected after it. */ select: [number, number] };
/** Tab: two spaces where the caret is, or each selected line further in. Shift takes them back out. */
export function shifted(text: string, a: number, b: number, back: boolean): Edit | null {
  if (a === b && !back) return { from: a, to: b, put: "  ", select: [a + 2, a + 2] };
  const from = text.lastIndexOf("\n", a - 1) + 1;
  // A selection that ends where a line begins doesn't have that line.
  const last = b > a && text[b - 1] === "\n" ? b - 1 : b;
  const end = text.indexOf("\n", last);
  const to = end < 0 ? text.length : end;
  const was = text.slice(from, to).split("\n");
  const now = was.map((l) => (back ? l.replace(/^( {1,2}|\t)/, "") : l && "  " + l));
  const put = now.join("\n");
  if (put === text.slice(from, to)) return null;
  const first = now[0].length - was[0].length;
  return { from, to, put, select: [Math.max(from, a + first), Math.max(from, b + put.length - (to - from))] };
}
/** Enter: the new line starts where this one did, and further in after an opening bracket. */
export function newLine(text: string, a: number, b: number): Edit {
  const line = text.slice(text.lastIndexOf("\n", a - 1) + 1, a);
  const inset = /^[ \t]*/.exec(line)![0];
  const opens = /[{[(]\s*$/.test(line);
  const closes = opens && /^\s*[}\])]/.test(text.slice(b, b + 20));
  const put = "\n" + inset + (opens ? "  " : "");
  const at = a + put.length;
  return { from: a, to: b, put: closes ? `${put}\n${inset}` : put, select: [at, at] };
}
