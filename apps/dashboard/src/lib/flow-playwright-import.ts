/**
 * A `@playwright/test` spec read into flows (docs/previews.md, "Made from a Playwright test"): the
 * inverse of `flow-playwright.ts`'s export. Each `test(...)` is one flow: its first `page.goto` is
 * the flow's page, then each statement it can say in roll's steps is one, in order. A spec the
 * export wrote reads back to the same steps.
 *
 * Nothing is guessed: a selector is kept only when it's in the recorder's grammar (roll's
 * `recording::selector_ok`), a value only when it's a string or `process.env.X`, and every
 * statement that isn't one of the forms below is listed as not imported, with why. A typed value is
 * never a step's: it's a given value to fill in (the literal the test typed, or `$X`, the
 * preview's variable, for `process.env.X`). Pure: no React, no fetch, no `eval`.
 */
import type { FlowStep } from "./previews-api";

/** roll's bounds on a flow (`flows.rs`). */
export const MAX_FLOW_STEPS = 30;
export const MAX_FLOW_CHECKPOINTS = 5;
const MAX_WAIT = 5000;
const MAX_SCROLL = 100_000;
const MAX_TEXT = 100;
const FLOW_KEYS = ["Enter", "Escape", "Tab"];

/** A typed step's value to give, by its step's number (1 on): what the test typed, or the variable
 *  it read (`process.env.X`), which the preview's environment can give as `$X`, and the literal
 *  the test falls back to without it (`?? "…"`, `|| "…"`), offered in its place. */
export interface ImportGiven {
  step: number;
  selector: string;
  variable: string | null;
  value: string | null;
  fallback: string | null;
}

/** A statement of the test that isn't a step, and why. */
export interface NotImported {
  line: number;
  source: string;
  why: string;
}

export interface ImportedFlow {
  /** The test's title, and a flow name made of it (`a-z 0-9 -`, 40 at most). */
  title: string;
  name: string;
  page: string;
  /** Its steps, every typed value `null` (the values are `given`). */
  steps: FlowStep[];
  given: ImportGiven[];
  skipped: NotImported[];
  /** What roll did to make it a flow (a checkpoint added at its end, steps past 30 cut). */
  said: string[];
}

/** A selector in the recorder's grammar (`recording::selector_ok`): `#id`, `[data-testid="…"]`,
 *  `[data-test="…"]`, `tag[name="…"]`, `tag`, `tag:nth-of-type(n)`, joined by ` > `, 8 at most. */
export function selectorOk(sel: string): boolean {
  const ident = (s: string) => s.length > 0 && s.length <= 80 && /^[A-Za-z][A-Za-z0-9_-]*$/.test(s);
  const quoted = (s: string) => /^"[ !#-[\]-~]{1,80}"$/.test(s);
  const tag = (s: string) => s.length > 0 && s.length <= 40 && /^[a-z][a-z0-9-]*$/.test(s);
  const step = (p: string) => {
    if (p.startsWith("#")) return ident(p.slice(1));
    for (const a of ["[data-testid=", "[data-test="]) if (p.startsWith(a)) return p.endsWith("]") && quoted(p.slice(a.length, -1));
    const named = p.indexOf("[name=");
    if (named >= 0) return tag(p.slice(0, named)) && p.endsWith("]") && quoted(p.slice(named + 6, -1));
    const nth = p.indexOf(":nth-of-type(");
    if (nth >= 0) {
      const d = p.slice(nth + 13);
      if (!d.endsWith(")") || !/^[1-9][0-9]*$/.test(d.slice(0, -1))) return false;
      const n = Number(d.slice(0, -1));
      return tag(p.slice(0, nth)) && n >= 1 && n <= 10_000;
    }
    return tag(p);
  };
  const steps = sel.split(" > ");
  return sel.length > 0 && sel.length <= 200 && steps.length <= 8 && steps.every(step);
}

/** A page path roll replays (`flows::page_ok`): from `/`, no query, 200 characters at most. */
export function pageOk(p: string): boolean {
  return p.startsWith("/") && !p.startsWith("//") && p.length <= 200 && /^[\x21-\x7e]*$/.test(p) && !/[\\#"'<>`?]/.test(p);
}

/** A flow name from a test's title. */
export function flowName(title: string): string {
  return title.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 40).replace(/-+$/, "") || "imported";
}

// ── reading the source ──

