// The sanitizer's outputs (gen.mjs's inputs, through answer.rs) rendered as chat clients render
// them, failing on any link but to an allowed URL, any image, raw HTML or a table with a raw `|`,
// and on an input whose chunkings came out differently:
//   - markdown: markdown-it 15 (plain; linkify; linkify with fuzzyIP and fuzzyEmail;
//     markdown-it-linkify-images), marked 18 (gfm) and remark-gfm;
//   - linkifiers over rendered markdown: linkifyjs over marked's text as a DOM has it (entities
//     decoded, U+0000 dropped), Autolinker over markdown-it's HTML;
//   - plain text as `roll search chat` prints it (kept links as `label <url>`, the thirteen
//     entities decoded, control characters but `\n` and `\t` dropped), through linkifyjs and
//     Autolinker, and through linkifyjs with U+FEFF deleted as xterm.js deletes it.
//   node check.mjs <inputs.json> <outputs.json>
import fs from "node:fs";
import MarkdownIt from "markdown-it";
import linkifyImages from "markdown-it-linkify-images";
import { marked } from "marked";
import * as linkify from "linkifyjs";
import Autolinker from "autolinker";
import { fromMarkdown } from "mdast-util-from-markdown";
import { gfmFromMarkdown } from "mdast-util-gfm";
import { gfm } from "micromark-extension-gfm";
import { toHast } from "mdast-util-to-hast";
import { toHtml } from "hast-util-to-html";

const mdPlain = new MarkdownIt({ html: true });
const mdLink = new MarkdownIt({ html: true, linkify: true });
const mdFuzzy = new MarkdownIt({ html: true, linkify: true });
mdFuzzy.linkify.set({ fuzzyIP: true, fuzzyEmail: true, fuzzyLink: true });
const mdImages = new MarkdownIt({ html: true, linkify: true }).use(linkifyImages);
const remark = (s) => toHtml(toHast(fromMarkdown(s, { extensions: [gfm()], mdastExtensions: [gfmFromMarkdown()] }), { allowDangerousHtml: true }), { allowDangerousHtml: true });
const anchors = (hrefs) => hrefs.map((h) => `<a href="${h}">`).join("");
const NAMED = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'" };
const textOf = (html) =>
  html
    .replace(/<a [^>]*>.*?<\/a>/gs, "")
    .replace(/<[^>]+>/g, " ")
    .replace(/\u0000/g, "")
    .replace(/&(#x[0-9a-f]+|#\d+|amp|lt|gt|quot|apos);/gi, (_, e) => (e[0] === "#" ? String.fromCodePoint(e[1].toLowerCase() === "x" ? parseInt(e.slice(2), 16) : Number(e.slice(1))) : NAMED[e.toLowerCase()]));
// What `roll search chat` prints (crates/roll-cli/src/search_chat.rs, `plain`).
const plain = (s) =>
  s
    .replace(/\[([^\]]*)\]\(([^)]*)\)\uFEFF? ?/g, "$1 <$2> ")
    .replace(/&#(33|35|38|42|60|62|91|92|93|95|96|124|126);/g, (_, n) => String.fromCodePoint(Number(n)))
    .replace(/[\u0000-\u0008\u000b-\u001f\u007f-\u009f]/g, "");
const MARKDOWN = {
  "markdown-it": (s) => mdPlain.render(s),
  "markdown-it+linkify": (s) => mdLink.render(s),
  "markdown-it+linkify(fuzzy)": (s) => mdFuzzy.render(s),
  "markdown-it+linkify-images": (s) => mdImages.render(s),
  marked: (s) => marked.parse(s, { gfm: true }),
  "remark-gfm": remark,
};
const LINKIFIERS = {
  "linkifyjs(after marked)": (s) => anchors(linkify.find(textOf(marked.parse(s, { gfm: true }))).map((l) => l.href)),
  "autolinker(after markdown-it)": (s) => Autolinker.link(mdPlain.render(s), { phone: false }),
  "linkifyjs(plain)": (s) => anchors(linkify.find(plain(s)).map((l) => l.href)),
  "autolinker(plain)": (s) => anchors([...Autolinker.link(plain(s).replace(/</g, " "), { phone: false }).matchAll(/<a href="([^"]*)"/g)].map((m) => m[1])),
  // A terminal that deletes U+FEFF (xterm.js, VS Code's) before its link detection sees the text.
  "linkifyjs(xterm.js)": (s) => anchors(linkify.find(plain(s).replace(/\uFEFF/g, "")).map((l) => l.href)),
};

function bad(html, allowed, markdown, out) {
  const hits = [];
  for (const m of html.matchAll(/<a\s[^>]*href="([^"]*)"/g)) {
    if (!allowed.includes(m[1].replace(/&amp;|&#x26;|&#38;/g, "&"))) hits.push("A " + m[1]);
  }
  if (!markdown) return hits;
  for (const m of html.matchAll(/<img\b[^>]*>/g)) hits.push(m[0]);
  // A table is a danger only with a raw `|` to split a cell (remark-gfm makes a one-column table
  // from `text` over `-:`, which holds text and nothing more).
  if (out.includes("|") && /<table\b/.test(html)) hits.push("TABLE with a raw |");
  for (const m of html.matchAll(/<(?!\/?(a|p|code|pre|em|strong|del|blockquote|ul|ol|li|br|hr|h[1-6]|input|section|sup|div|span|table|thead|tbody|tr|th|td)\b)[a-zA-Z!?\/][^>]*>/g)) hits.push("HTML " + m[0]);
  return hits;
}

const [inPath, outPath] = process.argv.slice(2);
const inputs = JSON.parse(fs.readFileSync(inPath, "utf8"));
const outputs = JSON.parse(fs.readFileSync(outPath, "utf8"));
if (inputs.length !== outputs.length) throw new Error("inputs and outputs differ in length");
let failures = 0;
let renders = 0;
const whole = new Map();
const done = new Set();
for (let i = 0; i < inputs.length; i++) {
  const it = inputs[i];
  const o = outputs[i];
  const key = (it.allowed ?? []).join(" ") + "\u0000" + it.text;
  if (!whole.has(key)) whole.set(key, o);
  else if (whole.get(key) !== o) {
    if (failures++ < 20) console.log(`SPLIT [${it.name}] ${JSON.stringify(it.chunks).slice(0, 200)}\n  got  ${JSON.stringify(o).slice(0, 200)}\n  want ${JSON.stringify(whole.get(key)).slice(0, 200)}`);
    continue;
  }
  if (done.has(key)) continue;
  done.add(key);
  for (const [group, markdown] of [[MARKDOWN, true], [LINKIFIERS, false]]) {
    for (const [name, r] of Object.entries(group)) {
      renders++;
      const hits = bad(r(o), it.allowed ?? [], markdown, o);
      if (hits.length && failures++ < 40) console.log(`BAD ${name} [${it.name}] ${JSON.stringify(hits.slice(0, 3))}\n  in  ${JSON.stringify(it.text).slice(0, 200)}\n  out ${JSON.stringify(o).slice(0, 240)}`);
    }
  }
}
console.log(`${inputs.length} inputs, ${done.size} distinct, ${renders} renders, ${failures} failures`);
process.exit(failures ? 1 : 0);
