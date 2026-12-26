/** Unified diffs as rows: what the diff view renders in unified and split mode. */

export interface Line {
  kind: "hunk" | "add" | "del" | "ctx" | "note";
  text: string;
  old: number | null;
  new: number | null;
  /** A hunk row's place between the unchanged lines the diff leaves out (expanding them). */
  gap?: Gap;
}

/**
 * The unchanged lines hidden above a hunk row: `index` counts the gaps from the file's start (the
 * one after the last hunk is last; it has a row of its own once the file is read); `at` says which
 * ends it has; `hidden` is how many are still left out (null: the gap after the last hunk before
 * the file's read, which may hold none).
 */
export interface Gap {
  index: number;
  at: "start" | "between" | "end";
  hidden: number | null;
}

/** Each gap's lines shown, by its index: `top` from the change above it, `bottom` up from the one below. */
export type Reveal = Record<number, { top: number; bottom: number }>;

/** A file's text read to expand its diff, and how far: `all`, or gap by gap. */
export type Expansion = { text: string; reveal: Reveal | "all" };

/** Files with more rows than this start folded (unless they have threads). */
export const FOLD_ROWS = 400;

/** A patch's rows in the one column and in the two (`splitRows`), and whether the file may go on
 *  after the last hunk (`mayGoOn`: one more row, its gap, where the file can be read). */
export type PatchRows = { unified: number; split: number; more: boolean };

/** How many rows a patch makes, counted without parsing it (`parsePatch`: what's before the first
 *  hunk isn't a row). */
export function patchRows(patch: string): PatchRows {
  const first = patch.startsWith("@@") ? 0 : patch.indexOf("\n@@") + 1;
  if (!first && !patch.startsWith("@@")) return { unified: 0, split: 0, more: false };
  let [unified, split, dels, adds] = [0, 0, 0, 0];
  const pair = () => {
    split += Math.max(dels, adds);
    dels = adds = 0;
  };
  // `parsePatch` drops the empty lines at the end.
  let stop = patch.length;
  while (stop > first && (patch[stop - 1] === "\n" || (patch[stop - 1] === " " && patch[stop - 2] === "\n"))) stop--;
  for (let at = first, end; at < stop; at = end + 1) {
    end = patch.indexOf("\n", at);
    if (end < 0) end = stop;
    unified++;
    const c = patch[at];
    if (c === "-") {
      if (adds) pair();
      dels++;
    } else if (c === "+") adds++;
    else {
      pair();
      split++;
    }
  }
  pair();
  const last = patch.lastIndexOf("\n@@") + 1;
  return { unified, split, more: goesOn(patch.slice(last, last + 200)) && !patch.includes("\n\\", last) };
}

/** The new side's first line of a hunk (a hunk with no new lines names the line before it). */
function hunkNewStart(header: string): number | null {
  const m = /@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@/.exec(header);
  if (!m) return null;
  return Number(m[1]) + (m[2] === "0" ? 1 : 0);
}

function fileRows(text: string): string[] {
  const file = text.split("\n");
  if (file.length && file[file.length - 1] === "") file.pop();
  return file;
}

/**
 * Parse a unified diff into rows with old/new line numbers. File headers (`diff`, `index`, `---`,
 * `+++`) are dropped: everything before the first hunk, and from a `diff ` line on. Inside a hunk a
 * removed `-- x` or an added `++ y` is a line like any other.
 */
export function parsePatch(patch: string): Line[] {
  const out: Line[] = [];
  let o = 0;
  let n = 0;
  let inHunk = false;
  for (const raw of patch.split("\n")) {
    if (!raw.startsWith("@@") && (!inHunk || raw.startsWith("diff "))) {
      inHunk = false;
      continue;
    }
    if (raw.startsWith("@@")) {
      inHunk = true;
      const m = /@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw);
      if (m) {
        o = Number(m[1]);
        n = Number(m[2]);
      }
      out.push({ kind: "hunk", text: raw, old: null, new: null });
    } else if (raw.startsWith("+")) out.push({ kind: "add", text: raw.slice(1), old: null, new: n++ });
    else if (raw.startsWith("-")) out.push({ kind: "del", text: raw.slice(1), old: o++, new: null });
    else if (raw.startsWith("\\")) out.push({ kind: "note", text: raw, old: null, new: null });
    else if (raw.length || out.length) out.push({ kind: "ctx", text: raw.slice(1), old: o++, new: n++ });
  }
  while (out.length && out[out.length - 1].kind === "ctx" && out[out.length - 1].text === "") out.pop();
  return out;
}