type Token = { kind: "word" | "num" | "str" | "tpl" | "punct"; text: string; line: number; at: number; end: number; value?: string; parts?: string[] };

const PUNCT3 = ["===", "!==", "...", "**=", "??=", "||=", "&&=", ">>>"];
const PUNCT2 = ["=>", "==", "!=", "<=", ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=", "*=", "/=", "**"];

/** A string literal's value (the escapes JavaScript has); null where it isn't one. */
function unquote(body: string): string | null {
  let out = "";
  for (let i = 0; i < body.length; i++) {
    const c = body[i];
    if (c !== "\\") {
      out += c;
      continue;
    }
    const n = body[++i];
    if (n === undefined) return null;
    const simple: Record<string, string> = { n: "\n", t: "\t", r: "\r", b: "\b", f: "\f", v: "\v", "0": "\0" };
    if (n in simple && !(n === "0" && /[0-9]/.test(body[i + 1] ?? ""))) out += simple[n];
    else if (n === "x") {
      const h = body.slice(i + 1, i + 3);
      if (!/^[0-9a-fA-F]{2}$/.test(h)) return null;
      out += String.fromCharCode(parseInt(h, 16));
      i += 2;
    } else if (n === "u") {
      const m = body.slice(i + 1).match(/^(?:\{([0-9a-fA-F]{1,6})\}|([0-9a-fA-F]{4}))/);
      if (!m) return null;
      const cp = parseInt(m[1] ?? m[2], 16);
      if (cp > 0x10ffff) return null;
      out += String.fromCodePoint(cp);
      i += m[0].length;
    } else if (n === "\r") {
      if (body[i + 1] === "\n") i++;
    } else if (n !== "\n" && n !== " " && n !== " ") out += n;
  }
  return out;
}

/** The source as tokens, comments left out. A regular expression literal is one `punct` token
 *  (`/…/`): never matched as anything roll replays. */
function tokens(src: string): Token[] {
  const out: Token[] = [];
  let i = 0;
  let line = 1;
  const regexMayStart = () => {
    const prev = out[out.length - 1];
    if (!prev) return true;
    if (prev.kind === "punct") return !/^[)\]}]$/.test(prev.text);
    return prev.kind === "word" && ["return", "typeof", "case", "in", "of", "new", "delete", "void", "throw", "await", "yield"].includes(prev.text);
  };
  while (i < src.length) {
    const c = src[i];
    if (c === "\n") {
      line++;
      i++;
      continue;
    }
    if (/\s/.test(c)) {
      i++;
      continue;
    }
    const start = i;
    const startLine = line;
    if (src.startsWith("//", i)) {
      while (i < src.length && src[i] !== "\n") i++;
      continue;
    }
    if (src.startsWith("/*", i)) {
      const end = src.indexOf("*/", i + 2);
      const stop = end < 0 ? src.length : end + 2;
      for (; i < stop; i++) if (src[i] === "\n") line++;
      continue;
    }
    if (c === '"' || c === "'") {
      i++;
      while (i < src.length && src[i] !== c && src[i] !== "\n") i += src[i] === "\\" ? 2 : 1;
      const raw = src.slice(start + 1, Math.min(i, src.length));
      i++;
      const value = unquote(raw);
      out.push({ kind: value === null ? "punct" : "str", text: value === null ? "?" : "$", value: value ?? undefined, line: startLine, at: start, end: i });
      continue;
    }
    if (c === "`") {
      // A template: its literal parts, and whether it has substitutions (each read to its `}`).
      const parts: string[] = [];
      let part = "";
      let ok = true;
      i++;
      while (i < src.length && src[i] !== "`") {
        if (src[i] === "\\") {
          part += src.slice(i, i + 2);
          i += 2;
          continue;
        }
        if (src.startsWith("${", i)) {
          parts.push(part);
          part = "";
          let depth = 1;
          i += 2;
          const expr = i;
          while (i < src.length && depth > 0) {
            if (src[i] === "{") depth++;
            else if (src[i] === "}") depth--;
            else if (src[i] === "\n") line++;
            i++;
          }
          parts.push(`\${${src.slice(expr, i - 1).trim()}}`);
          continue;
        }
        if (src[i] === "\n") line++;
        part += src[i++];
      }
      i++;
      parts.push(part);
      const literal = parts.map((p, k) => (k % 2 === 0 ? unquote(p) : p));
      if (literal.some((p) => p === null)) ok = false;
      if (ok && parts.length === 1) out.push({ kind: "str", text: "$", value: literal[0] as string, line: startLine, at: start, end: i });
      else out.push({ kind: "tpl", text: "`", parts: ok ? (literal as string[]) : undefined, line: startLine, at: start, end: i });
      continue;
    }
    if (/[A-Za-z_$]/.test(c)) {
      while (i < src.length && /[A-Za-z0-9_$]/.test(src[i])) i++;
      out.push({ kind: "word", text: src.slice(start, i), line: startLine, at: start, end: i });
      continue;
    }
    if (/[0-9]/.test(c) || (c === "." && /[0-9]/.test(src[i + 1] ?? ""))) {
      while (i < src.length && /[0-9a-zA-Z_.]/.test(src[i])) i++;
      out.push({ kind: "num", text: src.slice(start, i).replace(/_/g, ""), line: startLine, at: start, end: i });
      continue;
    }
    if (c === "/" && regexMayStart()) {
      i++;
      let cls = false;
      while (i < src.length && src[i] !== "\n" && (cls || src[i] !== "/")) {
        if (src[i] === "\\") i++;
        else if (src[i] === "[") cls = true;
        else if (src[i] === "]") cls = false;
        i++;
      }
      i++;
      while (i < src.length && /[a-z]/.test(src[i])) i++;
      out.push({ kind: "punct", text: "/re/", line: startLine, at: start, end: i });
      continue;
    }
    const p = PUNCT3.find((x) => src.startsWith(x, i)) ?? PUNCT2.find((x) => src.startsWith(x, i)) ?? c;
    i += p.length;
    out.push({ kind: "punct", text: p, line: startLine, at: start, end: i });
  }
  return out;
}

