/**
 * The YAML people write in workflows: nested keys, lists, `[a, b]`, `{a: b}`, quotes, `|` and `>` texts,
 * comments, anchors with aliases. Not all of YAML: what it can't read is an error with its line.
 */
export type Yaml = string | number | boolean | null | Yaml[] | { [key: string]: Yaml };
export class YamlError extends Error {
  readonly line: number;
  constructor(line: number, message: string) {
    super(message);
    this.line = line;
  }
}

interface Line {
  indent: number;
  text: string;
  n: number;
}

/** Cuts a comment off, leaving a # inside quotes alone. */
function bare(s: string): string {
  let q = "";
  for (let i = 0; i < s.length; i++) {
    const c = s[i]!;
    if (q) {
      if (c === "\\" && q === '"') i++;
      else if (c === q) q = "";
    } else if ((c === '"' || c === "'") && (i === 0 || /[\s[{,:]/.test(s[i - 1]!))) q = c;
    else if (c === "#" && (i === 0 || /\s/.test(s[i - 1]!))) return s.slice(0, i).trimEnd();
  }
  return s.trimEnd();
}

function plain(s: string): Yaml {
  if (s === "" || s === "~" || /^null$/i.test(s)) return null;
  if (/^(true|false)$/i.test(s)) return s.toLowerCase() === "true";
  return /^-?(0|[1-9]\d*)(\.\d+)?$/.test(s) ? Number(s) : s;
}

/** `[a, "b", {c: d}]`, from `at`. */
function flow(s: string, n: number): Yaml {
  let at = 0;
  const skip = () => {
    while (/\s/.test(s[at] ?? "")) at++;
  };
  const read = (ends: string): Yaml => {
    skip();
    const c = s[at];
    if (c === "[") {
      at++;
      const out: Yaml[] = [];
      for (skip(); s[at] !== "]"; skip()) {
        if (at >= s.length) throw new YamlError(n, "This [ is never closed.");
        out.push(read(",]"));
        skip();
        if (s[at] === ",") at++;
      }
      at++;
      return out;
    }
    if (c === "{") {
      at++;
      const out: { [k: string]: Yaml } = {};
      for (skip(); s[at] !== "}"; skip()) {
        if (at >= s.length) throw new YamlError(n, "This { is never closed.");
        const key = String(read(":,}"));
        skip();
        if (s[at] === ":") {
          at++;
          out[key] = read(",}");
          skip();
        } else out[key] = null;
        if (s[at] === ",") at++;
      }
      at++;
      return out;
    }
    if (c === '"' || c === "'") {
      let out = "";
      for (at++; s[at] !== c || (c === "'" && s[at + 1] === "'"); at++) {
        if (at >= s.length) throw new YamlError(n, "This quote is never closed.");
        if (c === "'" && s[at] === "'") at++;
        else if (c === '"' && s[at] === "\\") {
          at++;
          out += ({ n: "\n", t: "\t" } as Record<string, string>)[s[at]!] ?? s[at];
          continue;
        }
        out += s[at];
      }
      at++;
      return out;
    }
    const from = at;
    // ${{ … }} holds braces and commas of its own.
    while (at < s.length && (!ends.includes(s[at]!) || (s[at] === ":" && !/[\s,}]/.test(s[at + 1] ?? " ")))) {
      if (s.startsWith("${{", at)) at = s.indexOf("}}", at) < 0 ? s.length : s.indexOf("}}", at) + 2;
      else at++;
    }
    return plain(s.slice(from, at).trim());
  };
  const v = read("");
  skip();
  if (at < s.length) throw new YamlError(n, "There’s something after the closing bracket or quote.");
  return v;
}

const KEY = /^("(?:[^"\\]|\\.)*"|'(?:[^']|'')*'|[^\s"'[{#&*!|>%@`-][^#]*?|-[^\s][^#]*?)\s*:(?:\s+(.*)|$)/;

