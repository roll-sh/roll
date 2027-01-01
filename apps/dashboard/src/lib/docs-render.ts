import { DOC_PAGES } from "./docs";
import type { Findable } from "./docs-search";
import { docBody } from "./docs-text";
import { inlineText, parseMarkdown, type Block, type Inline } from "./markdown";
import { readmeCode } from "./readme-code";

/** A docs page as HTML, on the server: the same Markdown as its `.md`, with an anchor on every heading and its code lit up. */

export interface Heading {
  id: string;
  text: string;
  /** 2 or 3: what the contents beside a page list. */
  level: number;
}
export interface DocHtml {
  html: string;
  contents: Heading[];
}

const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/** A heading's anchor: its words in lowercase with dashes, as GitHub makes them. A second one of the same name gets a number. */
export function anchors(blocks: Block[]): Map<Block, Heading> {
  const seen = new Map<string, number>();
  const out = new Map<Block, Heading>();
  for (const b of blocks) {
    if (b.t !== "h") continue;
    const text = inlineText(b.c);
    const slug = text.toLowerCase().replace(/[^\p{L}\p{N}\s-]/gu, "").trim().replace(/\s+/g, "-");
    const n = seen.get(slug) ?? 0;
    seen.set(slug, n + 1);
    out.set(b, { id: n ? `${slug}-${n}` : slug, text, level: b.level });
  }
  return out;
}

function inline(c: Inline[]): string {
  return c
    .map((i) => {
      if (i.t === "text") return esc(i.v);
      // A short one stays on one line: a browser would break it after the dashes of an option.
      if (i.t === "code") return `<code${i.v.length <= 30 ? ' class="docs-short"' : ""}>${esc(i.v)}</code>`;
      if (i.t === "strong" || i.t === "em" || i.t === "del" || i.t === "sub") return `<${i.t}>${inline(i.c)}</${i.t}>`;
      if (i.t === "br") return "<br>";
      if (i.t === "img") return esc(i.alt);
      return `<a href="${esc(i.href)}"${i.href.startsWith("http") ? ' target="_blank" rel="noreferrer"' : ""}>${inline(i.c)}</a>`;
    })
    .join("");
}

function block(b: Block, heads: Map<Block, Heading>): string {
  if (b.t === "p") return `<p>${inline(b.c)}</p>`;
  if (b.t === "h") {
    const { id } = heads.get(b)!;
    return `<h${b.level} id="${esc(id)}"><a class="docs-anchor" href="#${esc(id)}">${inline(b.c)}</a></h${b.level}>`;
  }
  if (b.t === "code") return `<pre><code${b.lang ? ` class="language-${esc(b.lang)}"` : ""}>${esc(b.v)}</code></pre>`;
  if (b.t === "quote") return `<div class="docs-note" role="note">${b.c.map((x) => block(x, heads)).join("")}</div>`;
  if (b.t === "list") {
    const tag = b.ordered ? "ol" : "ul";
    return `<${tag}>${b.items.map((i) => `<li>${inline(i)}</li>`).join("")}</${tag}>`;
  }
  if (b.t === "table") {
    const row = (cells: Inline[][], tag: string) => `<tr>${cells.map((c) => `<${tag}${tag === "th" ? ' scope="col"' : ""}>${inline(c)}</${tag}>`).join("")}</tr>`;
    return `<div class="docs-table" role="region" aria-label="Table" tabindex="0"><table><thead>${row(b.head, "th")}</thead><tbody>${b.rows.map((r) => row(r, "td")).join("")}</tbody></table></div>`;
  }
  if (b.t === "details") return `<details><summary>${inline(b.summary)}</summary>${b.c.map((x) => block(x, heads)).join("")}</details>`;
  return "<hr>";
}

const done = new Map<string, Promise<DocHtml>>();

async function render(path: string): Promise<DocHtml> {
  const blocks = parseMarkdown(docBody(path));
  const heads = anchors(blocks);
  const html = await readmeCode(blocks.map((b) => block(b, heads)).join("\n"));
  return { html, contents: [...heads.values()].filter((h) => h.level <= 3) };
}

/** A page's HTML, made once. */
export function docHtml(path: string): Promise<DocHtml> {
  let made = done.get(path);
  if (!made) {
    made = render(path);
    made.catch(() => done.delete(path));
    done.set(path, made);
  }
  return made;
}

const said = (b: Block): string => {
  if (b.t === "p") return inlineText(b.c);
  if (b.t === "code") return b.v;
  if (b.t === "quote" || b.t === "details") return b.c.map(said).join(" ");
  if (b.t === "list") return b.items.map(inlineText).join(" ");
  if (b.t === "table") return [b.head, ...b.rows].map((r) => r.map(inlineText).join(" ")).join(" ");
  return "";
};

/** Everything the search looks through: a guide's whole text, and of a command what it does and its options' names. */
export function findable(): Findable[] {
  return DOC_PAGES.flatMap((p) => {
    const blocks = parseMarkdown(docBody(p.path));
    const heads = anchors(blocks);
    const at = { path: p.path, page: p.title, section: p.section };
    const all: Findable[] = [{ ...at, text: p.description }];
    for (const b of blocks) {
      const h = heads.get(b);
      if (h) all.push({ ...at, heading: h.text, id: h.id, text: "" });
      else all.at(-1)!.text += ` ${said(b)}`;
    }
    const most = p.path.startsWith("/docs/cli/") ? 260 : 1500;
    return all.map((f) => ({ ...f, text: f.text.replace(/\s+/g, " ").trim().slice(0, most) }));
  });
}
