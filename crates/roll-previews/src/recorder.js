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
// is never read at all, not for its length. No <script> or <noscript>, no event handler, no
// javascript: URL, and none of roll's own toolbar (`skip`, its host element).
//
// Styles go in the recording itself, so a replay needs nothing from the preview (asleep, deleted,
// private) and loads no stylesheet or font: every stylesheet is its rules as text (another host's
// fetched where it allows it), with its imports in place, its relative URLs made whole, and its
// fonts as data: URLs. The budgets, inside the recording's 2 MiB: CSS 256 KiB a stylesheet and
// 384 KiB a snapshot, fonts 96 KiB each and 256 KiB in all (as base64, about a third more), a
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
(skip) => {
  const MAX = 2 << 20, SNAP_MAX = 1280 << 10, SEG_MAX = 640 << 10, SEG_MS = 30000, PAST_MS = 60000, ATTR_MAX = 16 << 10, SHADOW_DEPTH = 16;
  const CSS_MAX = 256 << 10, CSS_ALL = 384 << 10, FONT_MAX = 96 << 10, FONTS_MAX = 256 << 10, FONT_WAIT = 3000;
  const SVG = "http://www.w3.org/2000/svg";
  const enc = new TextEncoder();
  const bytes = (s) => enc.encode(s).length;
  const t0 = performance.now();
  const now = () => Math.round(performance.now() - t0);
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
  // A node's parent, a shadow root's being its host.
  const parentOf = (n) => n.parentNode || (n.nodeType === 11 && n.host) || null;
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
      a[name] = hide && (n === "alt" || n === "title" || n === "aria-label" || n === "placeholder" || n === "label") ? mask(value) : n === "style" ? whole(value, location.href) : value;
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
    try { if (sheet && sheet.cssRules) return [sheet.cssRules, sheet.href || location.href]; } catch {}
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

  // Fonts, fetched once each: url → a data: URL, or null when it isn't kept (not a font, refused,
  // past its budget, or still on its way).
  const fonts = new Map();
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
  // Fetches what the next snapshot inlines: other hosts' stylesheets, then the fonts of the
  // families the page has loaded a face of, Latin faces first, while the budget lasts.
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
    for (const f of document.fonts || []) if (f.status === "loaded") used.add(unq(f.family));
    const wanted = [];
    for (const s of all)
      eachSheet(s, null, (r, base) => {
        const url = used.has(unq(r.style.getPropertyValue("font-family"))) && firstFont(r, base);
        if (url && !/^data:/i.test(url) && !fonts.has(url)) wanted.push([latin(r.style.getPropertyValue("unicode-range")) ? 0 : 1, url]);
      });
    wanted.sort((a, b) => a[0] - b[0]);
    for (const [, url] of wanted) await fetchFont(url);
  };
  const prefetched = () => Promise.race([prefetch().catch(() => {}), new Promise((ok) => setTimeout(ok, FONT_WAIT))]);

  // A @font-face rule with its font as a data: URL (and its local() ones), or "" when its font
  // isn't kept: the page's text then falls back to a system font. `withFonts`: off for a
  // snapshot too big with them.
  let withFonts = true;
  const face = (r, base, got) => {
    const url = firstFont(r, base);
    const data = withFonts && url && (/^data:font\//i.test(url) ? url : fonts.get(url));
    const src = split(r.style.getPropertyValue("src")).filter((p) => /^local\(/i.test(p));
    if (data) {
      const part = split(r.style.getPropertyValue("src")).find((p) => URL_IN.test(p));
      src.unshift(part.replace(URL_IN, `url("${data}")`));
      got.fonts += data.length;
    } else if (url) got.dropped++;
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
  const alive = (h) => (h.root === document || h.root.host.isConnected) && !!adopted.get(h.root)?.includes(h);
  const moved = (root) => {
    const now = root.adoptedStyleSheets || [], was = adopted.get(root);
    return now.length !== was.length || was.some(({ sheet }, i) => sheet !== now[i]);
  };
  const adoptedMoved = () => {
    for (const root of [...adopted.keys()]) {
      // A shadow root taken out with its host is forgotten (put back, it's walked again).
      if (root !== document && !root.host.isConnected) adopted.delete(root);
      else if (moved(root)) return true;
    }
    return false;
  };
  const adoptedNodes = (root, into) => {
    const parent = ids.get(root === document ? document.documentElement : root);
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
    for (const root of [...adopted.keys()]) if (root !== document && !root.host.isConnected) adopted.delete(root);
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
    let depth = 1;
    for (let r = host.getRootNode(); r.host; r = r.host.getRootNode()) depth++;
    if (depth > SHADOW_DEPTH) return;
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
    shadowOf(node, id, h, into);
    for (let c = node.firstChild; c; c = c.nextSibling) walk(c, id, 0, h, into);
  };
  const snapshot = () => {
    const nodes = [];
    cssLeft = CSS_ALL;
    adopted.clear();
    shared = new WeakMap();
    attached.clear();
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
    // `bytes`: its events' (the snapshot's are counted against SNAP_MAX).
    segs.push({ t: now(), snap, events: [], bytes: 0 });
    if (segs.length > 2) segs.shift();
  };
  const push = (e) => {
    const cur = segs[segs.length - 1];
    if (dead || !cur) return;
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
    for (const n of gone) if (ids.has(n) && (!n.isConnected || fresh.has(n))) e.rm.push(ids.get(n));
    const under = (n) => { for (let p = parentOf(n); p; p = parentOf(p)) if (fresh.has(p)) return true; return false; };
    // A shadow root attached to an element the recording has (one walked with its host isn't).
    const shadows = [...attached].filter((h) => h.shadowRoot && !ids.has(h.shadowRoot) && ids.has(h) && h.isConnected && !fresh.has(h) && !under(h) && !out(h));
    attached.clear();
    for (const h of shadows) fresh.add(h.shadowRoot);
    const roots = [...fresh].filter((n) => n.nodeType !== 11 && n.isConnected && !out(n) && !under(n)).sort((a, b) => (a.compareDocumentPosition(b) & 4 ? -1 : 1));
    for (const h of shadows) shadowOf(h, ids.get(h), hidden(h), e.add);
    for (const n of roots) place(n, fresh, e.add);
    for (const [el, names] of changed) {
      if (!el.isConnected || !ids.has(el) || fresh.has(el) || under(el) || out(el)) continue;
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
      if (!n.isConnected || !ids.has(n) || !parent || fresh.has(n) || under(n) || out(n) || parent.localName === "textarea") continue;
      e.text.push([ids.get(n), hidden(n) ? mask(n.nodeValue) : n.nodeValue]);
    }
    // A `<style>` whose text changed: its rules again, as its one text node's.
    for (const el of restyled) {
      if (!el.isConnected || !styles.has(el) || fresh.has(el) || under(el) || out(el)) continue;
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
      else if (ids.has(t) && t.isConnected) push({ k: "scroll", t: now(), id: ids.get(t), x: Math.round(t.scrollLeft), y: Math.round(t.scrollTop) });
    }
    scrolled.clear();
  });
  const onScroll = (e) => { if (!elsewhere(e) && (e.target === document || (e.target instanceof Element && !out(e.target)))) { scrolled.add(e.target); scrolls(); } };
  const onMove = every(80, (x, y) => push({ k: "move", t: now(), x, y }));
  const onPointer = (e) => onMove(Math.round(e.clientX), Math.round(e.clientY));
  const onClick = (e) => { if (!mine(e)) push({ k: "click", t: now(), x: Math.round(e.clientX), y: Math.round(e.clientY) }); };
  const onSize = every(150, () => push({ k: "size", t: now(), w: innerWidth, h: innerHeight }));
  // A field changed: how much is in it now, as dots (a password field says nothing).
  const onInput = (e) => {
    const el = e.target;
    if (mine(e) || elsewhere(e) || !(el instanceof Element) || !ids.has(el) || out(el)) return;
    const id = ids.get(el), tag = el.localName, attr = [];
    if (tag === "input") {
      const type = (el.getAttribute("type") || "text").trim().toLowerCase();
      if (password(el) || type === "file") return;
      if (type === "checkbox" || type === "radio") attr.push([id, "checked", el.checked ? "" : null]);
      else attr.push([id, "value", dots(el.value.length)]);
    } else if (tag === "textarea") attr.push([id, "value", dots(el.value.length)]);
    else if (tag === "select") { for (const o of el.options) if (ids.has(o)) attr.push([ids.get(o), "selected", o.selected ? "" : null]); }
    if (attr.length) push({ k: "mut", t: now(), attr });
  };
  // A stylesheet added after the snapshot has no rules to keep until it loads: said again then,
  // as its rules, once its fonts are fetched too.
  const onLoad = (e) => {
    const el = e.target;
    if (dead || elsewhere(e) || !(el instanceof Element) || el.localName !== "link" || !ids.has(el)) return;
    prefetched().then(() => {
      if (dead || !el.isConnected || out(el)) return;
      try { flush(observer.takeRecords()); } catch { return stop(); }
      const add = [];
      cssLeft = CSS_ALL;
      place(el, new Set(), add);
      if (add.length) push({ k: "mut", t: now(), rm: [ids.get(el)], add });
    });
  };
  const listen = (on) => {
    const f = on ? addEventListener : removeEventListener;
    // A load doesn't reach the window: heard on the document, on its way down.
    (on ? document.addEventListener : document.removeEventListener).call(document, "load", onLoad, true);
    f("scroll", onScroll, { capture: true, passive: true });
    f("pointermove", onPointer, { capture: true, passive: true });
    f("click", onClick, true);
    f("resize", onSize);
    f("input", onInput, true);
    f("change", onInput, true);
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
  const W = window;
  for (const name of ["insertRule", "deleteRule", "addRule", "removeRule", "replace", "replaceSync"]) wrap(W.CSSStyleSheet && CSSStyleSheet.prototype, name, mark);
  for (const name of ["insertRule", "deleteRule"]) wrap(W.CSSGroupingRule && CSSGroupingRule.prototype, name, (t) => mark(t.parentStyleSheet));
  // A rule's declaration changed in place (an element's own `style` has no rule: nothing).
  const ruleSheet = (t) => (t.parentRule ? t.parentRule.parentStyleSheet : null);
  for (const name of ["setProperty", "removeProperty"]) wrap(W.CSSStyleDeclaration && CSSStyleDeclaration.prototype, name, (t) => mark(ruleSheet(t)));
  wrapSet(W.CSSStyleDeclaration && CSSStyleDeclaration.prototype, "cssText", (t) => mark(ruleSheet(t)));
  // A new list of adopted sheets, the document's or a shadow root's (one pushed to the list in
  // place is seen at the next flush).
  for (const P of [W.Document, W.ShadowRoot]) wrapSet(P && P.prototype, "adoptedStyleSheets", () => later());
  // A shadow root attached after the snapshot: sent at the next flush.
  wrap(W.Element && Element.prototype, "attachShadow", (host, root) => {
    if (!dead && root && host.shadowRoot === root) { attached.add(host); later(); }
  });
  function stop() {
    dead = true;
    segs = [];
    observer.disconnect();
    listen(false);
    for (const [proto, name, f, w] of patched) if (proto[name] === w) proto[name] = f;
    patched.length = 0;
    for (const [proto, name, d] of setters) Object.defineProperty(proto, name, d);
    setters.length = 0;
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
      const body = (from) => {
        const events = [];
        for (const s of segs.slice(from)) for (const e of s.events) if (e.t >= at - PAST_MS || (e.k !== "move" && e.k !== "click")) events.push(e.json);
        return `{"v":1,"path":${JSON.stringify(String(path).split(/[?#]/)[0])},"at":${at},"events":[${[segs[from].snap, ...events].join(",")}]}`;
      };
      for (let from = 0; from < segs.length; from++) {
        const json = body(from);
        if (bytes(json) <= MAX) return new Blob([json], { type: "application/json" });
      }
      return null;
    },
  };
}