export function readYaml(text: string): Yaml {
  const raw = text.replace(/^\uFEFF/, "").split(/\r\n?|\n/);
  const lines: Line[] = [];
  for (const [i, l] of raw.entries()) {
    if (/^\s*\t/.test(l) && l.trim()) throw new YamlError(i + 1, "This line is indented with a tab. YAML takes spaces only.");
    lines.push({ indent: l.length - l.trimStart().length, text: bare(l.trimStart()), n: i + 1 });
  }
  const anchors = new Map<string, Yaml>();
  let at = 0;
  const next = (): Line | undefined => {
    while (at < lines.length && (!lines[at]!.text || /^(---|%YAML)/.test(lines[at]!.text))) at++;
    return lines[at];
  };

  /** A `|` or `>` text: every following line that's further in, or empty. */
  const block = (head: string, indent: number): string => {
    const out: string[] = [];
    while (at < raw.length && (!raw[at]!.trim() || lines[at]!.indent > indent)) out.push(raw[at++]!);
    const first = out.find((l) => l.trim());
    const cut = first ? first.length - first.trimStart().length : 0;
    const body = out.map((l) => l.slice(cut));
    return `${(head[0] === ">" ? body.join(" ") : body.join("\n")).trimEnd()}${head.includes("-") ? "" : "\n"}`;
  };

  const value = (v: string, indent: number, n: number, inList = false): Yaml => {
    const mark = /^&(\S+)\s*(.*)$/.exec(v);
    if (mark) {
      const got = value(mark[2]!, indent, n, inList);
      anchors.set(mark[1]!, got);
      return got;
    }
    if (v[0] === "*") {
      if (!anchors.has(v.slice(1))) throw new YamlError(n, `There’s no &${v.slice(1)} above this line.`);
      return anchors.get(v.slice(1))!;
    }
    if (/^[|>][+-]?\d?$/.test(v)) return block(v, indent);
    if (v) {
      if (/^[["'{]/.test(v)) {
        // A bracket may close some lines further down.
        let all = v;
        const open = (s: string) => (/^[[{]/.test(v) ? [...s.replace(/\$\{\{.*?\}\}/g, "").replace(/"[^"]*"|'[^']*'/g, "")].reduce((d, c) => d + ("[{".includes(c) ? 1 : "]}".includes(c) ? -1 : 0), 0) : 0);
        while (open(all) > 0 && at < lines.length) all += ` ${lines[at++]!.text}`;
        return flow(all, n);
      }
      // A plain text goes on while the lines are further in.
      let all = v;
      for (let l = next(); l && l.indent > indent; l = next()) {
        if (KEY.test(l.text)) throw new YamlError(l.n, "This line is indented further than the one it belongs to.");
        all += ` ${l.text}`;
        at++;
      }
      return plain(all);
    }
    const l = next();
    // A list may stand at its key's own depth.
    return l && (l.indent > indent || (!inList && l.indent === indent && /^-(\s|$)/.test(l.text))) ? node(l.indent) : null;
  };

  const node = (indent: number): Yaml => {
    const first = next()!;
    if (/^-(\s|$)/.test(first.text)) {
      const out: Yaml[] = [];
      for (let l = next(); l && l.indent === indent && /^-(\s|$)/.test(l.text); l = next()) {
        const rest = l.text.slice(1).trimStart();
        if (KEY.test(rest)) {
          // The first key of a map stands on the dash's line.
          l.indent += l.text.length - rest.length;
          l.text = rest;
          out.push(node(l.indent));
        } else {
          at++;
          out.push(value(rest, indent, l.n, true));
        }
      }
      return out;
    }
    if (!KEY.test(first.text)) {
      at++;
      return value(first.text, indent - 1, first.n);
    }
    const out: { [k: string]: Yaml } = {};
    for (let l = next(); l && l.indent >= indent; l = next()) {
      if (l.indent > indent) throw new YamlError(l.n, "This line is indented further than the one it belongs to.");
      const m = KEY.exec(l.text);
      if (!m) throw new YamlError(l.n, /^-(\s|$)/.test(l.text) ? "A list item stands where a key should." : "I expected a key with a colon here.");
      at++;
      const key = /^["']/.test(m[1]!) ? String(flow(m[1]!, l.n)) : m[1]!.trim();
      const v = value((m[2] ?? "").trim(), indent, l.n);
      if (key === "<<" && v && typeof v === "object" && !Array.isArray(v)) Object.assign(out, v);
      // Defined, never assigned: a key called __proto__ is only a key.
      else Object.defineProperty(out, key, { value: v, enumerable: true, configurable: true, writable: true });
    }
    return out;
  };

  const first = next();
  if (!first) return null;
  const v = node(first.indent);
  const left = next();
  if (left) throw new YamlError(left.n, "This line is indented less than the first one.");
  return v;
}
