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
(skip) => {
  const MAX = 2 << 20, SNAP_MAX = 900 << 10, SEG_MAX = 1 << 20, SEG_MS = 30000, PAST_MS = 60000, ATTR_MAX = 16 << 10, CSS_MAX = 256 << 10;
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
  // Whether text under `el` is masked, and whether `node` is left out, by its ancestors.
  const hidden = (el) => { for (let e = el; e; e = e.parentElement) if (region(e)) return true; return false; };
  const out = (node) => {
    for (let e = node.nodeType === 1 ? node : node.parentElement; e; e = e.parentElement) if (e === skip || e.localName === "script" || e.localName === "noscript") return true;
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
      a[name] = hide && (n === "alt" || n === "title" || n === "aria-label" || n === "placeholder" || n === "label") ? mask(value) : value;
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
  // A stylesheet's rules as text (a linked one's the page may read, or one made through the
  // CSSOM, whose element is empty), its relative URLs made whole.
  const css = (sheet) => {
    let rules = null;
    try { rules = sheet && sheet.cssRules; } catch { return null; }
    if (!rules) return null;
    let text = "";
    for (const r of rules) {
      text += r.cssText + "\n";
      if (text.length > CSS_MAX) return null;
    }
    const base = sheet.href || location.href;
    return text.replace(/url\(\s*(["']?)([^"')]+)\1\s*\)/g, (m, q, u) => {
      if (/^(data:|#)/i.test(u)) return m;
      try { return `url("${new URL(u, base).href}")`; } catch { return m; }
    });
  };
  // `node` and everything under it, in document order, into `into`.
  const walk = (node, parent, before, hide, into) => {
    if (node === skip) return;
    if (node.nodeType === 3) {
      // An empty one too: text put in it later is said by its id.
      into.push({ i: idOf(node), p: parent, ...(before ? { b: before } : {}), x: hide ? mask(node.nodeValue) : node.nodeValue });
      return;
    }
    if (node.nodeType !== 1) return;
    const tag = node.localName;
    if (tag === "script" || tag === "noscript") return;
    const h = hide || region(node);
    const id = idOf(node);
    const svg = node.namespaceURI === SVG ? { s: 1 } : {};
    const at = before ? { b: before } : {};
    if (tag === "link" && /(^|\s)stylesheet(\s|$)/i.test(node.getAttribute("rel") || "")) {
      const text = css(node.sheet);
      if (text !== null) {
        const media = node.getAttribute("media");
        into.push({ i: id, p: parent, ...at, n: "style", a: media ? { media } : {} }, { i: next++, p: id, x: text });
        return;
      }
    }
    into.push({ i: id, p: parent, ...at, n: tag, a: attrs(node, h), ...svg });
    if (tag === "textarea") return;
    if (tag === "style") {
      if (!node.textContent.trim()) {
        const text = css(node.sheet);
        if (text) into.push({ i: next++, p: id, x: text });
        return;
      }
      for (let c = node.firstChild; c; c = c.nextSibling) walk(c, id, 0, false, into);
      return;
    }
    for (let c = node.firstChild; c; c = c.nextSibling) walk(c, id, 0, h, into);
  };
  const snapshot = () => {
    const nodes = [];
    walk(document.documentElement, 0, 0, false, nodes);
    return { k: "snap", t: now(), w: innerWidth, h: innerHeight, x: Math.round(scrollX), y: Math.round(scrollY), nodes };
  };

  // The ring: at most two segments, each `{ t, snap, events: [{ t, k, json }], bytes }`.
  let segs = [], dead = false, rolling = false;
  const idle = (f) => (window.requestIdleCallback ? requestIdleCallback(f, { timeout: 2000 }) : setTimeout(f, 200));
  const start = () => {
    rolling = false;
    if (dead) return;
    let snap = null;
    try {
      flush(observer.takeRecords());
      snap = JSON.stringify(snapshot());
    } catch { snap = null; }
    const size = snap ? bytes(snap) : Infinity;
    // A page too big to keep whole isn't recorded.
    if (size > SNAP_MAX) return stop();
    segs.push({ t: now(), snap, events: [], bytes: size });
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

  // `n` and everything under it as nodes to add: under its parent, before its next sibling that
  // the recording knows already (not one of `fresh`, added with it).
  const place = (n, fresh, into) => {
    const parent = n.parentElement;
    if (!parent || !ids.has(parent) || parent.localName === "textarea" || parent.localName === "style") return;
    let after = n.nextSibling;
    while (after && (fresh.has(after) || !ids.has(after) || after === skip)) after = after.nextSibling;
    walk(n, ids.get(parent), after ? ids.get(after) : 0, hidden(parent), into);
  };

  // Mutations, read at the end of each batch: what's gone, what's new (whole, once, in document
  // order, each before its next sibling that was there already), and what changed on the rest.
  const flush = (records) => {
    if (dead || !records.length) return;
    const gone = new Set(), fresh = new Set(), changed = new Map(), texts = new Set();
    for (const r of records) {
      if (r.type === "childList") {
        for (const n of r.removedNodes) gone.add(n);
        for (const n of r.addedNodes) fresh.add(n);
      } else if (r.type === "attributes") {
        if (!changed.has(r.target)) changed.set(r.target, new Set());
        changed.get(r.target).add(r.attributeName);
      } else texts.add(r.target);
    }
    const e = { k: "mut", t: now(), rm: [], add: [], attr: [], text: [] };
    for (const n of gone) if (ids.has(n) && (!n.isConnected || fresh.has(n))) e.rm.push(ids.get(n));
    const under = (n) => { for (let p = n.parentNode; p; p = p.parentNode) if (fresh.has(p)) return true; return false; };
    const roots = [...fresh].filter((n) => n.isConnected && !out(n) && !under(n)).sort((a, b) => (a.compareDocumentPosition(b) & 4 ? -1 : 1));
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
      const parent = n.parentElement;
      if (!n.isConnected || !ids.has(n) || !parent || fresh.has(n) || under(n) || out(n) || parent.localName === "textarea") continue;
      e.text.push([ids.get(n), parent.localName !== "style" && hidden(parent) ? mask(n.nodeValue) : n.nodeValue]);
    }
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
  const scrolled = new Set();
  const scrolls = every(100, () => {
    for (const t of scrolled) {
      if (t === document) push({ k: "scroll", t: now(), id: 0, x: Math.round(scrollX), y: Math.round(scrollY) });
      else if (ids.has(t) && t.isConnected) push({ k: "scroll", t: now(), id: ids.get(t), x: Math.round(t.scrollLeft), y: Math.round(t.scrollTop) });
    }
    scrolled.clear();
  });
  const onScroll = (e) => { if (e.target === document || (e.target instanceof Element && !out(e.target))) { scrolled.add(e.target); scrolls(); } };
  const onMove = every(80, (x, y) => push({ k: "move", t: now(), x, y }));
  const onPointer = (e) => onMove(Math.round(e.clientX), Math.round(e.clientY));
  const onClick = (e) => { if (!mine(e)) push({ k: "click", t: now(), x: Math.round(e.clientX), y: Math.round(e.clientY) }); };
  const onSize = every(150, () => push({ k: "size", t: now(), w: innerWidth, h: innerHeight }));
  // A field changed: how much is in it now, as dots (a password field says nothing).
  const onInput = (e) => {
    const el = e.target;
    if (mine(e) || !(el instanceof Element) || !ids.has(el) || out(el)) return;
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
  // as its rules.
  const onLoad = (e) => {
    const el = e.target;
    if (dead || !(el instanceof Element) || el.localName !== "link" || !ids.has(el) || !el.isConnected || out(el) || css(el.sheet) === null) return;
    try { flush(observer.takeRecords()); } catch { return stop(); }
    const add = [];
    place(el, new Set(), add);
    if (add.length) push({ k: "mut", t: now(), rm: [ids.get(el)], add });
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
  function stop() {
    dead = true;
    segs = [];
    observer.disconnect();
    listen(false);
  }
  observer.observe(document, { childList: true, subtree: true, attributes: true, characterData: true });
  listen(true);
  start();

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