/** The index of the token closing the bracket opened at `open`, or the end. */
function closing(t: Token[], open: number): number {
  let depth = 0;
  for (let i = open; i < t.length; i++) {
    if (t[i].kind !== "punct") continue;
    if ("([{".includes(t[i].text)) depth++;
    else if (")]}".includes(t[i].text) && --depth === 0) return i;
  }
  return t.length - 1;
}

/** Where a statement ends without its `;`: the next token starts a line, and neither side goes on
 *  (an operator, a dot, an open bracket or a comma). */
function endsHere(prev: Token, next: Token): boolean {
  if (next.line === prev.line) return false;
  const goesOn = (t: Token) => t.kind === "punct" && /^(?:[.([{,=+\-*/%&|^!?:<>~]|=>|==|!=|===|!==|<=|>=|&&|\|\||\?\?|\?\.|\*\*)$/.test(t.text);
  return !goesOn(prev) && !(next.kind === "punct" && /^(?:\.|\?\.|[)\]}]|,|\?|:|&&|\|\||\?\?|[+*/%]|===?|!==?)$/.test(next.text));
}

/** The statements of a block's tokens (`from` to `to`, exclusive), each its tokens. */
function statements(t: Token[], from: number, to: number): Token[][] {
  const out: Token[][] = [];
  let cur: Token[] = [];
  for (let i = from; i < to; i++) {
    const tok = t[i];
    if (tok.kind === "punct" && "([{".includes(tok.text)) {
      const end = Math.min(closing(t, i), to - 1);
      cur.push(...t.slice(i, end + 1));
      i = end;
    } else if (tok.kind === "punct" && tok.text === ";") {
      if (cur.length) out.push(cur);
      cur = [];
      continue;
    } else cur.push(tok);
    const next = t[i + 1];
    if (next && i + 1 < to && cur.length && endsHere(t[i], next)) {
      out.push(cur);
      cur = [];
    }
  }
  if (cur.length) out.push(cur);
  return out;
}

/** A statement in a form to match: strings as `$0`, `$1`… (their values in `strs`), templates as
 *  `` `0 ``…, no whitespace but between two words. */
function canon(st: Token[]): { text: string; strs: string[]; tpls: (string[] | undefined)[] } {
  const strs: string[] = [];
  const tpls: (string[] | undefined)[] = [];
  let text = "";
  let prev: Token | null = null;
  for (const t of st) {
    let piece = t.text;
    if (t.kind === "str") piece = `$${strs.push(t.value ?? "") - 1}`;
    else if (t.kind === "tpl") piece = `\`${tpls.push(t.parts) - 1}`;
    if (prev && /^[\w$]/.test(piece) && /[\w$]$/.test(text) && prev.kind !== "str" && prev.kind !== "tpl") text += " ";
    text += piece;
    prev = t;
  }
  return { text: text.replace(/^await /, ""), strs, tpls };
}