/**
 * A file's whole diff from its hunks and its new text (GitHub's "Expand all"): every line between
 * hunks is unchanged, so it's read from the new file, numbered on both sides by the offset the
 * hunks before it leave. Hunk headers go; added, deleted and context lines stay as they were.
 */
export function expandAll(lines: Line[], newText: string): Line[] {
  const file = fileRows(newText);
  const out: Line[] = [];
  // The next line on each side, before the first hunk the same on both.
  let nextOld = 1;
  let nextNew = 1;
  const fill = (upto: number) => {
    for (; nextNew < upto && nextNew <= file.length; nextNew++, nextOld++) out.push({ kind: "ctx", text: file[nextNew - 1], old: nextOld, new: nextNew });
  };
  for (const l of lines) {
    if (l.kind === "hunk") {
      const start = hunkNewStart(l.text);
      if (start !== null) fill(start);
      continue;
    }
    out.push(l);
    if (l.old !== null) nextOld = l.old + 1;
    if (l.new !== null) nextNew = l.new + 1;
  }
  fill(file.length + 1);
  return out;
}

/**
 * Whitespace hidden (GitHub's "Hide whitespace", `git diff -w` within a hunk): in each run of
 * removed then added lines, the pairs that are the same once whitespace is gone read as unchanged
 * (the new line's text, both numbers); the rest stay removed and added. A run of more than 500 by
 * 500 lines is left as it is.
 */
export function hideWhitespace(lines: Line[]): Line[] {
  const out: Line[] = [];
  const bare = (t: string) => t.replace(/\s+/g, "");
  let i = 0;
  while (i < lines.length) {
    if (lines[i].kind !== "del" && lines[i].kind !== "add") {
      out.push(lines[i++]);
      continue;
    }
    const dels: Line[] = [];
    const adds: Line[] = [];
    while (i < lines.length && lines[i].kind === "del") dels.push(lines[i++]);
    while (i < lines.length && lines[i].kind === "add") adds.push(lines[i++]);
    const [n, m] = [dels.length, adds.length];
    if (!n || !m || n * m > 250_000) {
      out.push(...dels, ...adds);
      continue;
    }
    const x = dels.map((l) => bare(l.text));
    const y = adds.map((l) => bare(l.text));
    const lcs = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
    for (let a = n - 1; a >= 0; a--) for (let b = m - 1; b >= 0; b--) lcs[a][b] = x[a] === y[b] ? lcs[a + 1][b + 1] + 1 : Math.max(lcs[a + 1][b], lcs[a][b + 1]);
    let [a, b] = [0, 0];
    while (a < n || b < m) {
      if (a < n && b < m && x[a] === y[b]) {
        out.push({ kind: "ctx", text: adds[b].text, old: dels[a].old, new: adds[b].new });
        a++;
        b++;
      } else if (a < n && (b === m || lcs[a + 1][b] >= lcs[a][b + 1])) out.push(dels[a++]);
      else out.push(adds[b++]);
    }
  }
  return out;
}

/**
 * A diff expanded gap by gap (GitHub's 20 lines at a time): each hunk row gets its gap, how many
 * unchanged lines above it are left out, and the lines `reveal` asks for come from the new file,
 * numbered on both sides by the offset the hunks before them leave. A gap shown whole loses its row.
 * Without the file's text (not read yet) only the rows' gaps are marked; the gap after the last
 * hunk needs the text to be known at all.
 */
