// roll previews' session recorder (docs/previews.md, "Feedback on the preview page"): what a note's
// reviewer's page looked like and what they did on it in about the minute before the note. One
// function, put into the feedback button's script where roll keeps recordings; nothing leaves
// the page until a note is sent with it.
//
// It keeps one full snapshot of the DOM, then its mutations, scrolls, pointer moves, clicks and
// viewport changes, in two segments that each start with a snapshot: a new one starts every 30 s
// of activity (or when the current one is big), and the one before the last is dropped.
//
// What a person typed is never kept: an input's, a textarea's and an editable region's value is
// dots, a select's options and anything under [data-roll-mask] too, and a password field's value
// is never kept, not even its length (it's read only to keep it out of a line: below). No
// <script> or <noscript>, no event handler, no javascript: URL, and none of roll's own toolbar
// (`skip`, its host element).
//
// The page's uncaught errors and rejected promises go in too (`{k: "error"}`: the message, on one
// line, cut to LINE_MAX characters; roll masks the preview's values in it and cuts it to a note's
// 200), so a replay's timeline shows them at their moment; at most ERRORS_SEG a segment, one again
// the same as the last only after a second. Neither these nor the console's lines (below) carry
// what a person typed: a field's value typed into (the last TYPED_MAX fields; a password field's
// too, read only to be compared, never kept) and the text in a [data-roll-mask] region (its first
// MASKED_TEXTS text nodes) are dots wherever a line holds one of 3 characters or more, and an
// argument that is one of them, however short, is dots too.
// Where the page's sessions are kept for its team (`logs`), its `console.error` and
// `console.warn` too (`{k: "console"}`, LogRocket's console tab): those two are wrapped (the
// page's own call first, as it was; devtools names this file as their caller), their arguments
// said as one line the same way (an object as `{…}`, never read into), at most CONSOLE_SEG a
// segment; put back when it stops. Nothing else of the page's is wrapped for it (`fetch`: roll's
// proxy says what its requests were, and the browser how long each took: below). And where the
// page is (`{k: "nav"}`, its path, never its query): at each segment's start and when its address
// changes.
// There too, every request the page made as its browser timed it (`{k: "res"}`, Resource Timing:
// a browser's network tab), its own origin's and other hosts': its own origin's as its path,
// another's as its origin and path, never a query, a fragment, a header or a body, and what its
// person typed dots in it as in a line; a host not the preview's has each segment of its path that
// looks like a credential as `…` (`withoutCredentials`, recording.rs `without_credentials`'s
// rule). What made it, its status and transfer size where the browser says, and its phases where
// the browser gives them (`p`, each [from, ms] after its start: redirect, DNS, connect, TLS,
// request to first byte, download). Another host's without `Timing-Allow-Origin` comes with them
// zeroed and goes without any: none is made up. At most RES_SEG a segment and RES_BYTES of them;
// past either the oldest go, counted (`res_dropped`). roll's proxy names each answer it served by
// its line's id (`Server-Timing: roll;desc="<id>"`, readable from the preview's other hosts by
// their `Timing-Allow-Origin`): kept as `r`, it's how roll joins the request to its line
// (recording.rs, `session_log`), and what says a host is one of the preview's.
//
// A click, typing into a field and Enter, Escape or Tab name their element by a stable selector
// (`selectorOf`) so a flow can do the same again (docs/previews.md, "Flows"): which field was
// typed into, never what.
//
// Styles go in the recording itself, so a replay needs nothing from the preview (asleep, deleted,
// private) and loads no stylesheet or font: every stylesheet is its rules as text (another host's
// fetched where it allows it), with its imports in place and its relative URLs made whole. A font
// of a family the page loaded stays a URL, made whole, when it's this page's own origin's (roll
// reads and keeps those itself, once a preview) or another host's the recorder can't read or is
// past its budget (roll keeps it: from the preview's own host, or fetched from another site's
// https: URL when the recording is kept); another host's it can read within budget is a data: URL. The budgets, inside the recording's 2 MiB: CSS
// 256 KiB a stylesheet and 384 KiB a snapshot, data: fonts 96 KiB each and 256 KiB in all (as
// base64, about a third more), a
// snapshot with all of it 1.25 MiB, and 640 KiB of events a segment. A sheet whose rules change
// through the CSS object model (a styled-components or Emotion app's `insertRule`) is sent again,
// whole, half a second after at most (at once when a note takes the recording), and so is one
// whose rule's declaration changes through `setProperty`, `removeProperty` or `cssText` (Chromium's
// `rule.style.color =` is a named property of each declaration, with no setter to wrap: the sheet's
// next change or snapshot has it). `document.adoptedStyleSheets` are `<style>`s after everything
// else under `<html>`.
//
// An open shadow root is a node of its own under its host (`r: 1`), with its DOM, its `<style>`s
// and its adopted sheets (`<style>`s last in it; a sheet many roots adopt has its text once, the
// others name that copy), heard by the same observer; one attached later
// (`attachShadow`, wrapped) is sent at the next flush. Masking crosses into it: a region's host
// masks what's in its shadow root, and a node slotted into a masked region is masked. A closed
// shadow root isn't recorded: keeping it would hand it to whatever the page put on the builtins
// the recorder would keep it in, and the component said nothing outside it sees in (roll's own
// toolbar is one). Not past SHADOW_DEPTH roots deep.
//
// A same-origin frame's document is a node of its own under its `<iframe>` (`d: 1`), recorded as
// the page's is (its DOM, styles, adopted sheets, mutations, scrolls and pointer, masking from
// the frame's own ancestors on), and sent again when the frame loads another; it counts as a root
// for SHADOW_DEPTH. Another origin's frame can't be read: an empty box, said to be one
// (`data-roll-frame="other"`). A `<canvas>` is an empty box unless the project records canvases
// (`canvas`, its `replay_canvas`; off by default: a signature pad or a chart of someone's data is
// theirs), then a small picture of what it draws (`{k: "canvas"}`, WebP or JPEG, CANVAS_SIDE px a
// side at most): when it changes, once a CANVAS_MS at most, within CANVAS_SEG bytes a segment;
// never one in a masked region, nor one another origin's pictures tainted.
(skip, canvas, logs) => {
  const MAX = 2 << 20, SNAP_MAX = 1280 << 10, SEG_MAX = 640 << 10, SEG_MS = 30000, PAST_MS = 60000, ATTR_MAX = 16 << 10, SHADOW_DEPTH = 16;
  const CSS_MAX = 256 << 10, CSS_ALL = 384 << 10, FONT_MAX = 96 << 10, FONTS_MAX = 256 << 10, FONT_WAIT = 3000;
  const CANVAS_MS = 1000, CANVAS_SIDE = 480, CANVAS_FRAME = 48 << 10, CANVAS_SEG = 192 << 10, CANVAS_TICK = 16;
  const SVG = "http://www.w3.org/2000/svg";
  const enc = new TextEncoder();
  const bytes = (s) => enc.encode(s).length;
  // The page's own clock (from its navigation), so a request its browser timed before this ran
  // (the page's load) has its place on it too.
  const now = () => Math.round(performance.now());
  const ids = new WeakMap();
  let next = 1;
  const idOf = (n) => {
    let i = ids.get(n);
    if (!i) ids.set(n, (i = next++));
    return i;
  };
  // Inputs that are password fields, or ever were (a "show password" switch makes one `text`).
  const secret = new WeakSet();
  const password = (el) => {
    if (secret.has(el)) return true;
    if ((el.getAttribute("type") || "").trim().toLowerCase() !== "password") return false;
    secret.add(el);
    return true;
  };
  const dots = (n) => "•".repeat(Math.min(n, 64));
  const mask = (s) => s.replace(/\S/g, "•");
  const runs = (v) => /^(javascript:|vbscript:|data:text\/html)/i.test(v.replace(/[\u0000- ]/g, ""));
  const region = (el) => el.hasAttribute("data-roll-mask") || (el.hasAttribute("contenteditable") && el.getAttribute("contenteditable").trim().toLowerCase() !== "false") || el.localName === "textarea" || el.localName === "select";
  // A node's parent, a shadow root's being its host and a frame's document its `<iframe>`.
  const parentOf = (n) => n.parentNode || (n.nodeType === 11 && n.host) || (n.nodeType === 9 && n !== document && n.defaultView && n.defaultView.frameElement) || null;
  // Whether `n` is in the page: in its document, or in a frame's that's in it.
  const connected = (n) => {
    for (let e = n; e; e = parentOf(e)) if (e === document) return true;
    return false;
  };
  // How many shadow roots and frames' documents `n` is in.
  const depthOf = (n) => {
    let d = 0;
    for (let r = n.getRootNode(); r !== document; d++) {
      const up = r.nodeType === 11 ? r.host : r.defaultView && r.defaultView.frameElement;
      if (!up) break;
      r = up.getRootNode();
    }
    return d;
  };
  // A frame's document, when it's this origin's (another's is null, or throws).
  const frameDoc = (el) => {
    try {
      const d = el.contentDocument;
      return d && d.documentElement && d.defaultView ? d : null;
    } catch {
      return null;
    }
  };
  // Whether text in `n` is masked: by an element it's in, across shadow roots, or by the slot it
  // shows in. One walk up the composed tree (a slotted node's slot, not its parent: the host is
  // above the slot anyway), so slots nested in slots cost their depth, not twice that each level.
  // Whether `node` is left out, by its ancestors.
  const hidden = (n) => {
    for (let e = n; e; e = e.assignedSlot || parentOf(e)) if (e.nodeType === 1 && region(e)) return true;
    return false;
  };
  const slotted = (n) => !!n.assignedSlot && hidden(n.assignedSlot);
  const out = (node) => {
    for (let e = node; e; e = parentOf(e)) if (e === skip || e.localName === "script" || e.localName === "noscript") return true;
    return false;
  };
  // An element's attributes as they're kept (`hide`: it's in a masked region).
  const attrs = (el, hide) => {
    const a = {}, tag = el.localName;
    for (const { name, value } of el.attributes) {
      const n = name.toLowerCase();
      if (n.startsWith("on") || n === "srcdoc" || n === "value" || n === "checked" || n === "selected" || value.length > ATTR_MAX || runs(value)) continue;
      if (hide && (n === "src" || n === "srcset" || n === "poster" || n === "data" || n === "href")) continue;
      // An SVG attribute's name keeps its case (`viewBox`).
      a[name] = hide && (n === "alt" || n === "title" || n === "aria-label" || n === "placeholder" || n === "label") ? mask(value) : n === "style" ? whole(value, el.baseURI) : value;
    }
    if (tag === "input") {
      const type = (el.getAttribute("type") || "text").trim().toLowerCase();
      if (password(el)) return a;
      if (type === "button" || type === "submit" || type === "reset") { if (el.hasAttribute("value")) a.value = el.getAttribute("value"); }
      else if (type === "checkbox" || type === "radio") { if (el.checked) a.checked = ""; }
      else if (type !== "file" && el.value) a.value = dots(el.value.length);
    } else if (tag === "textarea") {
      if (el.value) a.value = dots(el.value.length);
    } else if (tag === "option") {
      if (el.selected) a.selected = "";
      if (el.hasAttribute("value")) a.value = dots(el.getAttribute("value").length);
    } else if (el.hasAttribute("value")) {
      a.value = hide ? dots(el.getAttribute("value").length) : el.getAttribute("value");
    }
    // What the player can't load or draw keeps its size; what's scrolled, its place.
    if (tag === "img" || tag === "canvas" || tag === "video" || tag === "iframe") {
      const r = el.getBoundingClientRect();
      if (r.width && r.height) a["data-roll-box"] = `${Math.round(r.width)}x${Math.round(r.height)}`;
    }
    if (tag === "iframe" && !frameDoc(el)) a["data-roll-frame"] = "other";
    if (el.scrollTop || el.scrollLeft) a["data-roll-scroll"] = `${Math.round(el.scrollLeft)},${Math.round(el.scrollTop)}`;
    return a;
  };
  // CSS's relative URLs made whole (an image's: roll keeps only https: and data: ones).
  const whole = (text, base) =>
    text.replace(/url\(\s*(["']?)([^"')]+)\1\s*\)/g, (m, q, u) => {
      if (/^(data:|#)/i.test(u)) return m;
      try { return `url("${new URL(u, base).href}")`; } catch { return m; }
    });

  // Stylesheets of another host the page can't read, fetched once each where that host allows it
  // (CORS, no cookies): href → their rules, parsed into a sheet of the recorder's, or null.
  const remote = new Map();
  const fetchSheet = async (href) => {
    if (remote.has(href)) return;
    remote.set(href, null);
    try {
      const r = await fetch(href, { mode: "cors", credentials: "omit" });
      const text = r.ok ? await r.text() : "";
      if (!text || text.length > CSS_MAX) return;
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(text);
      remote.set(href, sheet);
    } catch {}
  };
  // A sheet's rules and the URL its relative ones are against, or null when they can't be read.
  const rulesOf = (sheet) => {
    try { if (sheet && sheet.cssRules) return [sheet.cssRules, sheet.href || (sheet.ownerNode ? sheet.ownerNode.baseURI : location.href)]; } catch {}
    const got = sheet && sheet.href ? remote.get(sheet.href) : null;
    return got ? [got.cssRules, sheet.href] : null;
  };
  // Each readable sheet under `sheet` (its imports'), with `onFace` for each @font-face rule and
  // `onRemote` for each href it can't read.
  const eachSheet = (sheet, onRemote, onFace, depth = 0) => {
    if (!sheet || depth > 4) return;
    const got = rulesOf(sheet);
    if (!got) return void (sheet.href && onRemote && onRemote(sheet.href));
    for (const r of got[0]) {
      if (r.type === 3) eachSheet(r.styleSheet, onRemote, onFace, depth + 1);
      else if (r.type === 5 && onFace) onFace(r, got[1]);
    }
  };

  // Other hosts' fonts, fetched once each: url → a data: URL, or null when it isn't one (not a
  // font, refused, past its budget, or still on its way). `families`: those the page has loaded a
  // face of, as the last prefetch found them.
  const fonts = new Map();
  let families = new Set();
  const own = (url) => { try { return new URL(url).origin === location.origin; } catch { return false; } };
  let fontBytes = 0;
  const FONT_EXT = { woff2: "font/woff2", woff: "font/woff", ttf: "font/ttf", otf: "font/otf" };
  const fontType = (url, type) => {
    const t = (type || "").split(";")[0].trim().toLowerCase();
    if (/^font\/(woff2|woff|ttf|otf|sfnt|collection)$/.test(t)) return t;
    const ext = /\.([a-z0-9]+)$/i.exec(new URL(url).pathname);
    return (ext && FONT_EXT[ext[1].toLowerCase()]) || null;
  };
  const dataUrl = (blob) => new Promise((ok) => { const f = new FileReader(); f.onload = () => ok(typeof f.result === "string" ? f.result : null); f.onerror = () => ok(null); f.readAsDataURL(blob); });
  const fetchFont = async (url) => {
    if (fonts.has(url)) return;
    fonts.set(url, null);
    try {
      const r = await fetch(url, { credentials: "same-origin" });
      const type = r.ok && fontType(url, r.headers.get("content-type"));
      const len = Number(r.headers.get("content-length")) || 0;
      if (!type || len > FONT_MAX || fontBytes + len > FONTS_MAX) return void (r.body && r.body.cancel());
      const buf = await r.arrayBuffer();
      // Counted the moment it's read, so fonts fetched together never pass the budget.
      if (buf.byteLength > FONT_MAX || fontBytes + buf.byteLength > FONTS_MAX) return;
      fontBytes += buf.byteLength;
      fonts.set(url, await dataUrl(new Blob([buf], { type })));
    } catch {}
  };
  // A list (`src`'s) split at its top-level commas.
  const split = (s) => {
    const parts = [];
    let depth = 0, q = "", cur = "";
    for (const c of s) {
      if (q) { if (c === q) q = ""; }
      else if (c === '"' || c === "'") q = c;
      else if (c === "(") depth++;
      else if (c === ")") depth--;
      else if (c === "," && !depth) { parts.push(cur.trim()); cur = ""; continue; }
      cur += c;
    }
    return [...parts, cur.trim()].filter(Boolean);
  };
  const URL_IN = /url\(\s*(["']?)(.*?)\1\s*\)/i;
  // The font a face would load first (its first url()), made whole.
  const firstFont = (r, base) => {
    for (const part of split(r.style.getPropertyValue("src"))) {
      const m = URL_IN.exec(part);
      if (m) try { return new URL(m[2], base).href; } catch { return null; }
    }
    return null;
  };
  // Whether a face's unicode-range takes in "A" (no range: every character): its Latin face.
  const latin = (range) =>
    !range || range.split(",").some((r) => {
      const m = /^\s*u\+([0-9a-f?]+)(?:-([0-9a-f]+))?\s*$/i.exec(r);
      return !!m && parseInt(m[1].replace(/\?/g, "0"), 16) <= 0x41 && 0x41 <= parseInt(m[2] || m[1].replace(/\?/g, "f"), 16);
    });
  // Fetches what the next snapshot inlines: other hosts' stylesheets, then other hosts' fonts of
  // the families the page has loaded a face of, Latin faces first, while the budget lasts.
  const prefetch = async () => {
    // What the page has loaded is known once it has.
    if (document.readyState !== "complete") await new Promise((ok) => addEventListener("load", ok, { once: true }));
    if (document.fonts) await document.fonts.ready;
    // The document's sheets and those in the shadow roots the last snapshot found.
    const all = [...document.styleSheets];
    for (const root of adopted.keys()) if (root !== document) all.push(...root.styleSheets);
    const sheets = [];
    for (const s of all) eachSheet(s, (href) => sheets.push(fetchSheet(href)), null);
    await Promise.all(sheets);
    const unq = (f) => f.trim().replace(/^["']|["']$/g, "").toLowerCase();
    const used = new Set();
    for (const root of [document, ...adopted.keys()]) if (root.nodeType === 9) for (const f of root.fonts || []) if (f.status === "loaded") used.add(unq(f.family));
    families = used;
    const wanted = [];
    for (const s of all)
      eachSheet(s, null, (r, base) => {
        const url = used.has(unq(r.style.getPropertyValue("font-family"))) && firstFont(r, base);
        if (url && !/^data:/i.test(url) && !own(url) && !fonts.has(url)) wanted.push([latin(r.style.getPropertyValue("unicode-range")) ? 0 : 1, url]);
      });
    wanted.sort((a, b) => a[0] - b[0]);
    for (const [, url] of wanted) await fetchFont(url);
  };
  const prefetched = () => Promise.race([prefetch().catch(() => {}), new Promise((ok) => setTimeout(ok, FONT_WAIT))]);

  // A @font-face rule with its font as a data: URL or by its whole URL (and its local() ones), or
  // "" when its font isn't kept: the page's text then falls back to a system font. `withFonts`:
  // data: ones off for a snapshot too big with them. A face of a family the page hasn't loaded
  // keeps only its local() ones: nothing shows in it.
  let withFonts = true;
  const face = (r, base, got) => {
    const url = firstFont(r, base);
    const data = withFonts && url && (/^data:font\//i.test(url) ? url : fonts.get(url));
    const src = split(r.style.getPropertyValue("src")).filter((p) => /^local\(/i.test(p));
    const part = () => split(r.style.getPropertyValue("src")).find((p) => URL_IN.test(p));
    const shown = families.has(r.style.getPropertyValue("font-family").trim().replace(/^["']|["']$/g, "").toLowerCase());
    if (data) {
      src.unshift(part().replace(URL_IN, `url("${data}")`));
      got.fonts += data.length;
    } else if (url && /^https?:/i.test(url) && shown) src.unshift(part().replace(URL_IN, `url("${url}")`));
    else if (url && shown) got.dropped++;
    if (!src.length) return "";
    const decls = [];
    for (let i = 0; i < r.style.length; i++) {
      const p = r.style.item(i);
      if (p !== "src") decls.push(`${p}: ${r.style.getPropertyValue(p)}`);
    }
    return `@font-face { ${[...decls, `src: ${src.join(", ")}`].join("; ")}; }`;
  };
  // A stylesheet's rules as text, its imports' in their place, or null when it can't be read or
  // is past CSS_MAX. `got` counts its CSS's length (not its fonts'), fonts left out, imports
  // skipped.
  const rules = (sheet, got, depth) => {
    const read = depth > 4 ? null : rulesOf(sheet);
    if (!read) return null;
    const [list, base] = read;
    let text = "";
    for (const r of list) {
      let t;
      if (r.type === 3) {
        t = rules(r.styleSheet, got, depth + 1);
        if (t === null) { got.imports++; continue; }
        if (r.media && r.media.mediaText) t = `@media ${r.media.mediaText} {\n${t}}`;
        if (r.supportsText) t = `@supports ${r.supportsText} {\n${t}}`;
        if (r.layerName != null) t = `@layer${r.layerName ? " " + r.layerName : ""} {\n${t}}`;
      } else if (r.type === 5) t = face(r, base, got);
      else {
        t = whole(r.cssText, base);
        got.css += t.length;
      }
      text += t + "\n";
      if (got.css > CSS_MAX) return null;
    }
    return text;
  };
  // What a snapshot (or a batch of mutations) has left of its CSS budget.
  let cssLeft = CSS_ALL;
  // A stylesheet as it's recorded: its text, with what was left out of it (`dropped`), or why
  // there's none (`why`: "loading", "unreadable", another host's that doesn't allow it, or "too
  // big").
  const sheetText = (el) =>
    // A `<style>` that isn't CSS (another `type`) has no sheet: its text as it is.
    el.localName === "style" && !el.sheet ? { text: el.textContent } : cssOf(el.sheet);
  const cssOf = (sheet) => {
    const got = { css: 0, fonts: 0, dropped: 0, imports: 0 };
    const text = sheet ? rules(sheet, got, 0) : null;
    if (text === null) return { why: !sheet ? "loading" : got.css > CSS_MAX ? "too big" : "unreadable" };
    if (got.css > cssLeft) return { why: "too big" };
    cssLeft -= got.css;
    const dropped = [got.dropped && `${got.dropped} font${got.dropped > 1 ? "s" : ""}`, got.imports && `${got.imports} import${got.imports > 1 ? "s" : ""}`].filter(Boolean).join(", ");
    return { text, dropped };
  };
  // The `<style>` that stands for a stylesheet (a `<link>`'s, or a `<style>`'s own) and its text
  // node, whose id says where its text goes when it changes.
  const styles = new WeakMap();
  const said = (s, a) => {
    if (s.why) a["data-roll-skipped"] = s.why;
    if (s.dropped) a["data-roll-dropped"] = s.dropped;
    return a;
  };
  const styleNodes = (el, id, parent, at, a, into) => {
    const s = sheetText(el);
    said(s, a);
    into.push({ i: id, p: parent, ...at, n: "style", a, ...(el.namespaceURI === SVG ? { s: 1 } : {}) });
    const text = s.text ?? "";
    const tid = styles.get(el) || next++;
    styles.set(el, tid);
    into.push({ i: tid, p: id, x: text });
  };
  // Sheets whose rules changed through the CSSOM since they were last sent (the top sheet, for an
  // import's): sent again as their `<style>`'s text at the next flush.
  const dirty = new Set();
  // Each recorded root's adopted sheets (the document's, a shadow root's) as they were last sent,
  // `{sheet, id, tid, root, from}` each: `<style>`s last under `<html>` or in the shadow root (they
  // cascade after its other sheets), made again when the list changes. A sheet many roots adopt
  // (Lit's and Shoelace's: one a component class, in every instance) has its text once, in the
  // first root that's sent it (`shared`: the sheet's entry there); every other root's `<style>` is
  // empty and names it (`data-roll-same`, `from`), and the player copies the text. When that root
  // is gone, the next root sent has the text; one whose `from` is gone keeps the text it was
  // played with, and is made again (with whichever has the text now) when the sheet changes.
  const adopted = new Map();
  let shared = new WeakMap();
  // A recorded root still in the page: the document, a shadow root whose host is, a frame's
  // document its frame still holds.
  const rootLive = (root) => root === document || (root.nodeType === 11 ? connected(root.host) : !!root.defaultView && !!root.defaultView.frameElement && frameDoc(root.defaultView.frameElement) === root && connected(root.defaultView.frameElement));
  const alive = (h) => rootLive(h.root) && !!adopted.get(h.root)?.includes(h);
  const moved = (root) => {
    const now = root.adoptedStyleSheets || [], was = adopted.get(root);
    return now.length !== was.length || was.some(({ sheet }, i) => sheet !== now[i]);
  };
  const adoptedMoved = () => {
    for (const root of [...adopted.keys()]) {
      // A shadow root taken out with its host is forgotten (put back, it's walked again).
      if (!rootLive(root)) adopted.delete(root);
      else if (moved(root)) return true;
    }
    return false;
  };
  const adoptedNodes = (root, into) => {
    const parent = ids.get(root.nodeType === 9 ? root.documentElement : root);
    adopted.delete(root);
    if (!parent) return;
    const list = [];
    for (const sheet of root.adoptedStyleSheets || []) {
      const h = shared.get(sheet), id = next++;
      if (h && alive(h)) {
        into.push({ i: id, p: parent, n: "style", a: { "data-roll-adopted": "", "data-roll-same": String(h.id) } });
        list.push({ sheet, id, tid: 0, root, from: h });
        continue;
      }
      const s = cssOf(sheet), tid = next++, me = { sheet, id, tid, root, from: null };
      into.push({ i: id, p: parent, n: "style", a: said(s, { "data-roll-adopted": "" }) });
      into.push({ i: tid, p: id, x: s.text ?? "" });
      list.push(me);
      shared.set(sheet, me);
    }
    adopted.set(root, list);
  };
  const adoptedAgain = (root, e) => {
    for (const { id } of adopted.get(root)) e.rm.push(id);
    adoptedNodes(root, e.add);
  };
  // What changed through the CSSOM, into mutation `e`: each changed sheet's rules again (a sheet
  // now past its budget keeps the text it had, and says so), once for an adopted one however many
  // roots have it, and a root's adopted sheets made again when they're other ones (or name a copy
  // that's gone, of a sheet that changed).
  const restyle = (e) => {
    const again = (id, tid, s) => {
      e.attr.push([id, "data-roll-skipped", s.why ?? null]);
      if (s.text !== undefined) e.text.push([tid, s.text]);
    };
    // A shadow root taken out with its host is forgotten (put back, it's walked again).
    for (const root of [...adopted.keys()]) if (!rootLive(root)) adopted.delete(root);
    const orphans = new Set();
    for (const sheet of dirty) {
      const el = sheet.ownerNode;
      if (el) { if (el.isConnected && styles.has(el) && !out(el)) again(ids.get(el), styles.get(el), sheetText(el)); }
      else
        for (const [root, list] of adopted)
          for (const a of list) {
            if (a.sheet !== sheet) continue;
            if (!a.from) again(a.id, a.tid, cssOf(sheet));
            else if (!alive(a.from)) orphans.add(root);
          }
    }
    dirty.clear();
    for (const root of [...adopted.keys()]) if (orphans.has(root) || moved(root)) adoptedAgain(root, e);
  };
  // Shadow roots heard (observed, their events listened to), and hosts that attached one since
  // the last flush.
  const heard = new WeakSet(), attached = new Set();
  const OBSERVE = { childList: true, subtree: true, attributes: true, characterData: true };
  // Events that don't leave a shadow root (scroll, change, load), heard on it too.
  const rootEvents = () => [["scroll", onScroll, { capture: true, passive: true }], ["input", onInput, true], ["change", onInput, true], ["load", onLoad, true]];
  // An element's open shadow root as a node of its own under it (`r: 1`), with what's in it and
  // its adopted sheets, heard from then on. None past SHADOW_DEPTH roots deep.
  const shadowOf = (host, id, hide, into) => {
    const root = host.shadowRoot;
    if (!root || host === skip) return;
    if (depthOf(host) + 1 > SHADOW_DEPTH) return;
    if (!heard.has(root)) {
      heard.add(root);
      observer.observe(root, OBSERVE);
      for (const [type, f, o] of rootEvents()) root.addEventListener(type, f, o);
    }
    const rid = idOf(root);
    into.push({ i: rid, p: id, r: 1 });
    for (let c = root.firstChild; c; c = c.nextSibling) walk(c, rid, 0, hide, into);
    adoptedNodes(root, into);
  };
  // A same-origin frame's document as a node of its own under its `<iframe>` (`d: 1`), with what's
  // in it and its adopted sheets, heard from then on (its observer, its events, its realm's CSSOM
  // and `attachShadow`). Masked as its frame is; none past SHADOW_DEPTH roots deep.
  const framed = new WeakMap();
  const frameOf = (el, id, hide, into) => {
    const doc = frameDoc(el);
    framed.delete(el);
    if (!doc || depthOf(el) + 1 > SHADOW_DEPTH) return;
    if (!heard.has(doc)) {
      heard.add(doc);
      observer.observe(doc, OBSERVE);
      hear(doc, true);
      patch(doc.defaultView);
    }
    const did = idOf(doc);
    framed.set(el, did);
    into.push({ i: did, p: id, d: 1 });
    walk(doc.documentElement, did, 0, hide, into);
    adoptedNodes(doc, into);
  };
  // `node` and everything under it, in document order, into `into`.
  const walk = (node, parent, before, hide, into) => {
    if (node === skip) return;
    if (node.nodeType === 3) {
      // An empty one too: text put in it later is said by its id.
      into.push({ i: idOf(node), p: parent, ...(before ? { b: before } : {}), x: hide || slotted(node) ? mask(node.nodeValue) : node.nodeValue });
      return;
    }
    if (node.nodeType !== 1) return;
    const tag = node.localName;
    if (tag === "script" || tag === "noscript") return;
    // A stylesheet is its text (the replay loads none); no other link is kept.
    const sheet = tag === "link" && /(^|\s)stylesheet(\s|$)/i.test(node.getAttribute("rel") || "");
    if (tag === "link" && !sheet) return;
    const h = hide || region(node) || slotted(node);
    const id = idOf(node);
    const svg = node.namespaceURI === SVG ? { s: 1 } : {};
    const at = before ? { b: before } : {};
    if (sheet) {
      const media = node.getAttribute("media");
      return styleNodes(node, id, parent, at, media ? { media } : {}, into);
    }
    if (tag === "style") return styleNodes(node, id, parent, at, attrs(node, false), into);
    into.push({ i: id, p: parent, ...at, n: tag, a: attrs(node, h), ...svg });
    if (tag === "textarea") return;
    if (tag === "canvas" && !h && canvas) canvases.add(node);
    if (tag === "iframe") frameOf(node, id, h, into);
    shadowOf(node, id, h, into);
    for (let c = node.firstChild; c; c = c.nextSibling) walk(c, id, 0, h, into);
  };
  const snapshot = () => {
    const nodes = [];
    cssLeft = CSS_ALL;
    adopted.clear();
    shared = new WeakMap();
    attached.clear();
    canvases.clear();
    walk(document.documentElement, 0, 0, false, nodes);
    adoptedNodes(document, nodes);
    dirty.clear();
    return { k: "snap", t: now(), w: innerWidth, h: innerHeight, x: Math.round(scrollX), y: Math.round(scrollY), nodes };
  };

  // The ring: at most two segments, each `{ t, snap, events: [{ t, k, json }], bytes }`.
  let segs = [], dead = false, rolling = false;
  const idle = (f) => (window.requestIdleCallback ? requestIdleCallback(f, { timeout: 2000 }) : setTimeout(f, 200));
  const start = () => {
    rolling = false;
    if (dead) return;
    // Fonts the page has loaded since, for the next snapshot.
    prefetch().catch(() => {});
    let snap = null;
    try {
      flush(observer.takeRecords());
      snap = JSON.stringify(snapshot());
      // Too big with its fonts: without them (a system font) rather than no recording.
      if (bytes(snap) > SNAP_MAX) {
        withFonts = false;
        snap = JSON.stringify(snapshot());
      }
    } catch { snap = null; }
    withFonts = true;
    const size = snap ? bytes(snap) : Infinity;
    // A page too big to keep whole isn't recorded.
    if (size > SNAP_MAX) return stop();
    // `bytes`: its events' (the snapshot's are counted against SNAP_MAX); `canvas`: its canvases';
    // `res`: the requests timed while it's the last (the first takes those timed before it).
    segs.push({ t: now(), snap, events: [], bytes: 0, canvas: 0, res: segs.length ? { list: [], bytes: 0, gone: 0 } : early });
    if (segs.length > 2) segs.shift();
    // Each segment says where it starts: the one before it may be dropped.
    where = null;
    nav();
    // Each canvas's picture again, so the segment plays without the one before it.
    shoot(true);
  };
  // Where the page is, said when it changes (a single-page app's route), before what happens there.
  let where = null;
  const nav = () => {
    const path = location.pathname;
    if (path === where) return;
    where = path;
    push({ k: "nav", t: now(), path });
  };
  const push = (e) => {
    const cur = segs[segs.length - 1];
    if (dead || !cur) return;
    if (e.k !== "nav" && location.pathname !== where) nav();
    const json = JSON.stringify(e);
    cur.events.push({ t: e.t, k: e.k, json });
    cur.bytes += bytes(json) + 1;
    if (!rolling && (cur.bytes > SEG_MAX || e.t - cur.t > SEG_MS)) {
      rolling = true;
      idle(start);
    }
  };

  // `n` and everything under it as nodes to add: under its parent (an element or a shadow root),
  // before its next sibling that the recording knows already (not one of `fresh`, added with it).
  const place = (n, fresh, into) => {
    const parent = n.parentNode;
    if (!parent || !ids.has(parent) || parent.localName === "textarea" || parent.localName === "style") return;
    let after = n.nextSibling;
    while (after && (fresh.has(after) || !ids.has(after) || after === skip)) after = after.nextSibling;
    walk(n, ids.get(parent), after ? ids.get(after) : 0, hidden(parent), into);
  };

  // Mutations, read at the end of each batch: what's gone, what's new (whole, once, in document
  // order, each before its next sibling that was there already), and what changed on the rest.
  const flush = (records) => {
    if (dead || (!records.length && !dirty.size && !attached.size && !adoptedMoved())) return;
    const gone = new Set(), fresh = new Set(), changed = new Map(), texts = new Set(), restyled = new Set();
    for (const r of records) {
      const style = r.type === "attributes" ? null : r.type === "childList" ? r.target : r.target.parentNode;
      if (style && style.localName === "style") restyled.add(style);
      if (r.type === "childList") {
        for (const n of r.removedNodes) gone.add(n);
        for (const n of r.addedNodes) fresh.add(n);
      } else if (r.type === "attributes") {
        if (!changed.has(r.target)) changed.set(r.target, new Set());
        changed.get(r.target).add(r.attributeName);
      } else texts.add(r.target);
    }
    cssLeft = CSS_ALL;
    const e = { k: "mut", t: now(), rm: [], add: [], attr: [], text: [] };
    for (const n of gone) if (ids.has(n) && (!connected(n) || fresh.has(n))) e.rm.push(ids.get(n));
    const under = (n) => { for (let p = parentOf(n); p; p = parentOf(p)) if (fresh.has(p)) return true; return false; };
    // A shadow root attached to an element the recording has (one walked with its host isn't).
    const shadows = [...attached].filter((h) => h.shadowRoot && !ids.has(h.shadowRoot) && ids.has(h) && connected(h) && !fresh.has(h) && !under(h) && !out(h));
    attached.clear();
    for (const h of shadows) fresh.add(h.shadowRoot);
    const roots = [...fresh].filter((n) => n.nodeType !== 11 && connected(n) && !out(n) && !under(n)).sort((a, b) => (a.compareDocumentPosition(b) & 4 ? -1 : 1));
    for (const h of shadows) shadowOf(h, ids.get(h), hidden(h), e.add);
    for (const n of roots) place(n, fresh, e.add);
    for (const [el, names] of changed) {
      if (!connected(el) || !ids.has(el) || fresh.has(el) || under(el) || out(el)) continue;
      const a = attrs(el, hidden(el));
      for (const name of names) {
        const n = name.toLowerCase();
        // A field's value, checked and selected are its state, said when it changes.
        if (n === "value" || n === "checked" || n === "selected") continue;
        e.attr.push([ids.get(el), name, name in a ? a[name] : null]);
      }
    }
    for (const n of texts) {
      const parent = n.parentNode;
      if (!connected(n) || !ids.has(n) || !parent || fresh.has(n) || under(n) || out(n) || parent.localName === "textarea") continue;
      e.text.push([ids.get(n), hidden(n) ? mask(n.nodeValue) : n.nodeValue]);
    }
    // A `<style>` whose text changed: its rules again, as its one text node's.
    for (const el of restyled) {
      if (!connected(el) || !styles.has(el) || fresh.has(el) || under(el) || out(el)) continue;
      e.text.push([styles.get(el), sheetText(el).text ?? ""]);
      dirty.delete(el.sheet);
    }
    restyle(e);
    for (const k of ["rm", "add", "attr", "text"]) if (!e[k].length) delete e[k];
    if (e.rm || e.add || e.attr || e.text) push(e);
  };
  const observer = new MutationObserver((records) => { try { flush(records); } catch { stop(); } });

  // What a person does: each kind at most so often, the last one always said.
  const every = (ms, f) => {
    let last = 0, timer = 0, args = null;
    return (...a) => {
      args = a;
      if (timer) return;
      const wait = Math.max(0, ms - (performance.now() - last));
      timer = setTimeout(() => { timer = 0; last = performance.now(); f(...args); }, wait);
    };
  };
  const mine = (e) => e.composedPath().includes(skip);
  // An event is heard on the root its target is in (the document, or a shadow root, whose own
  // listeners have it): never twice, never as its host.
  const elsewhere = (e) => e.composedPath()[0] !== e.target;
  const scrolled = new Set();
  const scrolls = every(100, () => {
    for (const t of scrolled) {
      if (t === document) push({ k: "scroll", t: now(), id: 0, x: Math.round(scrollX), y: Math.round(scrollY) });
      // A frame's document: its window's scroll.
      else if (t.nodeType === 9) { if (ids.has(t) && rootLive(t)) push({ k: "scroll", t: now(), id: ids.get(t), x: Math.round(t.defaultView.scrollX), y: Math.round(t.defaultView.scrollY) }); }
      else if (ids.has(t) && connected(t)) push({ k: "scroll", t: now(), id: ids.get(t), x: Math.round(t.scrollLeft), y: Math.round(t.scrollTop) });
    }
    scrolled.clear();
  });
  // (Nodes of a frame's are another realm's: told by their type, never `instanceof`.)
  const onScroll = (e) => { const t = e.target; if (!elsewhere(e) && t && (t.nodeType === 9 || (t.nodeType === 1 && !out(t)))) { scrolled.add(t); scrolls(); } };
  // Where a frame's window is in the page's viewport: what a pointer in it is offset by.
  const offset = (win) => {
    let x = 0, y = 0;
    for (let w = win, f; w && w !== window && (f = w.frameElement); w = w.parent) {
      const r = f.getBoundingClientRect();
      x += r.left + f.clientLeft;
      y += r.top + f.clientTop;
    }
    return [x, y];
  };
  const onMove = every(80, (x, y) => push({ k: "move", t: now(), x, y }));
  const onPointer = (e) => { const [x, y] = offset(e.view); onMove(Math.round(e.clientX + x), Math.round(e.clientY + y)); };
  // An element named the way a flow finds it again (docs/previews.md, "Flows"), in the grammar
  // roll keeps (`recording::selector_ok`): `#id` or `[data-testid="…"]` (`[data-test="…"]`) or
  // `tag[name="…"]` when it's the document's only one, else `tag:nth-of-type(n)` steps from the
  // nearest ancestor named so (or `html`), 8 at most. Only the page's own document's elements,
  // never a shadow root's or a frame's, never roll's toolbar; `null` when it can't be named.
  const IDENT = /^[A-Za-z][A-Za-z0-9_-]{0,79}$/, QUOTED = /^[ -~]{1,80}$/;
  const only = (sel) => { try { return document.querySelectorAll(sel).length === 1; } catch { return false; } };
  const ownName = (el) => {
    const tag = el.localName;
    if (!/^[a-z][a-z0-9-]{0,39}$/.test(tag)) return null;
    const id = el.getAttribute("id");
    if (id && IDENT.test(id) && only(`#${id}`)) return `#${id}`;
    for (const a of ["data-testid", "data-test"]) {
      const v = el.getAttribute(a);
      if (v && QUOTED.test(v) && !/["\\]| > /.test(v) && only(`[${a}="${v}"]`)) return `[${a}="${v}"]`;
    }
    const n = el.getAttribute("name");
    if (n && QUOTED.test(n) && !/["\\]| > /.test(n) && only(`${tag}[name="${n}"]`)) return `${tag}[name="${n}"]`;
    return null;
  };
  const selectorOf = (target) => {
    let el = target && target.nodeType === 3 ? target.parentElement : target;
    if (!el || el.nodeType !== 1 || el.ownerDocument !== document || el.getRootNode() !== document || out(el)) return null;
    // What was clicked: its control, not a span inside it.
    const control = el.closest("a[href],button,label,input,select,textarea,summary,[role=button],[role=link],[role=tab],[role=menuitem]");
    if (control) el = control;
    const steps = [];
    for (let e = el; e; e = e.parentElement) {
      const own = ownName(e);
      if (own) { steps.unshift(own); break; }
      const tag = e.localName;
      if (!/^[a-z][a-z0-9-]{0,39}$/.test(tag)) return null;
      if (tag === "html" || !e.parentElement) { steps.unshift(tag); break; }
      let n = 1;
      for (let s = e.previousElementSibling; s; s = s.previousElementSibling) if (s.localName === tag) n++;
      steps.unshift(`${tag}:nth-of-type(${n})`);
      if (steps.length > 8) return null;
    }
    const sel = steps.join(" > ");
    return steps.length <= 8 && sel.length <= 200 ? sel : null;
  };
  // The last field typed into: a run of keystrokes in one is one step.
  let typing = null;
  const onClick = (e) => {
    if (mine(e)) return;
    const [x, y] = offset(e.view), sel = selectorOf(e.target);
    typing = null;
    push({ k: "click", t: now(), x: Math.round(e.clientX + x), y: Math.round(e.clientY + y), ...(sel ? { sel } : {}) });
  };
  const onKey = (e) => {
    if (mine(e) || !["Enter", "Escape", "Tab"].includes(e.key)) return;
    const sel = selectorOf(e.target);
    typing = null;
    if (sel) push({ k: "key", t: now(), sel, key: e.key });
  };
  const onSize = every(150, () => push({ k: "size", t: now(), w: innerWidth, h: innerHeight }));
  // What a line must not say (above): the values in the fields typed into, and the masked
  // regions' text, each as a line says it (on one line), longest first.
  const LINE_MAX = 2000, TYPED_MAX = 32, MASKED_TEXTS = 200, VALUE_MAX = 4096;
  const typed = new Set();
  const oneLine = (s) => String(s).replace(/\s+/g, " ").trim();
  const unsaid = () => {
    const out = new Set();
    for (const el of [...typed]) {
      if (!el.isConnected) { typed.delete(el); continue; }
      const v = oneLine((el.localName === "input" || el.localName === "textarea" ? el.value : el.textContent) || "").slice(0, VALUE_MAX);
      if (v) out.add(v);
    }
    let n = 0;
    for (const r of document.querySelectorAll("[data-roll-mask]")) {
      const w = document.createTreeWalker(r, NodeFilter.SHOW_TEXT);
      for (let x = w.nextNode(); x && n < MASKED_TEXTS; x = w.nextNode(), n++) {
        const v = oneLine(x.nodeValue || "").slice(0, VALUE_MAX);
        if (v) out.add(v);
      }
      if (n >= MASKED_TEXTS) break;
    }
    return [...out].sort((a, b) => b.length - a.length);
  };
  // A line's words (`args`, each already a word) as one line without any of them.
  const redacted = (args) => {
    const values = unsaid();
    if (!values.length) return oneLine(args.join(" "));
    const own = new Set(values);
    let m = oneLine(args.map((a) => (own.has(oneLine(a)) ? mask(oneLine(a)) : a)).join(" "));
    for (const v of values) if (v.length >= 3 && m.includes(v)) m = m.split(v).join(mask(v));
    return m;
  };
  // An uncaught error or a rejected promise, for the replay's timeline.
  const ERRORS_SEG = 20;
  let lastError = null;
  const onError = (e) => {
    const cur = segs[segs.length - 1];
    const r = e.type === "unhandledrejection" ? e.reason : null;
    const m = redacted([String(e.type === "unhandledrejection" ? `Unhandled rejection: ${r instanceof Error ? r.message : r}` : e.message || "")]).slice(0, LINE_MAX);
    if (!m || !cur || (cur.errors | 0) >= ERRORS_SEG) return;
    const t = now();
    if (lastError && lastError.m === m && t - lastError.t < 1000) return;
    lastError = { m, t };
    cur.errors = (cur.errors | 0) + 1;
    push({ k: "error", t, m });
  };
  // A console error or warning, for the replay's timeline: each argument a word (a string as it
  // is, an error its name and message, an object or a function only what it is).
  const CONSOLE_SEG = 50;
  let lastSaid = null;
  const heardConsole = (l, args) => {
    const cur = segs[segs.length - 1];
    if (dead || !cur || (cur.console | 0) >= CONSOLE_SEG) return;
    const word = (v) => (typeof v === "string" ? v : v instanceof Error ? `${v.name}: ${v.message}` : v === null || (typeof v !== "object" && typeof v !== "function") ? String(v) : typeof v === "function" ? "ƒ" : Array.isArray(v) ? "[…]" : "{…}");
    const m = redacted(args.map(word)).slice(0, LINE_MAX);
    const t = now();
    if (!m || (lastSaid && lastSaid.m === m && lastSaid.l === l && t - lastSaid.t < 1000)) return;
    lastSaid = { l, m, t };
    cur.console = (cur.console | 0) + 1;
    push({ k: "console", t, l, m });
  };
  const consoles = [];
  if (logs)
    for (const l of ["error", "warn"]) {
      const f = console[l];
      if (typeof f !== "function") continue;
      const w = function (...a) {
        const r = f.apply(this, a);
        try { heardConsole(l, a); } catch {}
        return r;
      };
      console[l] = w;
      consoles.push([l, f, w]);
    }
  // The requests the page made, as its browser timed them (above), for the replay's network tab.
  const RES_SEG = 150, RES_BYTES = 32 << 10;
  // Those timed before the first segment starts (the page's load): the first segment's.
  const early = { list: [], bytes: 0, gone: 0 };
  // A phase from `a` to `b`, as [from, ms] after the request's start `s`; [0, 0] where the browser
  // gave none (0: not timed, or another host's without Timing-Allow-Origin).
  const span = (a, b, s) => (a > 0 && b >= a ? [Math.max(0, Math.round(a - s)), Math.round(b - a)] : [0, 0]);
  // roll's id of a request's line, where its answer's Server-Timing names one: the last, which is
  // roll's own (its proxy drops an app's and appends its own after the app's entries).
  const LINE_ID = /^[0-9a-f]{16}$/;
  const lineId = (r) => {
    let id = "";
    for (const t of r.serverTiming || []) if (t.name === "roll" && LINE_ID.test(t.description)) id = t.description;
    return id;
  };
  // credentials: from (recording.rs's test runs what's between these lines)
  // A segment of another host's path that looks like a credential (recording.rs, `credential_like`):
  // its percent-escapes decoded (a byte a character), each `:`-joined part on its own.
  const B64URL = /^[A-Za-z0-9_-]+$/;
  const SLUG = (s) => s.split(/[-_]/).every((p) => /^([a-z]+|[0-9]+)$/.test(p));
  const WORD = (p) => /^[a-z0-9._-]+$/.test(p) && /[a-z]/.test(p);
  const credentialPart = (s) => {
    const digit = /[0-9]/.test(s), upper = /[A-Z]/.test(s), lower = /[a-z]/.test(s);
    const parts = s.split("."), dashes = s.split("--");
    return (s.length >= 16 && B64URL.test(s) && digit && ((upper && lower) || (s.length >= 32 && !SLUG(s))))
      || (dashes.length > 1 && !dashes.every(WORD))
      || (parts.length === 3 && parts.every((p) => B64URL.test(p)) && !parts.every((p) => /^[a-z0-9_-]+$/.test(p))
        && parts[0].length >= 8 && (parts[1].length >= 8 || parts[2].length >= 20))
      || (s.length >= 12 && /^[0-9A-Fa-f]+$/.test(s))
      || (s.length >= 20 && /^[A-Za-z0-9+\/=_-]+$/.test(s) && ((upper && lower) || /[+\/=]/.test(s) || (digit && !SLUG(s))));
  };
  const credentialLike = (seg) => seg.replace(/%([0-9A-Fa-f]{2})/g, (_, h) => String.fromCharCode(parseInt(h, 16))).split(":").some(credentialPart);
  // Another host's path with each such segment as `…`, the last keeping its file extension.
  const withoutCredentials = (path) => {
    const segs = path.split("/");
    return segs.map((seg, n) => {
      const dot = seg.lastIndexOf(".");
      if (n === segs.length - 1 && dot > 0 && /^[A-Za-z0-9]{1,8}$/.test(seg.slice(dot + 1)) && credentialLike(seg.slice(0, dot))) return "…" + seg.slice(dot);
      if (credentialLike(seg)) return "…";
      return seg;
    }).join("/");
  };
  // credentials: to
  const heardTimed = (entries) => {
    if (dead) return;
    let values = null;
    for (const r of entries) {
      let u;
      try { u = new URL(r.name); } catch { continue; }
      if (u.protocol !== "http:" && u.protocol !== "https:") continue;
      const own = u.origin === location.origin;
      // roll's own (its toolbar's, this recording's upload) are no part of the page.
      if (own && u.pathname.startsWith("/__roll/")) continue;
      values ??= unsaid();
      const id = lineId(r);
      // Another host's path, unless roll's proxy served it (one of the preview's own).
      let path = own || id ? u.pathname.slice(0, 1000) : withoutCredentials(u.pathname.slice(0, 1000));
      for (const v of values) if (v.length >= 3) for (const w of new Set([v, encodeURIComponent(v)])) if (path.includes(w)) path = path.split(w).join(mask(w));
      const s = r.startTime;
      const e = { k: "res", t: Math.max(0, Math.round(s)), ms: Math.max(0, Math.round(r.duration)), u: (own ? "" : u.origin) + path, i: r.entryType === "navigation" ? "navigation" : String(r.initiatorType || "other").slice(0, 32) };
      if (id) e.r = id;
      if (r.responseStatus > 0) e.s = r.responseStatus;
      if (r.transferSize > 0) e.z = Math.round(r.transferSize);
      if (r.requestStart > 0 && r.responseStart > 0) {
        const tls = r.secureConnectionStart > 0;
        e.p = [
          span(r.redirectStart, r.redirectEnd, s),
          span(r.domainLookupStart, r.domainLookupEnd, s),
          span(r.connectStart, tls ? r.secureConnectionStart : r.connectEnd, s),
          tls ? span(r.secureConnectionStart, r.connectEnd, s) : [0, 0],
          span(r.requestStart, r.responseStart, s),
          span(r.responseStart, r.responseEnd, s),
        ];
      }
      const json = JSON.stringify(e);
      const into = segs.length ? segs[segs.length - 1].res : early;
      into.list.push({ json, n: bytes(json) + 1 });
      into.bytes += bytes(json) + 1;
      while (into.list.length > RES_SEG || into.bytes > RES_BYTES) {
        into.bytes -= into.list.shift().n;
        into.gone++;
      }
    }
  };
  let timing = null;
  if (logs && typeof PerformanceObserver === "function")
    try {
      timing = new PerformanceObserver((l) => { try { heardTimed(l.getEntries()); } catch {} });
      for (const type of ["navigation", "resource"]) try { timing.observe({ type, buffered: true }); } catch {}
    } catch { timing = null; }
  // A field changed: how much is in it now, as dots (a password field says nothing).
  const onInput = (e) => {
    const el = e.target;
    // A field typed into: what's in it never goes in a line (above), wherever it is.
    if (!mine(e) && el && el.nodeType === 1 && e.type === "input" && (el.localName === "textarea" || el.isContentEditable || (el.localName === "input" && !["checkbox", "radio", "file"].includes((el.getAttribute("type") || "").trim().toLowerCase())))) {
      typed.delete(el);
      typed.add(el);
      if (typed.size > TYPED_MAX) typed.delete(typed.values().next().value);
    }
    if (mine(e) || elsewhere(e) || !el || el.nodeType !== 1 || !ids.has(el) || out(el)) return;
    const id = ids.get(el), tag = el.localName, attr = [];
    // That a person typed here (never what), for a flow: once a run of keystrokes.
    const type = tag === "input" ? (el.getAttribute("type") || "text").trim().toLowerCase() : "";
    // A password field it can't name is still said (no selector): a flow ends there.
    if (e.type === "input" && type !== "checkbox" && type !== "radio" && type !== "file") {
      const pw = password(el), sel = selectorOf(el) || (pw ? "" : null);
      if (sel !== null && typing !== sel) push({ k: "input", t: now(), sel, ...(pw ? { pw: 1 } : {}) });
      typing = sel;
    }
    if (tag === "input") {
      if (password(el) || type === "file") return;
      if (type === "checkbox" || type === "radio") attr.push([id, "checked", el.checked ? "" : null]);
      else attr.push([id, "value", dots(el.value.length)]);
    } else if (tag === "textarea") attr.push([id, "value", dots(el.value.length)]);
    else if (tag === "select") { for (const o of el.options) if (ids.has(o)) attr.push([ids.get(o), "selected", o.selected ? "" : null]); }
    if (attr.length) push({ k: "mut", t: now(), attr });
  };
  // A frame that loaded a document: its document again (or none, another origin's now).
  const reframe = (el) => {
    try { flush(observer.takeRecords()); } catch { return stop(); }
    if (!connected(el) || out(el) || !ids.has(el)) return;
    const id = ids.get(el), was = framed.get(el), add = [];
    // The document it had (its mutations have said what changed in it).
    const doc = frameDoc(el);
    if (was && doc && ids.get(doc) === was) return;
    frameOf(el, id, hidden(el), add);
    const other = !framed.has(el);
    push({ k: "mut", t: now(), ...(was ? { rm: [was] } : {}), ...(add.length ? { add } : {}), attr: [[id, "data-roll-frame", other ? "other" : null]] });
  };
  // A stylesheet added after the snapshot has no rules to keep until it loads: said again then,
  // as its rules, once its fonts are fetched too.
  const onLoad = (e) => {
    const el = e.target;
    if (dead || elsewhere(e) || !el || el.nodeType !== 1 || !ids.has(el)) return;
    if (el.localName === "iframe") return reframe(el);
    if (el.localName !== "link") return;
    prefetched().then(() => {
      if (dead || !el.isConnected || out(el)) return;
      try { flush(observer.takeRecords()); } catch { return stop(); }
      const add = [];
      cssLeft = CSS_ALL;
      place(el, new Set(), add);
      if (add.length) push({ k: "mut", t: now(), rm: [ids.get(el)], add });
    });
  };
  // What a person does in a document (the page's, a frame's), heard or no longer.
  const hearing = new Set();
  const hear = (doc, on) => {
    const win = doc.defaultView;
    if (!win) return;
    const verb = on ? "addEventListener" : "removeEventListener";
    // A load doesn't reach the window: heard on the document, on its way down.
    doc[verb]("load", onLoad, true);
    win[verb]("scroll", onScroll, { capture: true, passive: true });
    win[verb]("pointermove", onPointer, { capture: true, passive: true });
    win[verb]("click", onClick, true);
    win[verb]("keydown", onKey, true);
    win[verb]("input", onInput, true);
    win[verb]("change", onInput, true);
    if (on) hearing.add(doc);
    else hearing.delete(doc);
  };
  const listen = (on) => {
    if (on) hear(document, true);
    else for (const doc of [...hearing]) try { hear(doc, false); } catch {}
    (on ? addEventListener : removeEventListener)("resize", onSize);
    (on ? addEventListener : removeEventListener)("error", onError);
    (on ? addEventListener : removeEventListener)("unhandledrejection", onError);
  };
  // The CSSOM's writes, heard where a page makes them (rrweb's way): each marks its sheet changed
  // and asks for a flush, half a second apart at most. Put back as they were when it stops.
  const later = every(500, () => { if (!dead) try { flush(observer.takeRecords()); } catch { stop(); } });
  const mark = (sheet) => {
    let s = sheet;
    while (s && s.parentStyleSheet) s = s.parentStyleSheet;
    if (s && !dead) { dirty.add(s); later(); }
  };
  const patched = [];
  // A method's call: the page's own, then `after` with what it was called on and what it gave.
  const wrap = (proto, name, after) => {
    const f = proto && Object.prototype.hasOwnProperty.call(proto, name) ? proto[name] : null;
    if (typeof f !== "function") return;
    const w = function (...a) {
      const r = f.apply(this, a);
      try {
        if (r && typeof r.then === "function") r.then(() => after(this, r), () => {});
        else after(this, r);
      } catch {}
      return r;
    };
    proto[name] = w;
    patched.push([proto, name, f, w]);
  };
  // A setter's write, heard the same way (`after` with the object written to).
  const setters = [];
  const wrapSet = (proto, name, after) => {
    const d = proto && Object.getOwnPropertyDescriptor(proto, name);
    if (!d || !d.set || !d.configurable) return;
    Object.defineProperty(proto, name, { ...d, set(v) { d.set.call(this, v); try { if (!dead) after(this); } catch {} } });
    setters.push([proto, name, d]);
  };
  // A rule's declaration changed in place (an element's own `style` has no rule: nothing).
  const ruleSheet = (t) => (t.parentRule ? t.parentRule.parentStyleSheet : null);
  // A realm's builtins wrapped (the page's, and each frame's of its origin: their own prototypes).
  const patchedIn = new WeakSet();
  const patch = (W) => {
    if (!W || patchedIn.has(W)) return;
    patchedIn.add(W);
    for (const name of ["insertRule", "deleteRule", "addRule", "removeRule", "replace", "replaceSync"]) wrap(W.CSSStyleSheet && W.CSSStyleSheet.prototype, name, mark);
    for (const name of ["insertRule", "deleteRule"]) wrap(W.CSSGroupingRule && W.CSSGroupingRule.prototype, name, (t) => mark(t.parentStyleSheet));
    for (const name of ["setProperty", "removeProperty"]) wrap(W.CSSStyleDeclaration && W.CSSStyleDeclaration.prototype, name, (t) => mark(ruleSheet(t)));
    wrapSet(W.CSSStyleDeclaration && W.CSSStyleDeclaration.prototype, "cssText", (t) => mark(ruleSheet(t)));
    // A new list of adopted sheets, the document's or a shadow root's (one pushed to the list in
    // place is seen at the next flush).
    for (const P of [W.Document, W.ShadowRoot]) wrapSet(P && P.prototype, "adoptedStyleSheets", () => later());
    // A shadow root attached after the snapshot: sent at the next flush.
    wrap(W.Element && W.Element.prototype, "attachShadow", (host, root) => {
      if (!dead && root && host.shadowRoot === root) { attached.add(host); later(); }
    });
  };
  patch(window);

  // Canvases: each recorded one (not in a masked region), and what was last sent of it.
  const canvases = new Set(), shots = new WeakMap(), tainted = new WeakSet();
  // A canvas's picture as a `data:` URL, CANVAS_SIDE px a side at most and CANVAS_FRAME bytes, or
  // null (nothing drawn yet, another origin's pictures in it, too big). Drawn into a canvas of the
  // recorder's, new each time (one another origin's pixels taint stays tainted). `first`: none
  // was sent of it, so a blank one isn't either (a WebGL canvas read outside its frame is blank
  // unless it keeps its buffer: it stays a box).
  const picture = (c, first) => {
    const w = c.width, h = c.height;
    if (tainted.has(c) || !w || !h) return null;
    const k = Math.min(1, CANVAS_SIDE / Math.max(w, h));
    const to = document.createElement("canvas");
    to.width = Math.max(1, Math.round(w * k));
    to.height = Math.max(1, Math.round(h * k));
    const g = to.getContext("2d");
    if (!g) return null;
    let d = null;
    try {
      g.drawImage(c, 0, 0, to.width, to.height);
      if (first) {
        const px = g.getImageData(0, 0, to.width, to.height).data;
        let i = 3;
        while (i < px.length && !px[i]) i += 4;
        if (i >= px.length) return null;
      }
      d = to.toDataURL("image/webp", 0.6);
      // A browser that can't write WebP gives PNG: JPEG when that's too big.
      if (!d.startsWith("data:image/webp") && d.length > CANVAS_FRAME) d = to.toDataURL("image/jpeg", 0.6);
      if (d.length > CANVAS_FRAME) d = to.toDataURL("image/jpeg", 0.35);
    } catch {
      tainted.add(c);
      return null;
    }
    return d.length <= CANVAS_FRAME && /^data:image\/(png|jpeg|webp);base64,/.test(d) ? d : null;
  };
  // Each canvas's picture, when it's changed (`all`: every one's, as it is), CANVAS_TICK canvases a
  // round, each once a CANVAS_MS at most, within the segment's CANVAS_SEG.
  const shoot = (all) => {
    const cur = segs[segs.length - 1];
    if (dead || !cur || (!all && document.hidden)) return;
    let n = 0;
    for (const c of [...canvases]) {
      if (!connected(c) || !ids.has(c)) { canvases.delete(c); continue; }
      const last = shots.get(c);
      if (hidden(c) || out(c) || (!all && last && now() - last.t < CANVAS_MS)) continue;
      if (++n > CANVAS_TICK) break;
      // Last in the set once looked at: the next round starts with the others.
      canvases.delete(c);
      canvases.add(c);
      const d = picture(c, !last);
      if (!d || (!all && last && last.d === d) || cur.canvas + d.length > CANVAS_SEG) continue;
      cur.canvas += d.length;
      shots.set(c, { t: now(), d });
      push({ k: "canvas", t: now(), id: ids.get(c), d });
    }
  };
  const shooting = setInterval(() => { try { shoot(false); } catch {} }, CANVAS_MS);
  function stop() {
    dead = true;
    segs = [];
    clearInterval(shooting);
    observer.disconnect();
    listen(false);
    for (const [proto, name, f, w] of patched) if (proto[name] === w) proto[name] = f;
    patched.length = 0;
    for (const [proto, name, d] of setters) Object.defineProperty(proto, name, d);
    setters.length = 0;
    for (const [l, f, w] of consoles) if (console[l] === w) console[l] = f;
    consoles.length = 0;
    if (timing) timing.disconnect();
  }
  observer.observe(document, { childList: true, subtree: true, attributes: true, characterData: true });
  listen(true);
  // The first snapshot waits for the page's fonts (FONT_WAIT at most).
  prefetched().then(start);

  return {
    // How far back a recording sent now would go (s), or 0 when there's none.
    seconds: () => (dead || !segs.length ? 0 : Math.max(1, Math.round(Math.min(PAST_MS, now() - segs[0].t) / 1000))),
    // The recording as it's sent with a note: from the earlier segment's snapshot on (the later
    // one's snapshot isn't needed: its mutations carry on), or the later segment alone when
    // that's too big. Pointer moves and clicks from more than a minute back are left out.
    // `null` when there's nothing that fits.
    take: (path) => {
      if (dead || !segs.length) return null;
      try { flush(observer.takeRecords()); } catch { return null; }
      const at = now();
      // The requests the browser timed go after the rest (roll puts them in time), with how many
      // of them the segments' caps dropped.
      const body = (from) => {
        const events = [], timed = [];
        let gone = 0;
        for (const s of segs.slice(from)) {
          for (const e of s.events) if (e.t >= at - PAST_MS || (e.k !== "move" && e.k !== "click")) events.push(e.json);
          for (const r of s.res.list) timed.push(r.json);
          gone += s.res.gone;
        }
        return `{"v":1,"path":${JSON.stringify(String(path).split(/[?#]/)[0])},"at":${at},${gone ? `"res_dropped":${gone},` : ""}"events":[${[segs[from].snap, ...events, ...timed].join(",")}]}`;
      };
      for (let from = 0; from < segs.length; from++) {
        const json = body(from);
        if (bytes(json) <= MAX) return new Blob([json], { type: "application/json" });
      }
      return null;
    },
  };
}
