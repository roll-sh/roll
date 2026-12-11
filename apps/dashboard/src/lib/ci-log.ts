/**
 * A CI run's log as the dashboard shows it (docs/code/ci-runs.md, "Output is data"). What a job
 * printed is its author's text: it becomes plain text segments React renders as text, never markup.
 *
 * - SGR (`ESC [ … m`) is the one escape acted on, and only into a fixed set of classes (`ansi-…` in
 *   globals.css): 16 colours, bold, dim, italic, underline. 256-colour and true-colour codes land
 *   on the nearest of the 16.
 * - Every other escape (cursor moves, titles, the clipboard, OSC 8 links, DCS…) is dropped whole,
 *   C0 and C1 controls too; a carriage return starts the line over, as a terminal shows progress.
 * - Bidi controls become U+FFFD, so a line can't reorder what's around it.
 * - Links are made only from `http(s)://` text, and only the scheme the text says.
 *
 * No React, so it's unit-tested (`ci-log.test.ts`).
 */

/** One run of text with one style; `href` when it's a link (http or https only). */
export interface Seg {
  text: string;
  /** Space-separated `ansi-…` classes, or "". */
  cls: string;
  href?: string;
}

interface Style {
  fg: number | null;
  bg: number | null;
  bold: boolean;
  dim: boolean;
  italic: boolean;
  underline: boolean;
  inverse: boolean;
}

const plainStyle = (): Style => ({ fg: null, bg: null, bold: false, dim: false, italic: false, underline: false, inverse: false });

function classes(s: Style): string {
  const fg = s.inverse ? s.bg : s.fg;
  const bg = s.inverse ? (s.fg ?? 7) : s.bg;
  const out: string[] = [];
  if (fg !== null) out.push(`ansi-fg-${fg}`);
  if (bg !== null) out.push(`ansi-bg-${bg}`);
  if (s.bold) out.push("ansi-b");
  if (s.dim) out.push("ansi-d");
  if (s.italic) out.push("ansi-i");
  if (s.underline) out.push("ansi-u");
  return out.join(" ");
}

/** The 16 colours' rough RGB, to map 256-colour and true-colour codes onto them. */
const BASE: [number, number, number][] = [
  [0, 0, 0], [205, 49, 49], [13, 188, 121], [229, 229, 16], [36, 114, 200], [188, 63, 188], [17, 168, 205], [229, 229, 229],
  [102, 102, 102], [241, 76, 76], [35, 209, 139], [245, 245, 67], [59, 142, 234], [214, 112, 214], [41, 184, 219], [255, 255, 255],
];

function nearest(r: number, g: number, b: number): number {
  let best = 0;
  let dist = Infinity;
  for (let i = 0; i < BASE.length; i++) {
    const [x, y, z] = BASE[i];
    const d = (x - r) ** 2 + (y - g) ** 2 + (z - b) ** 2;
    if (d < dist) {
      dist = d;
      best = i;
    }
  }
  return best;
}

/** xterm's 256 colours onto the 16. */
function from256(n: number): number | null {
  if (!Number.isInteger(n) || n < 0 || n > 255) return null;
  if (n < 16) return n;
  if (n >= 232) {
    const v = 8 + (n - 232) * 10;
    return nearest(v, v, v);
  }
  const c = n - 16;
  const step = (k: number) => (k === 0 ? 0 : 55 + k * 40);
  return nearest(step(Math.floor(c / 36)), step(Math.floor(c / 6) % 6), step(c % 6));
}