export function expandSome(lines: Line[], newText: string | null, reveal: Reveal = {}): Line[] {
  const file = newText === null ? null : fileRows(newText);
  const out: Line[] = [];
  let nextOld = 1;
  let nextNew = 1;
  let gap = 0;
  // The unchanged lines from `nextNew` up to `upto`, as far as they're shown, and the row in the
  // place of the rest (`header`, or one of its own after the last hunk).
  const fill = (upto: number, header: Line | null) => {
    const off = nextOld - nextNew;
    const last = file ? Math.min(upto - 1, file.length) : upto - 1;
    const total = Math.max(0, last - nextNew + 1);
    const r = (file && reveal[gap]) || { top: 0, bottom: 0 };
    const top = Math.min(r.top, total);
    const bottom = Math.min(r.bottom, total - top);
    const hidden = total - top - bottom;
    const row = (n: number): Line => ({ kind: "ctx", text: file![n - 1], old: n + off, new: n });
    for (let n = nextNew; n < nextNew + top; n++) out.push(row(n));
    const at = !header ? "end" : gap === 0 ? "start" : "between";
    if (header && (hidden > 0 || total === 0)) out.push({ ...header, gap: { index: gap, at, hidden } });
    else if (!header && hidden > 0) out.push({ kind: "hunk", text: "", old: null, new: null, gap: { index: gap, at, hidden } });
    for (let n = last - bottom + 1; n <= last; n++) out.push(row(n));
    gap++;
  };
  for (const l of lines) {
    const start = l.kind === "hunk" ? hunkNewStart(l.text) : null;
    if (start !== null) {
      fill(start, l);
      continue;
    }
    out.push(l);
    if (l.old !== null) nextOld = l.old + 1;
    if (l.new !== null) nextNew = l.new + 1;
  }
  if (file) fill(file.length + 1, null);
  else if (mayGoOn(lines)) out.push({ kind: "hunk", text: "", old: null, new: null, gap: { index: gap, at: "end", hidden: null } });
  return out;
}

/** Whether a changed file's diff may stop short of its end (so there may be lines after the last
 *  hunk): not an added or deleted file's, nor one whose patch reached a side's end (`\ No newline`). */
function mayGoOn(lines: Line[]): boolean {
  const last = lines.findLastIndex((l) => l.kind === "hunk");
  if (last < 0) return false;
  return goesOn(lines[last].text) && !lines.slice(last).some((l) => l.kind === "note");
}

/** Whether a last hunk's header leaves room for lines after it: not an added or deleted file's. */
function goesOn(header: string): boolean {
  const m = /@@ -(\d+)(?:,(\d+))? \+\d+(?:,(\d+))? @@/.exec(header);
  return !!m && m[1] !== "0" && m[3] !== "0";
}

/** A file's rows as the diff shows them: expanded from its new text when read, whitespace hidden when asked. */
export function fileLines(patch: string, exp: Expansion | null, quiet: boolean, expandable = false): Line[] {
  const parsed = parsePatch(patch);
  // Not expandable (no file to read: a preview, a submodule): its gaps aren't marked at all.
  const lines = !exp ? (expandable ? expandSome(parsed, null) : parsed) : exp.reveal === "all" ? expandAll(parsed, exp.text) : expandSome(parsed, exp.text, exp.reveal);
  return quiet ? hideWhitespace(lines) : lines;
}

/**
 * Line rows (`diffLines`'s) as a unified patch with `context` unchanged lines around each change,
 * and its counts: what a diff view takes, for a change that isn't stored yet (an edit's preview).
 */