// ── what a statement is ──

type Given = { variable: string | null; value: string | null; fallback: string | null };
type Read = { step: FlowStep; given?: Given; said?: string } | { why: string } | { page: string; said?: string };

const LOC = String.raw`page\.(?:locator\(\$(\d+)\)|getByTestId\(\$(\d+)\))(?:\.first\(\)|\.nth\(0\))?`;
const VISIBLE = String.raw`\.filter\(\{visible:true\}\)`;
const OPTS = String.raw`(?:\{[^()]*\})?`;
const GRAMMAR = 'a selector roll replays: #id, [data-testid="…"] (getByTestId), [data-test="…"], tag[name="…"] or a path of tag:nth-of-type(n)';

/** A locator's selector from a match's groups (`locator(S)` or `getByTestId(T)`), or why not. */
function selectorOf(c: ReturnType<typeof canon>, locator?: string, testId?: string): { sel: string } | { why: string } {
  // `locator(S)` (or page's own call's selector) or `getByTestId(T)`.
  const sel = locator !== undefined ? c.strs[Number(locator)] : `[data-testid="${c.strs[Number(testId)]}"]`;
  return selectorOk(sel) ? { sel } : { why: `its selector ${JSON.stringify(sel)} isn't ${GRAMMAR}` };
}

/** A typed value: a string, or `process.env.X` (with `?? "…"`, `|| "…"` or `!`; the literal kept
 *  as its fallback). */
function valueOf(c: ReturnType<typeof canon>, v: string): Given | null {
  const lit = v.match(/^\$(\d+)$/);
  if (lit) return { variable: null, value: c.strs[Number(lit[1])], fallback: null };
  const env = v.match(/^process\.env(?:\.([A-Za-z_]\w*)|\[\$(\d+)\])(?:!|(?:\?\?|\|\|)\$(\d+))?$/);
  if (!env) return null;
  const name = env[1] ?? c.strs[Number(env[2])];
  const or = env[3] !== undefined ? c.strs[Number(env[3])] : null;
  return /^[A-Z_][A-Z0-9_]{0,63}$/.test(name) ? { variable: name, value: null, fallback: or || null } : null;
}

/** A URL a test goes to or checks, as a page path: a path, or a full URL's (its query dropped,
 *  said), from a string, `new URL("…", BASE_URL)` or `` `${BASE_URL}/…` ``. */
