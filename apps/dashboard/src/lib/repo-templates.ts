import { codeApi, type Tree } from "./code-api";

/** One of a repo's issue templates, as GitHub reads them: a new issue starts from it. */
export interface IssueTemplate {
  /** The file it came from, e.g. `.github/ISSUE_TEMPLATE/bug.md`. */
  path: string;
  name: string;
  about: string;
  title: string;
  body: string;
  labels: string[];
}

/** What a new issue can start from: the templates, whether a blank one is offered, and the links
 *  `config.yml` sends people to instead (GitHub's chooser). */
export interface IssueTemplates {
  templates: IssueTemplate[];
  /** False when `config.yml` says `blank_issues_enabled: false` and there are templates to use. */
  blank: boolean;
  links: { name: string; url: string; about: string }[];
}

/** Templates past this many, or a file past this size, are left out (GitHub's chooser shows a page of them). */
const MAX_TEMPLATES = 20;
const MAX_BYTES = 64 * 1024;

type Read = Pick<typeof codeApi, "tree" | "blob">;

/** The repo's files on `rev` as templates need them: a read that fails is nothing there. */
function files(repo: string, rev: string, read: Read) {
  const tree = (path: string) => read.tree(repo, rev, path).catch((): Tree | null => null);
  const text = async (path: string) => {
    const blob = await read.blob(repo, rev, path).catch(() => null);
    return blob && blob.bytes.length <= MAX_BYTES ? new TextDecoder().decode(blob.bytes) : null;
  };
  /** The one file called `name` (any case) in `.github/`, the root or `docs/`, the first GitHub finds. */
  const single = async (name: string, github?: Tree | null) => {
    for (const [path, listing] of [[".github", github], ["", null], ["docs", null]] as const) {
      const entries = (listing ?? (await tree(path)))?.entries ?? [];
      const file = entries.find((e) => e.kind === "file" && e.name.toLowerCase() === name);
      if (!file) continue;
      const body = await text(file.path);
      return body == null ? null : { path: file.path, text: body };
    }
    return null;
  };
  return { tree, text, single };
}

/**
 * The issue templates on `rev` (the default branch: GitHub reads them there), in GitHub's places:
 * the `.md`, `.yml` and `.yaml` files in `.github/ISSUE_TEMPLATE/` (by file name; a Markdown one
 * needs a `name`, and `config.yml` is the chooser's settings), or else one `ISSUE_TEMPLATE.md` in
 * `.github/`, the root or `docs/`. Names match in any case. Nothing to read, or a read that fails,
 * is no templates: a new issue then starts blank.
 */
export async function loadIssueTemplates(repo: string, rev: string, read: Read = codeApi): Promise<IssueTemplates> {
  const { tree, text, single } = files(repo, rev, read);
  const github = await tree(".github");
  const dir = github?.entries.find((e) => e.kind === "dir" && e.name.toLowerCase() === "issue_template");
  if (dir) {
    const entries = ((await tree(dir.path))?.entries ?? []).filter((e) => e.kind === "file" && (e.size ?? 0) <= MAX_BYTES);
    const config = entries.find((e) => /^config\.ya?ml$/i.test(e.name));
    const listed = entries
      .filter((e) => /\.(md|ya?ml)$/i.test(e.name) && e !== config)
      .sort((a, b) => a.name.localeCompare(b.name))
      .slice(0, MAX_TEMPLATES);
    const [settings, texts] = await Promise.all([
      config ? text(config.path) : Promise.resolve(null),
      Promise.all(listed.map(async (f) => ({ path: f.path, text: await text(f.path) }))),
    ]);
    const templates: IssueTemplate[] = [];
    for (const f of texts) {
      if (f.text == null) continue;
      const t = /\.md$/i.test(f.path) ? fromMarkdown(f.path, f.text, true) : fromForm(f.path, f.text);
      if (t) templates.push(t);
    }
    const chooser = chooserConfig(settings);
    if (templates.length || chooser.links.length) return { templates, blank: chooser.blank || !templates.length, links: chooser.links };
  }
  const one = await single("issue_template.md", github);
  return { templates: one ? [fromMarkdown(one.path, one.text)!] : [], blank: true, links: [] };
}

