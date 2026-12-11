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
 * every `.md`, `.yml` and `.yaml` file in `.github/ISSUE_TEMPLATE/` (by file name; `config.yml`
 * isn't one), or else one `ISSUE_TEMPLATE.md` in `.github/`, the root or `docs/`. Names match in
 * any case. Nothing to read, or a read that fails, is no templates: a new issue then starts blank.
 */
export async function loadIssueTemplates(repo: string, rev: string, read: Read = codeApi): Promise<IssueTemplate[]> {
  const { tree, text, single } = files(repo, rev, read);
  const github = await tree(".github");
  const dir = github?.entries.find((e) => e.kind === "dir" && e.name.toLowerCase() === "issue_template");
  if (dir) {
    const listed = ((await tree(dir.path))?.entries ?? [])
      .filter((e) => e.kind === "file" && /\.(md|ya?ml)$/i.test(e.name) && !/^config\.ya?ml$/i.test(e.name) && (e.size ?? 0) <= MAX_BYTES)
      .sort((a, b) => a.name.localeCompare(b.name))
      .slice(0, MAX_TEMPLATES);
    const texts = await Promise.all(listed.map(async (f) => ({ path: f.path, text: await text(f.path) })));
    const out: IssueTemplate[] = [];
    for (const f of texts) {
      if (f.text == null) continue;
      const t = /\.md$/i.test(f.path) ? fromMarkdown(f.path, f.text) : fromForm(f.path, f.text);
      if (t) out.push(t);
    }
    if (out.length) return out;
  }
  const one = await single("issue_template.md", github);
  return one ? [fromMarkdown(one.path, one.text)] : [];
}

/**
 * The repo's pull request template on `rev`: `PULL_REQUEST_TEMPLATE.md` in `.github/`, the root or
 * `docs/`, any case (GitHub's places; the several in `.github/PULL_REQUEST_TEMPLATE/` it only
 * offers by a link's query, so they aren't read). Null when there's none.
 */
export async function loadPullRequestTemplate(repo: string, rev: string, read: Read = codeApi): Promise<string | null> {
  return (await files(repo, rev, read).single("pull_request_template.md"))?.text ?? null;
}

/** A Markdown template: front matter (`name`, `about`, `title`, `labels`) and the body after it. */
export function fromMarkdown(path: string, text: string): IssueTemplate {
  const m = /^---[ \t]*\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)/.exec(text);
  const meta = m ? yaml(m[1]) : null;
  const doc = isObject(meta) ? meta : {};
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
 * heading each with the field's starting value under it (a checkbox list as `- [ ]` lines), so the
 * person fills in the same sections. Markdown blocks are the form's own words and aren't in an
 * issue. A file that isn't a form is no template.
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
    const value =
      field.type === "checkboxes"
        ? (Array.isArray(a.options) ? a.options : []).map((o) => `- [ ] ${isObject(o) ? str(o.label) : str(o)}`).join("\n")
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
 * scalars, `|` and `>` blocks, inline `[a, b]` lists and comments. Anchors, tags and multi-document
 * files aren't (a template has no use for them); what it can't read comes back as plain text or
 * is left out, never an error.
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

  const block = (indent: number): Yaml => {
    skip();
    if (i >= lines.length || lines[i].indent < indent) return "";
    const at = lines[i].indent;
    return /^-(\s|$)/.test(lines[i].text.trim()) ? sequence(at) : mapping(at);
  };

  const sequence = (indent: number): Yaml[] => {
    const out: Yaml[] = [];
    for (skip(); i < lines.length && lines[i].indent === indent && /^-(\s|$)/.test(lines[i].text.trim()); skip()) {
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
        out.push(scalar(inner));
      }
    }
    return out;
  };

  const mapping = (indent: number): { [key: string]: Yaml } => {
    const out: { [key: string]: Yaml } = {};
    for (skip(); i < lines.length && lines[i].indent === indent; skip()) {
      const kv = key(lines[i].text.trim());
      if (!kv) {
        i++;
        continue;
      }
      i++;
      const [name, raw] = kv;
      const value = stripComment(raw);
      if (/^[|>][-+0-9]*$/.test(value)) out[name] = text(indent, value[0] === ">");
      else if (value) out[name] = scalar(value);
      else {
        skip();
        // A sequence may sit at its key's own indent.
        const next = lines[i];
        out[name] = next && (next.indent > indent || (next.indent === indent && /^-(\s|$)/.test(next.text.trim()))) ? block(next.indent) : "";
      }
    }
    return out;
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

/** `key: value` (the key plain or quoted), or null. */
function key(line: string): [string, string] | null {
  const m = /^(?:"((?:[^"\\]|\\.)*)"|'((?:[^']|'')*)'|([^\s#'"\-[{][^:#]*?|-[^\s:#][^:#]*?))\s*:(?:\s+(.*))?$/.exec(line);
  if (!m) return null;
  return [m[1] ?? m[2]?.replace(/''/g, "'") ?? m[3].trim(), m[4] ?? ""];
}

function scalar(raw: string): Yaml {
  const v = stripComment(raw);
  if (v.startsWith("[") && v.endsWith("]")) return splitFlow(v.slice(1, -1)).map((s) => unquote(s));
  if (v.startsWith("{")) return {};
  return unquote(v);
}

/** A plain value ends at ` #`; a quoted one is kept whole. */
function stripComment(raw: string): string {
  const t = raw.trim();
  if (t.startsWith('"') || t.startsWith("'")) return t;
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

function unquote(s: string): string {
  const t = s.trim();
  if (/^'.*'$/s.test(t)) return t.slice(1, -1).replace(/''/g, "'");
  if (/^".*"$/s.test(t)) return t.slice(1, -1).replace(/\\(["\\nt])/g, (_, c: string) => (c === "n" ? "\n" : c === "t" ? "\t" : c));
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