export function toPatch(rows: Line[], context = 3): { patch: string; additions: number; deletions: number } {
  const changed = rows.map((r, i) => (r.kind === "ctx" ? -1 : i)).filter((i) => i >= 0);
  let patch = "";
  let i = 0;
  while (i < changed.length) {
    // A hunk: changes no more than twice the context apart, with the context around them.
    let j = i;
    while (j + 1 < changed.length && changed[j + 1] - changed[j] <= 2 * context) j++;
    const from = Math.max(0, changed[i] - context);
    const to = Math.min(rows.length, changed[j] + context + 1);
    const part = rows.slice(from, to);
    const olds = part.filter((r) => r.kind !== "add").length;
    const news = part.filter((r) => r.kind !== "del").length;
    // Where each side starts: the first row's number, or (none on a side) the line before it.
    const before = rows.slice(0, from);
    const oldStart = olds ? (part.find((r) => r.old !== null)?.old ?? 0) : before.filter((r) => r.kind !== "add").length;
    const newStart = news ? (part.find((r) => r.new !== null)?.new ?? 0) : before.filter((r) => r.kind !== "del").length;
    patch += `@@ -${oldStart},${olds} +${newStart},${news} @@\n`;
    for (const r of part) patch += `${r.kind === "add" ? "+" : r.kind === "del" ? "-" : " "}${r.text}\n`;
    i = j + 1;
  }
  return { patch, additions: rows.filter((r) => r.kind === "add").length, deletions: rows.filter((r) => r.kind === "del").length };
}

export type Side = Line | null;

/** Pair deletions with the additions that follow them, so a split view lines changes up. */
export function splitRows(lines: Line[]): [Side, Side][] {
  const rows: [Side, Side][] = [];
  let i = 0;
  while (i < lines.length) {
    const l = lines[i];
    if (l.kind === "del" || l.kind === "add") {
      const dels: Line[] = [];
      const adds: Line[] = [];
      while (i < lines.length && lines[i].kind === "del") dels.push(lines[i++]);
      while (i < lines.length && lines[i].kind === "add") adds.push(lines[i++]);
      for (let k = 0; k < Math.max(dels.length, adds.length); k++) rows.push([dels[k] ?? null, adds[k] ?? null]);
    } else {
      rows.push([l, l]);
      i++;
    }
  }
  return rows;
}

/**
 * Two texts' line diff as rows (`ctx`, `del`, `add`), by longest common subsequence: for values
 * (a secret's versions), not files. Past `limit` cells it's every old line removed, then every new
 * one added.
 */
export function diffLines(a: string, b: string, limit = 4_000_000): Line[] {
  const xs = a.split("\n");
  const ys = b.split("\n");
  // The lines both start and end with are unchanged: the comparison is only of what's between
  // (an edit of a long file is a few lines, not its length squared).
  let head = 0;
  while (head < xs.length && head < ys.length && xs[head] === ys[head]) head++;
  let tail = 0;
  while (tail < xs.length - head && tail < ys.length - head && xs[xs.length - 1 - tail] === ys[ys.length - 1 - tail]) tail++;
  const before = xs.slice(0, head).map((t, k): Line => ({ kind: "ctx", text: t, old: k + 1, new: k + 1 }));
  const after = xs.slice(xs.length - tail).map((t, k): Line => ({ kind: "ctx", text: t, old: xs.length - tail + k + 1, new: ys.length - tail + k + 1 }));
  const mid = diffMiddle(xs.slice(head, xs.length - tail), ys.slice(head, ys.length - tail), head, limit);
  return [...before, ...mid, ...after];
}

/** The longest-common-subsequence rows of two runs of lines, numbered from `at` (both sides). */
function diffMiddle(x: string[], y: string[], at: number, limit: number): Line[] {
  const n = x.length;
  const m = y.length;
  if (n * m > limit) return [...x.map((t, i): Line => ({ kind: "del", text: t, old: at + i + 1, new: null })), ...y.map((t, j): Line => ({ kind: "add", text: t, old: null, new: at + j + 1 }))];
  // lcs[i][j]: the common lines of x[i..] and y[j..].
  const lcs = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
  for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) lcs[i][j] = x[i] === y[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
  const out: Line[] = [];
  let i = 0;
  let j = 0;
  while (i < n || j < m) {
    if (i < n && j < m && x[i] === y[j]) out.push({ kind: "ctx", text: x[i], old: at + ++i, new: at + ++j });
    else if (i < n && (j === m || lcs[i + 1][j] >= lcs[i][j + 1])) out.push({ kind: "del", text: x[i], old: at + ++i, new: null });
    else out.push({ kind: "add", text: y[j], old: null, new: at + ++j });
  }
  return out;
}