/** `config.yml`: `blank_issues_enabled` (true unless it says false) and `contact_links` (web links only). */
export function chooserConfig(src: string | null): { blank: boolean; links: IssueTemplates["links"] } {
  const doc = src == null ? null : yaml(src);
  if (!isObject(doc)) return { blank: true, links: [] };
  const links = (Array.isArray(doc.contact_links) ? doc.contact_links : []).flatMap((l) => {
    if (!isObject(l)) return [];
    const url = str(l.url);
    const name = str(l.name);
    return name && /^https?:\/\//i.test(url) ? [{ name, url, about: str(l.about) }] : [];
  });
  return { blank: str(doc.blank_issues_enabled).toLowerCase() !== "false", links };
}

/**
 * The repo's pull request template on `rev`: `PULL_REQUEST_TEMPLATE.md` in `.github/`, the root or
 * `docs/`, any case (GitHub's places; the several in `.github/PULL_REQUEST_TEMPLATE/` it only
 * offers by a link's query, so they aren't read). Null when there's none.
 */
export async function loadPullRequestTemplate(repo: string, rev: string, read: Read = codeApi): Promise<string | null> {
  return (await files(repo, rev, read).single("pull_request_template.md"))?.text ?? null;
}

/**
 * A Markdown template: front matter (`name`, `about`, `title`, `labels`) and the body after it.
 * `named`: one in the templates folder, which GitHub lists only with a `name` (null without).
 */
export function fromMarkdown(path: string, text: string, named = false): IssueTemplate | null {
  const m = /^---[ \t]*\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)/.exec(text);
  const meta = m ? yaml(m[1]) : null;
  const doc = isObject(meta) ? meta : {};
  if (named && !str(doc.name)) return null;
  return {
    path,
    name: str(doc.name) || fileName(path),
    about: str(doc.about),
    // Kept as written: "[Bug]: " leaves the space to type after.
    title: typeof doc.title === "string" ? doc.title : "",
    body: (m ? text.slice(m[0].length) : text).replace(/^\s*\n/, ""),
    labels: list(doc.labels),
  };
}

/**
 * An issue form (`.yml`): its fields become the body GitHub would write from them, a `### label`
 * heading each with the field's starting value under it (a checkbox list as `- [ ]` lines, a
 * dropdown's choices as a comment to pick from), so the person fills in the same sections.
 * Markdown blocks are the form's own words and aren't in an issue. A file that isn't a form is no
 * template.
 */
export function fromForm(path: string, text: string): IssueTemplate | null {
  const doc = yaml(text);
  if (!isObject(doc) || !Array.isArray(doc.body)) return null;
  const sections: string[] = [];
  for (const field of doc.body) {
    if (!isObject(field) || field.type === "markdown") continue;
    const a = isObject(field.attributes) ? field.attributes : {};
    const label = str(a.label);
    if (!label) continue;
    const options = (Array.isArray(a.options) ? a.options : []).map((o) => (isObject(o) ? str(o.label) : str(o))).filter(Boolean);
    const value =
      field.type === "checkboxes"
        ? options.map((o) => `- [ ] ${o}`).join("\n")
        : field.type === "dropdown" && options.length
          ? `<!-- One of: ${options.join(", ")} -->`
          : str(a.value);
    sections.push(`### ${label}\n\n${value}`.trimEnd());
  }
  return {
    path,
    name: str(doc.name) || fileName(path),
    about: str(doc.description),
    // Kept as written: "[Bug]: " leaves the space to type after.
    title: typeof doc.title === "string" ? doc.title : "",
    body: sections.join("\n\n") + (sections.length ? "\n" : ""),
    labels: list(doc.labels),
  };
}

type Yaml = string | Yaml[] | { [key: string]: Yaml };

