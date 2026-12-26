/**
 * A small markdown parser for review comments: paragraphs, headings, lists, quotes, fenced code,
 * rules, pipe tables, `<details>` blocks, and inline code, bold, italics, strikethrough, links,
 * images and `<sub>`. It returns tokens, never HTML, so the page renders them as React nodes and other raw
 * HTML in a comment (bots send plenty) stays text. READMEs are rendered by the server instead.
 */

export type Inline =
  | { t: "text"; v: string }
  | { t: "code"; v: string }
  | { t: "strong"; c: Inline[] }
  | { t: "em"; c: Inline[] }
  | { t: "del"; c: Inline[] }
  | { t: "link"; href: string; c: Inline[] }
  /** `![alt](src)`: shown only when it's one of roll's own pictures (the renderer decides). */
  | { t: "img"; src: string; alt: string }
  | { t: "sub"; c: Inline[] }
  | { t: "br" };

export type Align = "left" | "center" | "right" | null;

export type Block =
  | { t: "p"; c: Inline[] }
  | { t: "h"; level: 1 | 2 | 3 | 4; c: Inline[] }
  | { t: "code"; lang: string; v: string }
  | { t: "quote"; c: Block[] }
  | { t: "list"; ordered: boolean; items: Inline[][] }
  | { t: "table"; align: Align[]; head: Inline[][]; rows: Inline[][][] }
  | { t: "details"; summary: Inline[]; c: Block[] }
  | { t: "hr" };

