/** Unified diffs as rows: what the diff view renders in unified and split mode. */

export interface Line {
  kind: "hunk" | "add" | "del" | "ctx" | "note";
  text: string;
  old: number | null;
  new: number | null;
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
  const file = newText.split("\n");
  if (file.length && file[file.length - 1] === "") file.pop();
  const out: Line[] = [];
  // The next line on each side, before the first hunk the same on both.
  let nextOld = 1;
  let nextNew = 1;
  const fill = (upto: number) => {
    for (; nextNew < upto && nextNew <= file.length; nextNew++, nextOld++) out.push({ kind: "ctx", text: file[nextNew - 1], old: nextOld, new: nextNew });
  };
  for (const l of lines) {
    if (l.kind === "hunk") {
      const m = /@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(l.text);
      if (m) fill(Number(m[2]));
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

/** A file's rows as the diff shows them: expanded from its new text when read, whitespace hidden when asked. */
export function fileLines(patch: string, whole: string | null, quiet: boolean): Line[] {
  const parsed = whole !== null ? expandAll(parsePatch(patch), whole) : parsePatch(patch);
  return quiet ? hideWhitespace(parsed) : parsed;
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
  const x = a.split("\n");
  const y = b.split("\n");
  const n = x.length;
  const m = y.length;
  if (n * m > limit) return [...x.map((t, i): Line => ({ kind: "del", text: t, old: i + 1, new: null })), ...y.map((t, j): Line => ({ kind: "add", text: t, old: null, new: j + 1 }))];
  // lcs[i][j]: the common lines of x[i..] and y[j..].
  const lcs = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
  for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) lcs[i][j] = x[i] === y[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
  const out: Line[] = [];
  let i = 0;
  let j = 0;
  while (i < n || j < m) {
    if (i < n && j < m && x[i] === y[j]) out.push({ kind: "ctx", text: x[i], old: ++i, new: ++j });
    else if (i < n && (j === m || lcs[i + 1][j] >= lcs[i][j + 1])) out.push({ kind: "del", text: x[i], old: ++i, new: null });
    else out.push({ kind: "add", text: y[j], old: null, new: ++j });
  }
  return out;
}