function pathOf(c: ReturnType<typeof canon>, arg: string): { path: string; query?: string } | null {
  let raw: string | null = null;
  let m = arg.match(/^\$(\d+)$/);
  if (m) raw = c.strs[Number(m[1])];
  m = arg.match(/^new URL\(\$(\d+),\w+\)(?:\.href|\.toString\(\))?$/);
  if (m) raw = c.strs[Number(m[1])];
  m = arg.match(/^\w+\+\$(\d+)$/);
  if (m && /^BASE_?URL$|^baseU[Rr][Ll]$/.test(arg.split("+")[0])) raw = c.strs[Number(m[1])];
  m = arg.match(/^`(\d+)$/);
  const parts = m ? c.tpls[Number(m[1])] : undefined;
  if (parts && parts.length === 3 && parts[0] === "" && /^\$\{\s*(?:process\.env\.)?(?:BASE_?URL|baseU[Rr][Ll])\s*\}$/.test(parts[1])) raw = parts[2];
  if (raw === null) return null;
  let path = raw;
  if (/^https?:\/\//i.test(raw)) {
    try {
      const u = new URL(raw);
      path = u.pathname + u.search;
    } catch {
      return null;
    }
  }
  const q = path.indexOf("?");
  const query = q >= 0 ? path.slice(q) : undefined;
  if (q >= 0) path = path.slice(0, q);
  if (path === "") path = "/";
  return pageOk(path) ? { path, query } : null;
}

function textOk(t: string): boolean {
  return t.trim().length > 0 && [...t].length <= MAX_TEXT && !/[\x00-\x1f\x7f-\x9f]/.test(t);
}

/** One statement of a test, as roll reads it. `last`: the element the step before acted on. */
function read(st: Token[], last: string | null, started: boolean): Read {
  const c = canon(st);
  const s = c.text;
  let m: RegExpMatchArray | null;
  const loc = (re: string) => s.match(new RegExp(`^${re}$`));

  if ((m = s.match(/^page\.goto\((.*?)(?:,\{[^()]*\})?\)$/))) {
    if (started) return { why: "a flow starts on one page and goes on by its steps: a goto after its first isn't one" };
    const p = pathOf(c, m[1]);
    if (!p) return { why: "its URL isn't a page path roll can read (a string, new URL(\"…\", BASE_URL) or `${BASE_URL}/…`)" };
    return { page: p.path, said: p.query ? `its page's query ${p.query} isn't kept: a flow's page is a path` : undefined };
  }
  // A locator's action, `page.locator(S)….click()`, `fill(V)` or `press(K)`, or page's own
  // `page.click(S)`, `fill(S, V)` or `press(S, K)`.
  let act: { of: { sel: string } | { why: string }; verb: string; args: string } | null = null;
  if ((m = loc(`${LOC}\\.(\\w+)\\(([^()]*)\\)`))) act = { of: selectorOf(c, m[1], m[2]), verb: m[3], args: m[4] };
  else if ((m = s.match(/^page\.(click|fill|press|selectOption|check|uncheck|hover|dblclick|type|tap)\(\$(\d+)(?:,(.*))?\)$/))) act = { of: selectorOf(c, m[2]), verb: m[1], args: m[3] ?? "" };
  if (act) {
    const { of, verb, args } = act;
    if (verb === "selectOption") return { why: "a flow has no step that chooses an option" };
    if (!["click", "fill", "press"].includes(verb)) return { why: `${verb}: a flow's steps are clicks, typing (fill), a key (press), a scroll and a wait` };
    if ("why" in of) return of;
    if (verb === "click") return args === "" ? { step: { click: of.sel } } : { why: "a click with options roll doesn't replay" };
    if (verb === "fill") {
      const v = valueOf(c, args);
      return v ? { step: { type: [of.sel, null] }, given: v } : { why: "its value isn't a string or process.env.X" };
    }
    const k = args.match(/^\$(\d+)$/);
    const key = k ? c.strs[Number(k[1])] : null;
    return key !== null && FLOW_KEYS.includes(key) ? { step: { press: [of.sel, key as "Enter"] } } : { why: "roll presses Enter, Escape or Tab on an element" };
  }
  if ((m = s.match(/^page\.keyboard\.press\(\$(\d+)\)$/))) {
    const key = c.strs[Number(m[1])];
    if (!FLOW_KEYS.includes(key)) return { why: "roll presses Enter, Escape or Tab on an element" };
    return last ? { step: { press: [last, key as "Enter"] }, said: `${key} pressed on ${last}, the element the step before it acted on` } : { why: "roll presses a key on an element, and no step before it named one" };
  }
  if ((m = s.match(/^page\.waitForTimeout\((\d+)\)$/))) {
    const ms = Number(m[1]);
    return ms <= MAX_WAIT ? { step: { wait: ms } } : { why: "a wait is 5 s at most" };
  }
  if ((m = s.match(/^page\.evaluate\(\((\w+)\)=>(?:window\.)?scrollTo\(0,\1\),(\d+)\)$/)) || (m = s.match(/^page\.evaluate\(\(\)=>(?:window\.)?scrollTo\(()0,(\d+)\)\)$/))) {
    const y = Number(m[2]);
    return y <= MAX_SCROLL ? { step: { scroll: y } } : { why: "a scroll goes to 100000 px at most" };
  }
  // Checks.
  if (/^expect\(page\)\.toHaveScreenshot\(.*\)$/.test(s)) return { step: "shot" };
  if ((m = loc(`expect\\(${LOC}\\)\\.toHaveScreenshot\\(.*\\)`))) return { step: "shot", said: "a picture of the whole page: a flow's checkpoint is the page's" };
  if ((m = s.match(/^expect\(page\)\.toHaveURL\((.*?)(?:,\{[^()]*\})?\)$/)) || (m = s.match(/^expect\.poll\(\(\)=>new URL\(page\.url\(\)\)\.pathname\)\.toBe\((.*)\)$/))) {
    const p = pathOf(c, m[1]);
    if (!p) return { why: "roll checks one page path (a string), not a pattern" };
    if (p.query) return { why: "roll checks the URL's path, never its query" };
    return { step: { path: p.path } };
  }
  if ((m = loc(`expect\\(${LOC}(${VISIBLE})?(?:\\.first\\(\\))?\\)\\.(not\\.)?(toBeVisible|toBeHidden)\\(${OPTS}\\)`))) {
    const of = selectorOf(c, m[1], m[2]);
    if ("why" in of) return of;
    const shown = (m[5] === "toBeVisible") !== (m[4] !== undefined);
    return { step: shown ? { present: of.sel } : { absent: of.sel } };
  }
  if ((m = loc(`expect\\(${LOC}(${VISIBLE})?\\)\\.toHaveCount\\(0(?:,${OPTS})?\\)`))) {
    const of = selectorOf(c, m[1], m[2]);
    return "why" in of ? of : { step: { absent: of.sel } };
  }
  if ((m = s.match(/^expect\(page\.getByText\(\$(\d+)(?:,\{[^()]*\})?\)(?:\.first\(\))?\)\.toBeVisible\(\{?[^()]*\}?\)$/))) {
    const t = c.strs[Number(m[1])];
    return textOk(t) ? { step: { text: t } } : { why: "roll looks for 1 to 100 characters of words on one line" };
  }
  if ((m = loc(`expect\\(${LOC}\\)\\.(?:toContainText|toHaveText)\\(\\$(\\d+)(?:,${OPTS})?\\)`))) {
    const t = c.strs[Number(m[3])];
    if (!textOk(t)) return { why: "roll looks for 1 to 100 characters of words on one line" };
    const sel = m[1] !== undefined ? c.strs[Number(m[1])] : null;
    return { step: { text: t }, said: sel === "body" || sel === "html" ? undefined : `"${t}" looked for on the whole page, not only in its element` };
  }
  if (/^(?:const|let|var) /.test(s)) return { why: "a variable: roll's steps hold no code" };
  return { why: "roll doesn't replay this" };
}