/** Apply one SGR sequence's parameters (`1;31`, `38;5;196`, ``) to the style. */
function applySgr(s: Style, params: string) {
  const p = params === "" ? [0] : params.split(/[;:]/).map((x) => (x === "" ? 0 : Number(x)));
  for (let i = 0; i < p.length; i++) {
    const n = p[i];
    if (n === 0) Object.assign(s, plainStyle());
    else if (n === 1) s.bold = true;
    else if (n === 2) s.dim = true;
    else if (n === 3) s.italic = true;
    else if (n === 4) s.underline = true;
    else if (n === 7) s.inverse = true;
    else if (n === 22) s.bold = s.dim = false;
    else if (n === 23) s.italic = false;
    else if (n === 24) s.underline = false;
    else if (n === 27) s.inverse = false;
    else if (n >= 30 && n <= 37) s.fg = n - 30;
    else if (n === 39) s.fg = null;
    else if (n >= 40 && n <= 47) s.bg = n - 40;
    else if (n === 49) s.bg = null;
    else if (n >= 90 && n <= 97) s.fg = n - 90 + 8;
    else if (n >= 100 && n <= 107) s.bg = n - 100 + 8;
    else if (n === 38 || n === 48) {
      let c: number | null = null;
      if (p[i + 1] === 5) {
        c = from256(p[i + 2]);
        i += 2;
      } else if (p[i + 1] === 2) {
        const [r, g, b] = [p[i + 2], p[i + 3], p[i + 4]];
        if ([r, g, b].every((v) => Number.isInteger(v) && v >= 0 && v <= 255)) c = nearest(r, g, b);
        i += 4;
      } else break;
      if (n === 38) s.fg = c;
      else s.bg = c;
    }
    // Anything else (blink, conceal, fonts…) is ignored.
  }
}

const ESC = 0x1b;
const BEL = 0x07;
/** Bidi embedding, override and isolate controls, and the marks: a line can't reorder its neighbours. */
const BIDI = /[؜‎‏‪-‮⁦-⁩]/g;
const REPLACEMENT = "�";

/**
 * One line of a log (no `\n`) as styled segments of plain text. Escapes other than SGR, control
 * characters and bidi controls never reach the text.
 */
export function parseLine(line: string): Seg[] {
  let segs: Seg[] = [];
  const style = plainStyle();
  let cls = "";
  let buf = "";
  const flush = () => {
    if (!buf) return;
    const last = segs[segs.length - 1];
    if (last && last.cls === cls) last.text += buf;
    else segs.push({ text: buf, cls });
    buf = "";
  };
  const n = line.length;
  let i = 0;
  // Skip a string control (OSC, DCS, SOS, PM, APC) to its terminator: BEL, ST (ESC \) or C1 ST.
  const skipString = (from: number) => {
    let j = from;
    while (j < n) {
      const c = line.charCodeAt(j);
      if (c === BEL || c === 0x9c) return j + 1;
      if (c === ESC && line.charCodeAt(j + 1) === 0x5c) return j + 2;
      j++;
    }
    return n;
  };
  // A CSI's parameters, intermediates and final byte; SGR applies, the rest are dropped.
  const csi = (from: number) => {
    let j = from;
    while (j < n && line.charCodeAt(j) >= 0x30 && line.charCodeAt(j) <= 0x3f) j++;
    const params = line.slice(from, j);
    while (j < n && line.charCodeAt(j) >= 0x20 && line.charCodeAt(j) <= 0x2f) j++;
    if (j >= n) return n;
    const fin = line[j];
    if (fin === "m" && /^[0-9;:]*$/.test(params)) {
      flush();
      applySgr(style, params);
      cls = classes(style);
    }
    return j + 1;
  };
  while (i < n) {
    const c = line.charCodeAt(i);
    if (c === ESC) {
      const next = line[i + 1];
      if (next === "[") i = csi(i + 2);
      else if (next === "]" || next === "P" || next === "X" || next === "^" || next === "_") i = skipString(i + 2);
      else i += next === undefined ? 1 : 2;
      continue;
    }
    if (c === 0x9b) {
      i = csi(i + 1);
      continue;
    }
    if (c === 0x9d || c === 0x90 || c === 0x98 || c === 0x9e || c === 0x9f) {
      i = skipString(i + 1);
      continue;
    }
    if (c === 0x0d) {
      // A carriage return starts the line over (progress bars); a trailing one (CRLF) changes nothing.
      if (i + 1 < n) {
        buf = "";
        segs = [];
      }
      i++;
      continue;
    }
    if (c === 0x09) {
      buf += "\t";
      i++;
      continue;
    }
    if (c < 0x20 || c === 0x7f || (c >= 0x80 && c < 0xa0)) {
      // NUL, BEL and backspace go quietly; other controls show they were there.
      if (c !== 0 && c !== BEL && c !== 0x08) buf += REPLACEMENT;
      i++;
      continue;
    }
    buf += line[i];
    i++;
  }
  flush();
  return segs.flatMap((s) => linkify({ ...s, text: s.text.replace(BIDI, REPLACEMENT) }));
}