/**
 * The YAML templates are written in: block mappings and sequences by indent, plain and quoted
 * scalars (wrapped onto more lines too), `|` and `>` blocks, inline `[a, b]` lists and comments.
 * Anchors, tags and multi-document files aren't (a template has no use for them); what it can't
 * read comes back as plain text or is left out, never an error. Linear in the text's length: a
 * pushed file is anyone's.
 */
export function yaml(src: string): Yaml | null {
  const lines = src.split(/\r?\n/).map((text) => ({ indent: text.length - text.trimStart().length, text }));
  let i = 0;
  const content = (l: { text: string }) => {
    const t = l.text.trim();
    return t !== "" && !t.startsWith("#") && t !== "---" && t !== "...";
  };
  const skip = () => {
    while (i < lines.length && !content(lines[i])) i++;
  };
  const dash = (t: string) => /^-(\s|$)/.test(t);

  const block = (indent: number): Yaml => {
    skip();
    if (i >= lines.length || lines[i].indent < indent) return "";
    const at = lines[i].indent;
    return dash(lines[i].text.trim()) ? sequence(at) : mapping(at);
  };

  const sequence = (indent: number): Yaml[] => {
    const out: Yaml[] = [];
    for (skip(); i < lines.length && lines[i].indent === indent && dash(lines[i].text.trim()); skip()) {
      const rest = lines[i].text.slice(indent + 1);
      const inner = rest.trimStart();
      if (!inner || inner.startsWith("#")) {
        i++;
        out.push(block(indent + 1));
      } else if (key(inner)) {
        // `- key: value` opens a mapping whose keys sit where this one does.
        const col = indent + 1 + (rest.length - inner.length);
        lines[i] = { indent: col, text: " ".repeat(col) + inner };
        out.push(mapping(col));
      } else {
        i++;
        out.push(scalar(inner, indent));
      }
    }
    return out;
  };

  const mapping = (indent: number): { [key: string]: Yaml } => {
    const out: { [key: string]: Yaml } = {};
    for (skip(); i < lines.length && lines[i].indent === indent; skip()) {
      const kv = key(lines[i].text.trim());
      i++;
      if (!kv) continue;
      const [name, raw] = kv;
      if (!raw || raw.startsWith("#")) {
        skip();
        // A sequence may sit at its key's own indent.
        const next = lines[i];
        out[name] = next && (next.indent > indent || (next.indent === indent && dash(next.text.trim()))) ? block(next.indent) : "";
      } else if (/^[|>][-+0-9]*(\s+#.*)?$/.test(raw)) out[name] = text(indent, raw[0] === ">");
      else out[name] = scalar(raw, indent);
    }
    return out;
  };

  /** The lines under `indent` that continue a value begun on the line before them. */
  const more = function* (indent: number) {
    while (i < lines.length && lines[i].text.trim() !== "" && lines[i].indent > indent && !lines[i].text.trim().startsWith("#")) yield lines[i++].text.trim();
  };

  /** A value on its key's (or dash's) line, and the deeper lines that wrap it. */
  const scalar = (raw: string, indent: number): Yaml => {
    const q = raw[0];
    if (q === '"' || q === "'") {
      let s = raw;
      for (const line of closeQuote(s, q) < 0 ? more(indent) : []) {
        s += " " + line;
        if (closeQuote(s, q) >= 0) break;
      }
      const end = closeQuote(s, q);
      return unquote(end < 0 ? s : s.slice(0, end + 1));
    }
    if (q === "[") {
      let s = stripComment(raw);
      if (!s.endsWith("]")) for (const line of more(indent)) if ((s += " " + stripComment(line)).endsWith("]")) break;
      // Never closed: not a list, so no form reads it as one.
      return s.endsWith("]") ? splitFlow(s.slice(1, -1)).map(unquote) : s;
    }
    if (q === "{") return {};
    return [stripComment(raw), ...[...more(indent)].map(stripComment)].filter(Boolean).join(" ");
  };

  const text = (indent: number, folded: boolean): string => {
    const body: string[] = [];
    let at = -1;
    while (i < lines.length && (lines[i].text.trim() === "" || lines[i].indent > indent)) {
      if (at < 0 && lines[i].text.trim() !== "") at = lines[i].indent;
      body.push(lines[i].text.slice(Math.max(at, 0)));
      i++;
    }
    while (body.length && body[body.length - 1].trim() === "") body.pop();
    return folded ? body.join("\n").replace(/([^\n])\n(?=[^\n])/g, "$1 ") : body.join("\n");
  };

  try {
    return block(0);
  } catch {
    return null;
  }
}

/** `key: value` (the key plain or quoted) as [key, the value's text], or null. One pass over the line. */
function key(line: string): [string, string] | null {
  let name: string;
  let rest: string;
  if (line[0] === '"' || line[0] === "'") {
    const end = closeQuote(line, line[0]);
    if (end < 0) return null;
    name = unquote(line.slice(0, end + 1));
    rest = line.slice(end + 1).trimStart();
    if (rest[0] !== ":") return null;
    rest = rest.slice(1);
  } else {
    if (/^[#[{|>&*!%@`]/.test(line) || /^-(\s|$)/.test(line)) return null;
    let at = -1;
    for (let j = 0; j < line.length; j++) {
      if (line[j] === "#" && j > 0 && /\s/.test(line[j - 1])) return null;
      if (line[j] === ":" && (j + 1 === line.length || line[j + 1] === " " || line[j + 1] === "\t")) {
        at = j;
        break;
      }
    }
    if (at <= 0) return null;
    name = line.slice(0, at).trim();
    rest = line.slice(at + 1);
  }
  if (rest && !/^\s/.test(rest)) return null;
  return [name, rest.trim()];
}

/** Where the quoted scalar opening `s` ends (its closing quote's index), or -1 when it doesn't on this text. */
function closeQuote(s: string, q: string): number {
  for (let j = 1; j < s.length; j++) {
    if (q === '"' && s[j] === "\\") j++;
    else if (s[j] === q) {
      if (q === "'" && s[j + 1] === "'") j++;
      else return j;
    }
  }
  return -1;
}

/** A plain value ends at ` #`; one that starts with `#` is a comment. */
function stripComment(raw: string): string {
  const t = raw.trim();
  if (t.startsWith("#")) return "";
  const at = t.search(/\s#/);
  return (at < 0 ? t : t.slice(0, at)).trim();
}

function splitFlow(s: string): string[] {
  const out: string[] = [];
  let cur = "";
  let quote = "";
  for (const ch of s) {
    if (quote) {
      if (ch === quote) quote = "";
    } else if (ch === '"' || ch === "'") quote = ch;
    else if (ch === ",") {
      out.push(cur.trim());
      cur = "";
      continue;
    }
    cur += ch;
  }
  if (cur.trim()) out.push(cur.trim());
  return out.filter(Boolean);
}

const ESCAPES: Record<string, string> = { n: "\n", t: "\t", r: "\r", "0": "\0", "/": "/", "\\": "\\", '"': '"', " ": " " };

function unquote(s: string): string {
  const t = s.trim();
  if (/^'.*'$/s.test(t)) return t.slice(1, -1).replace(/''/g, "'");
  if (/^".*"$/s.test(t))
    return t.slice(1, -1).replace(/\\(x[0-9a-fA-F]{2}|u[0-9a-fA-F]{4}|U[0-9a-fA-F]{8}|.)/g, (all, c: string) => {
      if (c.length > 1) {
        const code = parseInt(c.slice(1), 16);
        return code <= 0x10ffff ? String.fromCodePoint(code) : all;
      }
      return ESCAPES[c] ?? all;
    });
  return t;
}

function str(v: unknown): string {
  return typeof v === "string" ? v.trim() : "";
}

/** Labels as a list or a comma-separated string, either way. */
function list(v: unknown): string[] {
  const parts = Array.isArray(v) ? v.map(str) : typeof v === "string" ? v.split(",").map(unquote) : [];
  return [...new Set(parts.map((s) => s.trim()).filter(Boolean))];
}

function fileName(path: string) {
  return path.split("/").pop()!.replace(/\.(md|ya?ml)$/i, "");
}

function isObject(v: unknown): v is { [key: string]: Yaml } {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}