/** http(s), mailto and same-site paths; anything else (javascript:, data:) is dropped. */
export function safeHref(url: string): string | null {
  const u = url.trim();
  // Browsers read `\` as `/` (so `/\evil.com` is protocol-relative) and drop tabs and newlines
  // inside URLs: refuse both rather than guess.
  if (/[\\\u0000-\u001f\u007f]/.test(u)) return null;
  if (/^(https?:|mailto:)/i.test(u)) return u;
  if (/^(\/(?!\/)|#|\.\.?\/)/.test(u)) return u;
  return null;
}

const FENCE = /^[ \t]{0,3}(`{3,}|~{3,})[ \t]*([^\s`]*)[^\n]*$/;
const HEADING = /^[ \t]{0,3}(#{1,6})[ \t]+(.*)$/;
const BULLET = /^[ \t]{0,3}[-*+][ \t]+(.*)$/;
const ORDERED = /^[ \t]{0,3}\d{1,9}[.)][ \t]+(.*)$/;
const QUOTE = /^[ \t]{0,3}>[ \t]?(.*)$/;
const RULE = /^[ \t]{0,3}([-*_])([ \t]*\1){2,}[ \t]*$/;
const DETAILS = /^[ \t]*<details>[ \t]*(?:<summary>(.*?)<\/summary>[ \t]*)?$/i;
const DETAILS_END = /^[ \t]*<\/details>[ \t]*$/i;
/** Quotes and details inside one another; anything deeper is text. */
const MAX_DEPTH = 20;

/** `s` without the characters of `chars` at its end. */
function dropEnd(s: string, chars: string): string {
  let end = s.length;
  while (end > 0 && chars.includes(s[end - 1])) end--;
  return s.slice(0, end);
}

/** A table row's cells: split on unescaped pipes (`\|` is a literal pipe), outer pipes dropped. */
export function tableCells(line: string): string[] {
  const cells: string[] = [];
  let cur = "";
  for (let i = 0; i < line.length; i++) {
    if (line[i] === "\\" && line[i + 1] === "|") {
      cur += "|";
      i++;
    } else if (line[i] === "|") {
      cells.push(cur);
      cur = "";
    } else cur += line[i];
  }
  cells.push(cur);
  if (cells.length > 1 && !cells[0].trim()) cells.shift();
  if (cells.length > 1 && !cells[cells.length - 1].trim()) cells.pop();
  return cells.map((c) => c.trim());
}

/** The line under a table's head: `| --- | :-: |`. */
const isTableSep = (line: string) =>
  /^[ \t|:-]+$/.test(line) &&
  line
    .trim()
    .replace(/^\|/, "")
    .replace(/\|$/, "")
    .split("|")
    .every((c) => /^:?-+:?$/.test(c.trim()));

const isTableStart = (lines: string[], i: number) => lines[i].includes("|") && i + 1 < lines.length && isTableSep(lines[i + 1]);

export function parseMarkdown(src: string, depth = 0): Block[] {
  if (depth > MAX_DEPTH) return src.trim() ? [{ t: "p", c: [{ t: "text", v: src }] }] : [];
  const lines = src.replace(/\r\n?/g, "\n").split("\n");
  const out: Block[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i++;
      continue;
    }
    const fence = FENCE.exec(line);
    if (fence) {
      const closes = (l: string) => {
        const m = /^[ \t]{0,3}(`+|~+)[ \t]*$/.exec(l);
        return !!m && m[1][0] === fence[1][0] && m[1].length >= fence[1].length;
      };
      const body: string[] = [];
      i++;
      while (i < lines.length && !closes(lines[i])) body.push(lines[i++]);
      i++; // the closing fence (or the end)
      out.push({ t: "code", lang: fence[2] ?? "", v: body.join("\n") });
      continue;
    }
    const details = DETAILS.exec(line);
    if (details) {
      let summary = details[1] ?? "";
      i++;
      if (!details[1] && i < lines.length) {
        const sm = /^[ \t]*<summary>(.*?)<\/summary>[ \t]*$/i.exec(lines[i]);
        if (sm) {
          summary = sm[1];
          i++;
        }
      }
      const body: string[] = [];
      let open = 0;
      while (i < lines.length && !(DETAILS_END.test(lines[i]) && open === 0)) {
        if (DETAILS.test(lines[i])) open++;
        else if (DETAILS_END.test(lines[i])) open--;
        body.push(lines[i++]);
      }
      i++; // </details> (or the end)
      out.push({ t: "details", summary: parseInline(summary || "Details"), c: parseMarkdown(body.join("\n"), depth + 1) });
      continue;
    }
    if (isTableStart(lines, i)) {
      const head = tableCells(line);
      const align: Align[] = tableCells(lines[i + 1]).map((c) =>
        c.startsWith(":") && c.endsWith(":") ? "center" : c.endsWith(":") ? "right" : c.startsWith(":") ? "left" : null,
      );
      i += 2;
      const rows: Inline[][][] = [];
      while (i < lines.length && lines[i].trim() && lines[i].includes("|")) {
        // A short row stays short: the page draws what's missing as one empty cell.
        rows.push(tableCells(lines[i++]).slice(0, head.length).map(parseInline));
      }
      out.push({ t: "table", align: head.map((_, j) => align[j] ?? null), head: head.map(parseInline), rows });
      continue;
    }
    if (RULE.test(line)) {
      out.push({ t: "hr" });
      i++;
      continue;
    }
    const heading = HEADING.exec(line);
    if (heading) {
      out.push({ t: "h", level: Math.min(4, heading[1].length) as 1 | 2 | 3 | 4, c: parseInline(dropEnd(heading[2], " \t#")) });
      i++;
      continue;
    }
    if (QUOTE.test(line)) {
      const body: string[] = [];
      while (i < lines.length && QUOTE.test(lines[i])) body.push(QUOTE.exec(lines[i++])![1]);
      out.push({ t: "quote", c: parseMarkdown(body.join("\n"), depth + 1) });
      continue;
    }
    if (BULLET.test(line) || ORDERED.test(line)) {
      const ordered = !BULLET.test(line);
      const re = ordered ? ORDERED : BULLET;
      const items: string[] = [];
      while (i < lines.length) {
        const m = re.exec(lines[i]);
        if (m) items.push(m[1]);
        else if (lines[i].trim() && /^[ \t]{2,}/.test(lines[i]) && items.length) items[items.length - 1] += `\n${lines[i].trim()}`;
        else break;
        i++;
      }
      out.push({ t: "list", ordered, items: items.map(parseInline) });
      continue;
    }
    const para: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !FENCE.test(lines[i]) &&
      !HEADING.test(lines[i]) &&
      !QUOTE.test(lines[i]) &&
      !RULE.test(lines[i]) &&
      !DETAILS.test(lines[i]) &&
      !(para.length && isTableStart(lines, i)) &&
      !(para.length && (BULLET.test(lines[i]) || ORDERED.test(lines[i])))
    )
      para.push(lines[i++]);
    out.push({ t: "p", c: parseInline(para.join("\n")) });
  }
  return out;
}

/** What follows the `]` of a picture, of a picture in a link, and of a link: its address. */
const IMG_TO = /^\]\((https?:\/\/[^)\s]+)(?:\s+"[^"]*")?\)/;
const IMG_LINK_TO = /^\]\((https?:\/\/[^)\s]+)\)\]\(([^)\s]+)\)/;
const LINK_TO = /^\]\(([^)\s]+)(?:\s+"[^"]*")?\)/;
/** The longest address, with its title. */
const MAX_ADDRESS = 4000;

/** Inline spans. Unmatched markers stay as text. */
export function parseInline(src: string): Inline[] {
  const out: Inline[] = [];
  let text = "";
  const flush = () => {
    if (text) out.push({ t: "text", v: text });
    text = "";
  };
  // The next `]` on the line and what follows it, and the next `</sub>`: looked for once, however
  // many brackets or tags come before them.
  let close = -1;
  const read = new Map<RegExp, { close: number; m: RegExpExecArray | null }>();
  const bracket = (from: number, to: RegExp) => {
    if (close < from) {
      close = from;
      while (close < src.length && src[close] !== "]" && src[close] !== "\n") close++;
    }
    let r = read.get(to);
    if (!r || r.close !== close) {
      r = { close, m: to.exec(src.slice(close, close + MAX_ADDRESS)) };
      read.set(to, r);
    }
    return r.m && { label: src.slice(from, close), m: r.m, end: close + r.m[0].length };
  };
  let subEnd = -1;
  let i = 0;
  while (i < src.length) {
    const ch = src[i];
    const rest = src.slice(i);
    if (ch === "\\" && i + 1 < src.length && /[\\`*_~[\]()#>!-]/.test(src[i + 1])) {
      text += src[i + 1];
      i += 2;
      continue;
    }
    if (ch === "\n") {
      // Two trailing spaces (or a backslash) make a hard break; otherwise a newline is a space.
      if (i > 1 && src[i - 1] === " " && src[i - 2] === " ") {
        text = dropEnd(text, " ");
        flush();
        out.push({ t: "br" });
      } else text += "\n";
      i++;
      continue;
    }
    if (ch === "`") {
      const ticks = /^`+/.exec(rest)![0];
      const end = src.indexOf(ticks, i + ticks.length);
      if (end !== -1) {
        flush();
        out.push({ t: "code", v: src.slice(i + ticks.length, end).replace(/^ (.*) $/, "$1") });
        i = end + ticks.length;
        continue;
      }
      text += ticks;
      i += ticks.length;
      continue;
    }
    if (ch === "<" && /^<sub>/i.test(rest)) {
      if (subEnd < i + 5) {
        const at = src.slice(i + 5).search(/<\/sub>/i);
        subEnd = at === -1 ? Infinity : i + 5 + at;
      }
      if (subEnd > i + 5 && subEnd !== Infinity) {
        flush();
        out.push({ t: "sub", c: parseInline(src.slice(i + 5, subEnd)) });
        i = subEnd + 6;
        continue;
      }
    }
    if (ch === "!" && rest[1] === "[") {
      const b = bracket(i + 2, IMG_TO);
      if (b) {
        flush();
        out.push({ t: "img", src: b.m[1], alt: b.label });
        i = b.end;
        continue;
      }
    }
    if (ch === "[" && rest[1] === "!" && rest[2] === "[") {
      // A linked picture (`[![CI](badge)](link)`): the picture inside the link.
      const b = bracket(i + 3, IMG_LINK_TO);
      const href = b && safeHref(b.m[2]);
      if (b && href) {
        flush();
        out.push({ t: "link", href, c: [{ t: "img", src: b.m[1], alt: b.label }] });
        i = b.end;
        continue;
      }
    }
    if (ch === "[") {
      const b = bracket(i + 1, LINK_TO);
      if (b) {
        const href = safeHref(b.m[1]);
        flush();
        const label = parseInline(b.label);
        if (href) out.push({ t: "link", href, c: label });
        else for (const n of label) out.push(n);
        i = b.end;
        continue;
      }
    }
    const address = ch === "h" && (i === 0 || /[\s(]/.test(src[i - 1])) ? /^https?:\/\/[^\s<>"'`)]+/.exec(rest) : null;
    if (address) {
      const url = dropEnd(address[0], ".,;:!?");
      flush();
      out.push({ t: "link", href: url, c: [{ t: "text", v: url }] });
      i += url.length;
      continue;
    }
    const span = (marker: string, kind: "strong" | "em" | "del") => {
      if (!rest.startsWith(marker)) return false;
      const inner = rest.slice(marker.length);
      if (!inner || /^\s/.test(inner)) return false;
      const end = inner.indexOf(marker);
      if (end <= 0 || /\s$/.test(inner.slice(0, end))) return false;
      flush();
      out.push({ t: kind, c: parseInline(inner.slice(0, end)) });
      i += marker.length * 2 + end;
      return true;
    };
    if (span("**", "strong") || span("__", "strong") || span("~~", "del")) continue;
    if ((ch === "*" || (ch === "_" && (i === 0 || !/\w/.test(src[i - 1])))) && span(ch, "em")) continue;
    text += ch;
    i++;
  }
  flush();
  return out;
}

/** The text of inline tokens, for titles and tests. */
export function inlineText(c: Inline[]): string {
  return c
    .map((n) => (n.t === "text" || n.t === "code" ? n.v : n.t === "br" ? "\n" : n.t === "img" ? n.alt : inlineText(n.c)))
    .join("");
}