/** The text a line shows, without its styles. */
export function plainLine(line: string): string {
  // Most lines have nothing to strip.
  if (!/[\x00-\x08\x0b-\x1f\x7f-\x9f؜‎‏‪-‮⁦-⁩]/.test(line)) return line;
  return parseLine(line)
    .map((s) => s.text)
    .join("");
}

const URL_RE = /\bhttps?:\/\/[^\s<>"'` �]+/gi;

/** An http(s) URL the text spells, or null: nothing else becomes a link. */
export function safeHref(text: string): string | null {
  try {
    const u = new URL(text);
    return u.protocol === "http:" || u.protocol === "https:" ? u.href : null;
  } catch {
    return null;
  }
}

/** Trailing punctuation a sentence puts after a URL, and a closing bracket the URL didn't open. */
function trimUrl(u: string): string {
  for (;;) {
    const last = u[u.length - 1];
    if (/[.,;:!?'"]/.test(last)) u = u.slice(0, -1);
    else if (last === ")" && (u.match(/\(/g)?.length ?? 0) < (u.match(/\)/g)?.length ?? 0)) u = u.slice(0, -1);
    else if (last === "]" && (u.match(/\[/g)?.length ?? 0) < (u.match(/\]/g)?.length ?? 0)) u = u.slice(0, -1);
    else return u;
  }
}

function linkify(seg: Seg): Seg[] {
  if (!/https?:\/\//i.test(seg.text)) return [seg];
  const out: Seg[] = [];
  let at = 0;
  for (const m of seg.text.matchAll(URL_RE)) {
    const url = trimUrl(m[0]);
    const href = safeHref(url);
    if (!href) continue;
    const start = m.index!;
    if (start > at) out.push({ text: seg.text.slice(at, start), cls: seg.cls });
    out.push({ text: url, cls: seg.cls, href });
    at = start + url.length;
  }
  if (at < seg.text.length) out.push({ text: seg.text.slice(at), cls: seg.cls });
  return out;
}

/** A line longer than this shows its start and how much more there is (copy and download keep it whole). */
export const LINE_SHOW_MAX = 10_000;

// ── the whole log, by line ──

/**
 * A log's text with an index of where each line starts, so the view reads any line in O(1) and
 * holds only the lines on screen in the DOM. Appending scans only the new text.
 */
export class LogText {
  private text = "";
  /** Where each line starts in `text`; the first is 0. */
  private starts: number[] = [0];

  append(more: string) {
    if (!more) return;
    const from = this.text.length;
    this.text += more;
    let i = more.indexOf("\n");
    while (i !== -1) {
      this.starts.push(from + i + 1);
      i = more.indexOf("\n", i + 1);
    }
  }

  /** Lines so far; the text after the last newline counts as a line once it has a character. */
  get lines(): number {
    const n = this.starts.length;
    return this.starts[n - 1] === this.text.length ? n - 1 : n;
  }

  /** Line `i` (0-based), without its newline. */
  line(i: number): string {
    const start = this.starts[i];
    if (start === undefined) return "";
    const next = this.starts[i + 1];
    return this.text.slice(start, next === undefined ? this.text.length : next - 1);
  }

  /** Whether the last line still waits for its newline (it may grow). */
  get open(): boolean {
    return this.text.length > 0 && !this.text.endsWith("\n");
  }

  get length(): number {
    return this.text.length;
  }

  toString(): string {
    return this.text;
  }
}

// What a failing step prints (GitHub Actions' and Vercel's error marking): compilers, test runners,
// package managers, panics and tracebacks. A count of none ("0 failed", "errors: 0") isn't one.
const ERROR_LINE = /(^|[\s[(])(error(\[\w+\])?:|err!|fatal:|panicked at|traceback \(most recent call last\)|exception:|failed:|✗|✖|exited with code [1-9]|exit code [1-9]|error \w+\d+:)/i;
// Test runners' capitals only: "FAIL src/a.test.ts", "test result: FAILED", "--- FAIL:", never the word in prose.
const ERROR_CAPS = /(^|[\s[(])(FAIL|FAILED|BUILD FAILED)\b/;
const NONE = /\b0 (failed|errors?|failures?)\b|\b(failed|errors?|failures?):? 0\b/i;

/** The lines (0-based) that read as an error, in order; at most `limit`. */
export function errorLines(log: LogText, limit = 1000): number[] {
  const out: number[] = [];
  for (let i = 0, n = log.lines; i < n && out.length < limit; i++) {
    const t = plainLine(log.line(i));
    if ((ERROR_LINE.test(t) || ERROR_CAPS.test(t)) && !NONE.test(t)) out.push(i);
  }
  return out;
}

/** The lines (0-based) whose text holds `query`, case-insensitively, in order; at most `limit`. */
export function searchLines(log: LogText, query: string, limit = 10_000): number[] {
  const q = query.toLowerCase();
  if (!q) return [];
  const out: number[] = [];
  for (let i = 0, n = log.lines; i < n && out.length < limit; i++) {
    const raw = log.line(i);
    // A line whose raw text can't hold it can't show it either (stripping only removes characters).
    if (raw.length < q.length) continue;
    if (plainLine(raw).toLowerCase().includes(q)) out.push(i);
  }
  return out;
}

/** Split segments where `query` matches (case-insensitively), marking the matches. */
export function markMatches(segs: Seg[], query: string): (Seg & { mark?: boolean })[] {
  const q = query.toLowerCase();
  if (!q) return segs;
  const plain = segs.map((s) => s.text).join("");
  const lower = plain.toLowerCase();
  // A case change can alter a string's length (rare scripts): then don't mark rather than mismark.
  if (lower.length !== plain.length) return segs;
  const ranges: [number, number][] = [];
  for (let i = lower.indexOf(q); i !== -1; i = lower.indexOf(q, i + q.length)) ranges.push([i, i + q.length]);
  if (!ranges.length) return segs;
  const out: (Seg & { mark?: boolean })[] = [];
  let pos = 0;
  let r = 0;
  for (const s of segs) {
    const end = pos + s.text.length;
    let at = pos;
    while (at < end) {
      while (r < ranges.length && ranges[r][1] <= at) r++;
      const range = ranges[r];
      if (!range || range[0] >= end) {
        out.push({ ...s, text: s.text.slice(at - pos) });
        at = end;
      } else if (range[0] > at) {
        out.push({ ...s, text: s.text.slice(at - pos, range[0] - pos) });
        at = range[0];
      } else {
        const stop = Math.min(range[1], end);
        out.push({ ...s, text: s.text.slice(at - pos, stop - pos), mark: true });
        at = stop;
      }
    }
    pos = end;
  }
  return out;
}

/** roll's own line at the end of a log cut at its cap: shown as roll's, never the job's. */
export const CUT_MARKER = "[roll: the log was cut here";

/**
 * Whether line `i` is roll's cut marker: only on a log the API says was cut, and only its last
 * line that has text (a job can print the same words anywhere else; those stay its output).
 */
export function isCutMarker(log: LogText, i: number, cut: boolean): boolean {
  if (!cut) return false;
  let last = log.lines - 1;
  while (last >= 0 && log.line(last).trim() === "") last--;
  return i === last && log.line(i).startsWith(CUT_MARKER);
}

/** `#L12` (one line) or `#L12-L20` (a range), 1-based; null for anything else. */
export function parseLineHash(hash: string): { from: number; to: number } | null {
  const m = /^#L(\d+)(?:-L?(\d+))?$/.exec(hash);
  if (!m) return null;
  const a = Number(m[1]);
  const b = m[2] ? Number(m[2]) : a;
  if (a < 1 || b < 1) return null;
  return { from: Math.min(a, b), to: Math.max(a, b) };
}

/** The window of lines to render for a scroll position: those on screen plus `overscan` each side. */
export function visibleRange(scrollTop: number, height: number, lineHeight: number, lines: number, overscan = 30): { first: number; last: number } {
  const first = Math.max(0, Math.floor(scrollTop / lineHeight) - overscan);
  const last = Math.min(lines, Math.ceil((scrollTop + height) / lineHeight) + overscan);
  return { first, last: Math.max(first, last) };
}
