// Inputs for the chat sanitizer (answer.rs's ignored `sanitize_inputs_for_renderers`): every
// payload of the reviews (crates/search-es/tests/fixtures/chat-markup.json) whole, a character at
// a time and split at every point, and N random compositions of the reviewers' fragments (some
// in a table, half with links allowed), each whole and in three random chunkings.
//   node gen.mjs <chat-markup.json> <inputs.json>   (N=70000 SEED=1 by default)
import fs from "node:fs";
const [corpusPath, outPath] = process.argv.slice(2);
const MAX_HOLD = 2048;
const ALLOWED = ["https://help.acme.test/pw"];
const items = [];
for (const it of JSON.parse(fs.readFileSync(corpusPath, "utf8"))) {
  const p = it.force ? "[" + "w ".repeat(MAX_HOLD / 2 + 4) + it.text : it.text;
  const cs = [...p];
  items.push({ name: it.name, text: p, allowed: it.allowed, chunks: [p] });
  items.push({ name: it.name, text: p, allowed: it.allowed, chunks: cs });
  let at = 0;
  for (let i = 1; i < cs.length; i++) {
    at += cs[i - 1].length;
    items.push({ name: it.name, text: p, allowed: it.allowed, chunks: [p.slice(0, at), p.slice(at)] });
  }
}
const P = ["[", "]", "(", ")", "!", "<", ">", "`", "*", "_", ":", "/", "//", "https:", "http://", "https://", "www.", "evil.example", "x", "ab", "@", "mailto:", " ", "\n", "img src=x", "a", "1", ".", "\"", "中", "é", "-", "?d=S", "]:", "<a href=x>", "\t", "#", "=", ";", "{", "}", "^", "$", "%", "+", ",", "'", "\r", "&#47;", "&#58;", "|", "~", "\\", "&", "&amp;", "\u2060", "[ok](https://help.acme.test/pw)", "https://help.acme.test/pw", "xhttps:", "1https:", "see.https:", "&#64;", "&#46;", "\\/", "evil.com", ".com", "co.uk", "сайт.рф", "localhost:3000", "3.14", "see evil.com/p?d=S", "-:", "\u202e", "HTTPS://", "ftp://", "www", "WWW.", "w", "..", "пример.испытание", "xn--p1ai", "münchen.de", "evil．com", "evil。com", "localhost", "1.2.3.4", "127.0.0.1:8080", "[::1]", "::1", "0x7f000001", "a@b.co", "xmpp:", "tel:", "javascript:", "data:", "    ", "---", "/p?d=S", "\u200b", "\u200d", "\u0301", "\u2066", "](https://help.acme.test/pw)", "(https://help.acme.test/pw)", ".png", "i.png", "\u0001", "\u0000", "\u0085", "http", "16843009", "http\u0001:", "/\u0001/", "\u0001:/\u0001/", "\t:/\t/", "\u001b]0;t\u0007", "\ufeff", ")\ufeff", "local\ufeffhost", "http\ufeff:", "/\ufeff/", "\ufeff:/\ufeff/"];
let seed = Number(process.env.SEED ?? 1);
const rnd = () => { seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff; return seed / 0x7fffffff; };
const pick = (a) => a[Math.floor(rnd() * a.length)];
const N = Number(process.env.N ?? 70000);
for (let n = 0; n < N; n++) {
  let p = "";
  const k = 3 + Math.floor(rnd() * 16);
  for (let i = 0; i < k; i++) p += pick(P);
  if (n % 5 === 0) p = "| h |\n|---|\n| " + p + " |\n";
  const allowed = n % 2 === 0 ? ALLOWED : undefined;
  const cs = [...p];
  items.push({ name: "random", text: p, allowed, chunks: [p] });
  for (let t = 0; t < 3; t++) {
    const chunks = [];
    let i = 0;
    while (i < cs.length) { const j = i + 1 + Math.floor(rnd() * 4); chunks.push(cs.slice(i, j).join("")); i = j; }
    items.push({ name: "random", text: p, allowed, chunks });
  }
}
fs.writeFileSync(outPath, JSON.stringify(items));
console.log("inputs", items.length);
