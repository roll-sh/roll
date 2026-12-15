/**
 * A README's code blocks, from the API's sanitized HTML: each highlighted by its fence's language
 * (shiki's classes, as a file's view) and given a copy button. The blocks' text is all this reads
 * and writes back (escaped again), so what the API sanitized stays sanitized.
 */
import { highlightFile, HIGHLIGHT_MAX_BYTES, languageFor, type Token } from "./highlight";

const BLOCK = /<pre(?: lang="[^"]*")?><code(?: class="([^"]*)")?>([^<]*)<\/code><\/pre>/g;
/** Blocks highlighted at most (a long tutorial's first ones; the rest stay plain). */
const MAX_BLOCKS = 60;
const COPY_ICON =
  '<svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>';

const escape = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

/** HTML text back to what it says (what a serializer escapes, and numeric references). */
export function unescape(s: string): string {
  return s.replace(/&(amp|lt|gt|quot|nbsp|#\d+|#x[\da-f]+);/gi, (_, e: string) => {
    const k = e.toLowerCase();
    if (k === "amp") return "&";
    if (k === "lt") return "<";
    if (k === "gt") return ">";
    if (k === "quot") return '"';
    if (k === "nbsp") return " ";
    const n = k.startsWith("#x") ? parseInt(k.slice(2), 16) : parseInt(k.slice(1), 10);
    return n > 0 && n <= 0x10ffff ? String.fromCodePoint(n) : "�";
  });
}

const tokensHtml = (lines: Token[][]) => lines.map((l) => l.map((t) => (t.c ? `<span class="${t.c}">${escape(t.t)}</span>` : escape(t.t))).join("")).join("\n");

/**
 * Done ones, by a hash of their HTML and checked against it whole (the server renders a public
 * README on every visit, for every viewer: a hit is only ever the same HTML's own result), oldest
 * first out past `DONE_CHARS` in all.
 */
const done = new Map<string, { html: string; out: string }>();
const DONE_CHARS = 8_000_000;
let held = 0;
function key(html: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < html.length; i++) h = Math.imul(h ^ html.charCodeAt(i), 0x01000193);
  return `${html.length}:${(h >>> 0).toString(36)}`;
}

export async function readmeCode(html: string): Promise<string> {
  if (!html.includes("<pre")) return html;
  const k = key(html);
  const hit = done.get(k);
  if (hit && hit.html === html) return hit.out;
  const out = await lightUp(html);
  const size = html.length + out.length;
  if (size <= DONE_CHARS / 4) {
    // What's there now (another render may have put it there while this one worked).
    const was = done.get(k);
    if (was) held -= was.html.length + was.out.length;
    done.delete(k);
    done.set(k, { html, out });
    held += size;
    for (const [old, v] of done) {
      if (held <= DONE_CHARS) break;
      done.delete(old);
      held -= v.html.length + v.out.length;
    }
  }
  return out;
}

async function lightUp(html: string): Promise<string> {
  const blocks = [...html.matchAll(BLOCK)];
  const lit = await Promise.all(
    blocks.map(async (m, i) => {
      const fence = /(?:^|\s)language-([\w+#.-]+)/.exec(m[1] ?? "")?.[1]?.toLowerCase();
      const text = unescape(m[2]);
      const lang = fence && i < MAX_BLOCKS && text.length <= HIGHLIGHT_MAX_BYTES ? languageFor(`x.${fence}`) : null;
      const tokens = lang ? (await highlightFile(text.replace(/\n$/, ""), lang))?.tokens : null;
      return tokens ? `${tokensHtml(tokens)}\n` : m[2];
    }),
  );
  let out = "";
  let last = 0;
  blocks.forEach((m, i) => {
    out += html.slice(last, m.index);
    const cls = m[1] ? ` class="${m[1]}"` : "";
    out += `<div class="md-code"><pre><code${cls}>${lit[i]}</code></pre><button type="button" class="md-copy" aria-label="Copy the code" title="Copy">${COPY_ICON}</button></div>`;
    last = m.index + m[0].length;
  });
  return out + html.slice(last);
}