/** Each test in `src` (a `test(...)` call, in `test.describe` blocks too), read as a flow. */
export function importSpec(src: string): ImportedFlow[] {
  const t = tokens(src);
  const out: ImportedFlow[] = [];
  const hooks: NotImported[] = [];
  const sourceOf = (st: Token[]) => {
    const text = src.slice(st[0].at, st[st.length - 1].end).replace(/\s+/g, " ").trim();
    return text.length > 160 ? `${text.slice(0, 159)}…` : text;
  };
  /** The body of the function among a call's arguments: its `{`'s index, and its `}`'s. */
  const bodyOf = (open: number, close: number): [number, number] | null => {
    for (let i = open + 1; i < close; i++) if (t[i].text === "=>" && t[i + 1]?.text === "{") return [i + 1, closing(t, i + 1)];
    for (let i = open + 1; i < close; i++) if (t[i].text === "function") {
      const brace = t.findIndex((x, k) => k > i && x.text === "{");
      return brace > 0 && brace < close ? [brace, closing(t, brace)] : null;
    }
    return null;
  };
  /** A test body's statements, a `test.step`'s own in its place. */
  const flat = (from: number, to: number): Token[][] =>
    statements(t, from, to).flatMap((st) => {
      const c = canon(st).text;
      if (/^test\.step\(/.test(c)) {
        const open = st.findIndex((x) => x.text === "(");
        const at = t.indexOf(st[open]);
        const b = bodyOf(at, closing(t, at));
        if (b) return flat(b[0] + 1, b[1]);
      }
      return [st];
    });

  for (let i = 0; i < t.length; i++) {
    if (t[i].kind !== "word" || t[i].text !== "test" || t[i - 1]?.text === ".") continue;
    let j = i + 1;
    let kind = "";
    while (t[j]?.text === "." && t[j + 1]?.kind === "word") {
      kind += `.${t[j + 1].text}`;
      j += 2;
    }
    if (t[j]?.text !== "(") continue;
    const close = closing(t, j);
    if (kind === ".describe" || kind === ".describe.serial" || kind === ".describe.parallel" || kind === ".describe.only") continue; // its tests are read as the loop reaches them
    if (/^\.(?:beforeEach|beforeAll|afterEach|afterAll)$/.test(kind)) {
      hooks.push({ line: t[i].line, source: `test${kind}(…)`, why: kind === ".beforeEach" ? "run before each test: roll signs a flow's service in with its own sign-in (github.logins), set in the previews settings" : `${kind.slice(1)}: a flow is its own steps` });
      i = close;
      continue;
    }
    if (kind !== "" && kind !== ".only") continue;
    const title = t[j + 1]?.kind === "str" ? (t[j + 1].value ?? "") : t[j + 1]?.kind === "tpl" ? "test" : "";
    const body = bodyOf(j, close);
    i = close;
    if (!body) continue;
    const flow: ImportedFlow = { title, name: flowName(title), page: "/", steps: [], given: [], skipped: [...hooks], said: [] };
    const steps: { step: FlowStep; given?: ImportGiven }[] = [];
    let last: string | null = null;
    let page = false;
    for (const st of flat(body[0] + 1, body[1])) {
      const r = read(st, last, page || steps.length > 0);
      const line = st[0].line;
      if ("why" in r) {
        flow.skipped.push({ line, source: sourceOf(st), why: r.why });
        continue;
      }
      if ("page" in r) {
        flow.page = r.page;
        page = true;
        if (r.said) flow.said.push(r.said);
        continue;
      }
      const step = r.step;
      if (typeof step === "object" && ("click" in step || "type" in step || "press" in step)) last = "click" in step ? step.click : "type" in step ? step.type[0] : step.press[0];
      const n = steps.length + 1;
      steps.push({ step, given: typeof step === "object" && "type" in step && r.given ? { step: n, selector: step.type[0], ...r.given } : undefined });
      if (r.said) flow.said.push(`step ${n}: ${r.said}`);
    }
    if (!page) flow.said.push("it goes to no page first: the flow starts on /");
    // roll's bounds: 5 checkpoints at most, the last step a checkpoint, 30 steps.
    let shots = 0;
    const kept: typeof steps = [];
    for (const s of steps) {
      if (s.step === "shot" && ++shots > MAX_FLOW_CHECKPOINTS) continue;
      if (shots >= MAX_FLOW_CHECKPOINTS && s.step !== "shot") continue;
      kept.push(s);
    }
    if (shots > MAX_FLOW_CHECKPOINTS || kept.length < steps.length) flow.said.push(`only its first ${MAX_FLOW_CHECKPOINTS} checkpoints were kept: roll's replay ends at the last`);
    if (kept.length > MAX_FLOW_STEPS - 1 || (kept.length === MAX_FLOW_STEPS && kept[kept.length - 1].step !== "shot")) {
      kept.length = MAX_FLOW_STEPS - 1;
      flow.said.push(`only its first ${MAX_FLOW_STEPS - 1} steps were kept, and a checkpoint after them: a flow has ${MAX_FLOW_STEPS} at most`);
      kept.push({ step: "shot" });
    } else if (kept.length === 0 || kept[kept.length - 1].step !== "shot") {
      kept.push({ step: "shot" });
      flow.said.push(kept.length === 1 ? "it takes no screenshot: a checkpoint at its end" : "a checkpoint after its last step: a flow ends at one, and its checks run only before it");
    }
    flow.steps = kept.map((s) => s.step);
    flow.given = kept.flatMap((s, k) => (s.given ? [{ ...s.given, step: k + 1 }] : []));
    flow.skipped.sort((a, b) => a.line - b.line);
    out.push(flow);
  }
  return out;
}

/** The body `POST …/flows` takes for `flow`, with `values` (by the step's number) the given values
 *  the person kept: empty ones are left to give later. */
export function importBody(flow: ImportedFlow, name: string, at: { repo: string; service: string }, spec: string | null, values: Record<number, string>) {
  const given: Record<string, string> = {};
  for (const g of flow.given) {
    const v = values[g.step] ?? givenDefault(g);
    if (v !== "") given[String(g.step)] = v;
  }
  return { name, repo: at.repo, service: at.service, page: flow.page, steps: flow.steps, given, ...(spec ? { spec } : {}) };
}

/** A test file's name as roll keeps it (`checkout.spec.ts`), or null. */
export function specName(file: string): string | null {
  const base = file.split(/[\\/]/).pop() ?? "";
  return /^[A-Za-z0-9._-]{1,100}$/.test(base) ? base : null;
}

/** What a given value starts as in the importer: the literal the test typed, or `$X` for
 *  `process.env.X` (the preview's variable; the person can type a value instead). */
export function givenDefault(g: ImportGiven): string {
  return g.value ?? (g.variable ? `$${g.variable}` : "");
}
