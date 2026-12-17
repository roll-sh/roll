// roll previews' screenshot and page speed (docs/previews.md, "Surfaces"): one load of the
// page in the headless Chromium shell, driven over the DevTools protocol on a pipe (no port).
// Writes the PNG to $OUT, and to $OUT.json the timings and what went wrong while it loaded
// (uncaught exceptions, console errors, failed or 4xx/5xx requests). The page is the preview's code: what it
// reports about itself is bounded by roll, never trusted for more than showing; roll's checks of
// it run where its code can't reach them.
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const chrome = spawn(process.env.CHROME, ["--headless", "--no-sandbox", "--hide-scrollbars", "--window-size=1280,800", "--remote-debugging-pipe", "about:blank"], {
  stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"],
});
const [, , , toChrome, fromChrome] = chrome.stdio;
let seq = 0;
let buf = Buffer.alloc(0);
const pending = new Map();
const listeners = new Set();
fromChrome.on("data", (d) => {
  buf = Buffer.concat([buf, d]);
  for (let i = buf.indexOf(0); i >= 0; i = buf.indexOf(0)) {
    const m = JSON.parse(buf.subarray(0, i).toString());
    buf = buf.subarray(i + 1);
    if (m.id && pending.has(m.id)) {
      const { ok, fail } = pending.get(m.id);
      pending.delete(m.id);
      m.error ? fail(new Error(m.error.message)) : ok(m.result);
    } else if (m.method) {
      for (const l of [...listeners]) l(m);
    }
  }
});
const send = (method, params = {}, sessionId) =>
  new Promise((ok, fail) => {
    const id = ++seq;
    pending.set(id, { ok, fail });
    toChrome.write(JSON.stringify({ id, method, params, sessionId }) + "\0");
  });
const once = (method) =>
  new Promise((ok) => {
    const l = (m) => {
      if (m.method === method) {
        listeners.delete(l);
        ok(m.params);
      }
    };
    listeners.add(l);
  });
const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms));
// Core Web Vitals, observed from before the page's first script (they aren't in the timeline's
// entries): the last largest-contentful-paint candidate, and the largest session window of layout
// shifts (shifts under 1 s apart, 5 s at most, none right after input), as web-vitals counts it.
const VITALS = `(() => {
  const v = (window.__rollVitals = { lcp: null, cls: 0 });
  try {
    new PerformanceObserver((l) => { for (const e of l.getEntries()) v.lcp = e.startTime; }).observe({ type: "largest-contentful-paint", buffered: true });
  } catch {}
  let win = 0, first = 0, last = 0;
  try {
    new PerformanceObserver((l) => {
      for (const e of l.getEntries()) {
        if (e.hadRecentInput) continue;
        if (win && e.startTime - last < 1000 && e.startTime - first < 5000) win += e.value;
        else { win = e.value; first = e.startTime; }
        last = e.startTime;
        v.cls = Math.max(v.cls, win);
      }
    }).observe({ type: "layout-shift", buffered: true });
  } catch {}
})()`;
const SPEED = `JSON.stringify((() => {
  const n = performance.getEntriesByType("navigation")[0] || {};
  const fcp = performance.getEntriesByName("first-contentful-paint")[0];
  const bytes = [n, ...performance.getEntriesByType("resource")].reduce((s, e) => s + (e.transferSize || 0), 0);
  const v = window.__rollVitals;
  return {
    ttfb_ms: Math.round(n.responseStart || 0), fcp_ms: fcp ? Math.round(fcp.startTime) : null, load_ms: Math.round(n.loadEventEnd || n.duration || 0), bytes,
    lcp_ms: v && typeof v.lcp === "number" ? Math.round(v.lcp) : null, cls: v && typeof v.cls === "number" ? Math.round(v.cls * 1000) / 1000 : null,
    text: document.body ? String(document.body.innerText || "").slice(0, 40000) : "",
  };
})())`;
const errors = [];
const failed = [];
const keep = (list, text) => list.length < 50 && list.push(String(text).slice(0, 300));
listeners.add((m) => {
  const p = m.params || {};
  if (m.method === "Runtime.exceptionThrown") keep(errors, p.exceptionDetails?.exception?.description || p.exceptionDetails?.text || "an uncaught exception");
  else if (m.method === "Runtime.consoleAPICalled" && p.type === "error") keep(errors, (p.args || []).map((a) => a.value ?? a.description ?? "").join(" "));
  else if (m.method === "Network.responseReceived" && p.response?.status >= 400) keep(failed, `${p.response.status} ${p.response.url}`);
  else if (m.method === "Network.loadingFailed" && !p.canceled) keep(failed, `${p.errorText} ${p.requestId}`);
});
// The page's requests still unanswered, by id: when each was sent, by which document (its
// loader) and during which of a flow's steps (`stepNo`; a page's load is one). An event stream's
// never ends, so it isn't one. A flow's wait that ran out while one was still out is timing,
// tried once more; on a page at rest, the step can't run (docs/previews.md, "A flow that fails
// only on timing is replayed once more"). Only the current document's count (a document that's
// gone, or a renderer that crashed, answers nothing for what it sent), and only one sent in the
// last 10 s, during the step whose wait ran out or the one or two before it: what those steps
// asked for. One open since before that (a long poll, a beacon held open) was out before any of
// them asked anything, and the page is at rest for it.
const unanswered = new Map();
let stepNo = 0;
let loader = null;
// What a flow's page sent besides reads (POST, PUT, PATCH, DELETE…) to another origin than its
// own while it was taken, by host (5 at most): a second try would send it again.
const ORIGIN = (() => {
  try {
    return new URL(process.env.URL).origin;
  } catch {
    return "";
  }
})();
const elsewhere = new Set();
// The preview's origin answered 401 or 403 to a flow's document or a fetch since its replay began:
// it asked to sign in. With a password field shown, what says a failed flow stopped at a sign-in
// (`signin`: roll says so where the run wasn't signed in, docs/previews.md, "Signed in on every
// service").
let authAsked = false;
listeners.add((m) => {
  const p = m.params || {};
  if (m.method !== "Network.responseReceived" || ![401, 403].includes(p.response?.status) || !["Document", "XHR", "Fetch"].includes(p.type)) return;
  try {
    if (new URL(p.response.url).origin === ORIGIN) authAsked = true;
  } catch {}
});
const PASSWORD_SHOWN = `[...document.querySelectorAll("input[type=password]")].some((e) => e.getClientRects().length > 0)`;
listeners.add((m) => {
  const p = m.params || {};
  if (m.method === "Network.requestWillBeSent" && p.type !== "EventSource") {
    if (unanswered.size >= 1000) unanswered.delete(unanswered.keys().next().value);
    unanswered.set(p.requestId, { at: Date.now(), loader: p.loaderId, step: stepNo });
    const method = String(p.request?.method || "GET").toUpperCase();
    if (!["GET", "HEAD", "OPTIONS"].includes(method) && elsewhere.size < 5) {
      try {
        const u = new URL(p.request.url);
        if (/^https?:$/.test(u.protocol) && u.origin !== ORIGIN) elsewhere.add(u.hostname.slice(0, 253));
      } catch {}
    }
  } else if (m.method === "Network.loadingFinished" || m.method === "Network.loadingFailed") unanswered.delete(p.requestId);
  else if (m.method === "Page.frameNavigated" && !p.frame?.parentId) {
    loader = p.frame?.loaderId ?? null;
    for (const [id, r] of [...unanswered]) if (r.loader !== loader) unanswered.delete(id);
  } else if (m.method === "Inspector.targetCrashed") unanswered.clear();
});
// Every check below runs in a world of its own (an isolated world, as an extension's content
// scripts do): the page's DOM, but none of its JavaScript, so its code can't replace JSON,
// String, PerformanceObserver or axe and report what it likes. Without that world, no check.
const WORLD = "roll";
let mainFrame = null;
let world = null;
listeners.add((m) => {
  const p = m.params || {};
  if (m.method === "Runtime.executionContextCreated" && p.context?.name === WORLD && p.context.auxData?.frameId === mainFrame) world = p.context.id;
  else if (m.method === "Runtime.executionContextDestroyed" && p.executionContextId === world) world = null;
  else if (m.method === "Runtime.executionContextsCleared") world = null;
});
const check = (params, sessionId) => (world == null ? Promise.resolve(null) : send("Runtime.evaluate", { ...params, contextId: world }, sessionId).catch(() => null));
const checkIn = check;
// The one read from the page's own JavaScript (its main world): a story's interaction test, which
// only Storybook's own preview there knows. What it answers is the page's word about its own test
// (a forged "passed" only hides its own failure): bounded to 2 s, and read as one of two words.
const pageSays = (params, sessionId) => Promise.race([send("Runtime.evaluate", params, sessionId).catch(() => null), sleep(2000).then(() => null)]);
// Where an element is, so the toolbar's Review can outline it on the page a visitor is on: an id,
// or tags, two classes and places from four levels up (feedback.js's `selector`), further up
// while something else matches first; null when nothing short of 200 characters finds it. It
// only ever writes letters, digits, `_`, `-` and its own punctuation, whatever the page named
// things.
const WHERE = `(el) => {
  const parts = [];
  for (let n = el; n && n.nodeType === 1 && parts.length < 12; n = n.parentElement) {
    if (!/^[a-z][a-z0-9-]*$/.test(n.localName)) return null;
    const id = n.id && /^[A-Za-z][A-Za-z0-9_-]*$/.test(n.id);
    let s = id ? "#" + n.id : n.localName;
    if (!id) {
      const cls = [...n.classList].filter((c) => /^[A-Za-z_][A-Za-z0-9_-]*$/.test(c)).slice(0, 2);
      if (cls.length) s += "." + cls.join(".");
      const same = n.parentElement ? [...n.parentElement.children].filter((c) => c.localName === n.localName) : [];
      if (same.length > 1) s += ":nth-of-type(" + (same.indexOf(n) + 1) + ")";
    }
    parts.unshift(s);
    const all = parts.join(" > ");
    if (all.length > 200) return null;
    const top = id || n.localName === "body";
    if ((top || parts.length >= 4) && document.querySelector(all) === el) return all;
    if (top) return null;
  }
  return null;
}`;
// What a screen reader can't name, and what a document misses (WCAG's most common failures).
const A11Y = `JSON.stringify((() => {
  const where = ${WHERE};
  const named = (el) => (el.getAttribute("aria-label") || "").trim() || el.getAttribute("aria-labelledby") || (el.getAttribute("title") || "").trim();
  const text = (el) => (el.textContent || "").trim() || [...el.querySelectorAll("img[alt]")].some((i) => i.alt.trim());
  const snip = (el) => el.outerHTML.slice(0, 120);
  const out = (list) => ({ count: list.length, first: list[0] ? snip(list[0]) : null, selector: list[0] ? where(list[0]) : null });
  const images = [...document.querySelectorAll("img:not([alt])")].filter((i) => !named(i));
  const fields = [...document.querySelectorAll("input, select, textarea")].filter((f) => {
    if (["hidden", "submit", "button", "reset", "image"].includes((f.getAttribute("type") || "").toLowerCase())) return false;
    return !named(f) && !f.closest("label") && !(f.id && document.querySelector('label[for="' + CSS.escape(f.id) + '"]'));
  });
  const buttons = [...document.querySelectorAll("button, [role=button]")].filter((b) => !named(b) && !text(b));
  const links = [...document.querySelectorAll("a[href]")].filter((a) => !named(a) && !text(a));
  return { images: out(images), fields: out(fields), buttons: out(buttons), links: out(links), lang: !!document.documentElement.getAttribute("lang"), title: !!document.title.trim() };
})())`;
// axe-core's WCAG rules (vendor/axe-core, handed to the container in $AXE), when it's there:
// the violations by rule (a language and a title are read as above, so not twice), else the
// checks above. The page can't stop it loading (DevTools evaluation is outside its CSP).
// What search engines look for on the page (Lighthouse's SEO audit): a description, a viewport,
// one h1, and no noindex in the page's own markup (roll's header keeps previews unindexed; the
// app's would hide production).
const SEO = `JSON.stringify({
  description: !!(document.querySelector('meta[name="description" i]')?.getAttribute("content") || "").trim(),
  viewport: !!document.querySelector('meta[name="viewport" i]'),
  h1: document.querySelectorAll("h1").length,
  noindex: [...document.querySelectorAll('meta[name="robots" i], meta[name="googlebot" i]')].some((m) => /noindex/i.test(m.getAttribute("content") || "")),
})`;
// The service's API, when the project names its OpenAPI document ($OPENAPI, a path on the page's
// own origin, JSON, at most 4 MB): every `METHOD /path` it declares (Optic's and Bump's API diff),
// and a line per fact of each (oasdiff's breaking changes): a parameter's or request body field's
// type, whether it's required and its allowed values, and each 2xx response field's type, with
// `$ref`s inside the document followed (fields to a depth of 4). At most 5000 lines; roll checks
// each line's shape (`roll_previews::openapi`).
// Only the pages ($PAGES_ONLY: a flows' run on a copy of the data): the first page is loaded and
// pictured (its sign-in and cookies are the pages'), but none of its checks or its phone width
// are taken, which the screenshot run beside it takes.
const PAGES_ONLY = process.env.PAGES_ONLY === "1";
// The most other pages a run takes: 10, or a flows' run's every checkpoint (its share of a
// project's flows, 40 at most: roll's `runtime::pages_budget`, which reads as many back).
const MAX_PAGES = PAGES_ONLY ? 40 : 10;
// How long one of them may take: past it (a page whose script never yields, a renderer that
// stopped answering) it's said as broken and the run goes on to the next.
const PAGE_MS = 90000;
// A white pixel: a flow's checkpoint whose page broke and gave no picture of its own still has
// one, so its failure is kept and reviewed.
const BLANK_PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8/5+hHgAHggJ/PchI7wAAAABJRU5ErkJggg==";
const OPENAPI = /^\/[^\s#"'`]{0,199}$/.test(process.env.OPENAPI || "") ? process.env.OPENAPI : null;
const API = OPENAPI && `(async () => {
  const c = new AbortController();
  const t = setTimeout(() => c.abort(), 5000);
  try {
    const r = await fetch(new URL(${JSON.stringify(OPENAPI)}, location.origin), { credentials: "same-origin", signal: c.signal });
    if (!r.ok) return null;
    const body = await r.text();
    if (body.length > 4e6) return null;
    const doc = JSON.parse(body);
    const out = [];
    const MAX = 5000;
    const word = (s) => typeof s === "string" && s.length > 0 && s.length <= 100 && !/\\s/.test(s);
    const deref = (s) => {
      for (let n = 0; s && typeof s === "object" && typeof s.$ref === "string" && n < 10; n++) {
        if (!s.$ref.startsWith("#/")) return null;
        s = s.$ref.slice(2).split("/").reduce((o, k) => (o && typeof o === "object" ? o[k.replace(/~1/g, "/").replace(/~0/g, "~")] : undefined), doc);
      }
      return s && typeof s === "object" ? s : null;
    };
    const typeOf = (s, depth = 0) => {
      s = deref(s);
      if (!s || depth > 3) return "any";
      if (Array.isArray(s.type)) return s.type.filter((x) => typeof x === "string").join("|") || "any";
      if (s.type === "array") return "array<" + typeOf(s.items, depth + 1) + ">";
      return typeof s.type === "string" ? s.type : s.properties ? "object" : "any";
    };
    // Allowed values, sorted, when there are at most 200 (more isn't compared at all: a window of
    // them would make values fall in and out of it).
    const values = (s) => {
      const e = deref(s)?.enum;
      if (!Array.isArray(e) || e.length > 200) return [];
      return e.map((v) => JSON.stringify(v)).filter((v) => typeof v === "string" && v.length <= 80).sort();
    };
    // Each field of a schema, by path (\`a.b\`, \`items[].sku\`), with whether its object requires it.
    const fields = (s, prefix, emit, depth) => {
      s = deref(s);
      if (!s || depth > 4 || out.length >= MAX) return;
      for (const part of Array.isArray(s.allOf) ? s.allOf : []) fields(part, prefix, emit, depth + 1);
      const required = new Set(Array.isArray(s.required) ? s.required : []);
      for (const [k, v] of Object.entries(s.properties && typeof s.properties === "object" ? s.properties : {})) {
        if (!word(k)) continue;
        const name = prefix ? prefix + "." + k : k;
        emit(name, v, required.has(k));
        fields(v, name, emit, depth + 1);
      }
      if (s.type === "array" && s.items) fields(s.items, prefix + "[]", emit, depth + 1);
    };
    const json = (content) => (content && typeof content === "object" ? content["application/json"] || Object.values(content)[0] : null);
    for (const [path, item0] of Object.entries(doc && typeof doc.paths === "object" ? doc.paths : {})) {
      const item = deref(item0);
      if (!item || !path.startsWith("/") || /\\s/.test(path) || path.length > 200) continue;
      for (const m of ["get", "put", "post", "delete", "patch", "options", "head", "trace"]) {
        const o = deref(item[m]);
        if (!o || out.length >= MAX) continue;
        const op = m.toUpperCase() + " " + path;
        out.push(op);
        for (const p0 of [...(Array.isArray(item.parameters) ? item.parameters : []), ...(Array.isArray(o.parameters) ? o.parameters : [])]) {
          const p = deref(p0);
          if (!p || !word(p.name) || !word(p.in)) continue;
          const id = p.in + ":" + p.name;
          out.push(op + " param " + id + " type " + typeOf(p.schema));
          if (p.required) out.push(op + " param " + id + " required");
          for (const v of values(p.schema)) out.push(op + " param " + id + " enum " + v);
        }
        const req = json(deref(o.requestBody)?.content);
        if (req) {
          fields(req.schema, "", (name, v, required) => {
            out.push(op + " body " + name + " type " + typeOf(v));
            if (required) out.push(op + " body " + name + " required");
            for (const x of values(v)) out.push(op + " body " + name + " enum " + x);
          }, 0);
        }
        for (const [code, r0] of Object.entries(o.responses && typeof o.responses === "object" ? o.responses : {})) {
          if (!/^2(\\d\\d|XX)$/.test(code)) continue;
          const res = json(deref(r0)?.content);
          if (res) fields(res.schema, "", (name, v) => out.push(op + " response " + code + " " + name + " type " + typeOf(v)), 0);
        }
      }
      if (out.length >= MAX) break;
    }
    // Each line bounded as roll reads it (300 characters): one longer is dropped here, so the
    // report never grows past what roll would keep.
    return JSON.stringify(out.filter((l) => l.length <= 300).slice(0, MAX));
  } catch {
    return null;
  } finally {
    clearTimeout(t);
  }
})()`;
// The project's endpoints ($ENDPOINTS, GET paths on the page's own origin): each timed as the
// median of 10 GETs after one to warm up, its last status kept (0: no answer), at most 2 s a
// request and 20 s in all (an endpoint past that is timed with what it answered). The warm-up's
// JSON answer (up to 1 MiB) is read for its shape: one `path types` line per field ("users[].email
// string", "total number|null"), an empty array as "[]", an object keyed by ids as `*`, at most
// 100 lines, 8 levels, 20 elements an array and 100 keys an object. Values are never kept.
const ENDPOINTS = (() => {
  try {
    return JSON.parse(process.env.ENDPOINTS || "[]").filter((p) => typeof p === "string" && /^\/[^\s#"'`]{0,199}$/.test(p)).slice(0, 5);
  } catch {
    return [];
  }
})();
const TIMES = ENDPOINTS.length > 0 && `(async () => {
  const until = performance.now() + 20000;
  const shapeOf = (v) => {
    const types = new Map();
    const add = (p, t) => {
      if (!types.has(p)) {
        if (types.size >= 100) return false;
        types.set(p, new Set());
      }
      types.get(p).add(t);
      return true;
    };
    const tick = String.fromCharCode(96);
    const key = (k) => [...String(k)].filter((c) => c >= " " && c !== tick && c !== String.fromCharCode(127)).join("").slice(0, 60) || "?";
    const idLike = (k) => /^[0-9]+$/.test(k) || /^[0-9a-fA-F-]{8,}$/.test(k);
    const at = (p, k) => (p === "$" ? k : p + "." + k);
    const walk = (x, p, depth) => {
      const t = x === null ? "null" : Array.isArray(x) ? (x.length ? "array" : "[]") : typeof x;
      if (!["object", "array", "[]", "string", "number", "boolean", "null"].includes(t)) return;
      if (!add(p, t) || depth >= 8) return;
      if (t === "array") for (const e of x.slice(0, 20)) walk(e, p + "[]", depth + 1);
      else if (t === "object") {
        const ks = Object.keys(x).slice(0, 100);
        const ids = ks.length > 0 && ks.every(idLike);
        for (const k of ks) walk(x[k], at(p, ids ? "*" : key(k)), depth + 1);
      }
    };
    walk(v, "$", 0);
    return [...types].map(([p, ts]) => p + " " + [...ts].sort().join("|")).sort();
  };
  const get = async (path, shape) => {
    const c = new AbortController();
    const t = setTimeout(() => c.abort(), 2000);
    const at = performance.now();
    try {
      const r = await fetch(new URL(path, location.origin), { credentials: "same-origin", cache: "no-store", signal: c.signal });
      const body = await r.arrayBuffer();
      let s;
      if (shape && /json/i.test(r.headers.get("content-type") || "") && body.byteLength <= 1048576) {
        try {
          s = shapeOf(JSON.parse(new TextDecoder().decode(body)));
        } catch {}
      }
      return { ms: performance.now() - at, status: r.status, shape: s };
    } catch {
      return { ms: performance.now() - at, status: 0 };
    } finally {
      clearTimeout(t);
    }
  };
  const out = [];
  for (const path of ${JSON.stringify(ENDPOINTS)}) {
    if (performance.now() > until) break;
    const warm = await get(path, true);
    const runs = [];
    let status = 0;
    for (let i = 0; i < 10 && performance.now() < until; i++) {
      const r = await get(path);
      runs.push(r.ms);
      status = r.status;
    }
    if (!runs.length) continue;
    runs.sort((a, b) => a - b);
    out.push(Object.assign({ path, ms: Math.round(runs[Math.floor(runs.length / 2)]), status }, warm.shape ? { shape: warm.shape } : {}));
  }
  return JSON.stringify(out);
})()`;
const AXE_SRC = (() => {
  try {
    return process.env.AXE ? fs.readFileSync(process.env.AXE, "utf8") : "";
  } catch {
    return "";
  }
})();
// A rule's first element by roll's own selector (WHERE), found through axe's: one in this
// document (axe's target for a frame's or a shadow tree's element is a list, and has none).
const AXE_RUN = `axe.run(document, { resultTypes: ["violations"] }).then((r) => {
  const where = ${WHERE};
  const at = (node) => {
    const t = node && node.target;
    if (!Array.isArray(t) || t.length !== 1 || typeof t[0] !== "string") return null;
    try {
      const el = document.querySelector(t[0]);
      return el ? where(el) : null;
    } catch {
      return null;
    }
  };
  return JSON.stringify({
    issues: r.violations.filter((v) => v.id !== "html-has-lang" && v.id !== "document-title").slice(0, 50).map((v) => ({
      kind: v.id, count: v.nodes.length, first: v.nodes[0] ? String(v.nodes[0].html).slice(0, 120) : null, impact: v.impact || null, help: String(v.help || "").slice(0, 200), selector: at(v.nodes[0]),
    })),
    lang: !!document.documentElement.getAttribute("lang"), title: !!document.title.trim(),
  });
})`;
const axeReport = async (sessionId) => {
  if (!AXE_SRC) return null;
  const loaded = await check({ expression: AXE_SRC + "\n;typeof axe === 'object'", returnByValue: true }, sessionId);
  if (loaded?.result?.value !== true) return null;
  const ran = await Promise.race([check({ expression: AXE_RUN, awaitPromise: true, returnByValue: true }, sessionId), sleep(20000).then(() => null)]);
  try {
    return JSON.parse(ran?.result?.value || "null");
  } catch {
    return null;
  }
};
// The page's links on its own origin, each asked with HEAD only (never followed with a GET, so a
// `/logout` link logs nothing out), at most 50, five at a time, 5 s each: the ones that answer
// 4xx/5xx or nothing (Netlify's link checker). A 405 means it's there.
const LINKS = `(async () => {
  const seen = new Set();
  for (const a of document.querySelectorAll("a[href]")) {
    let u;
    try { u = new URL(a.getAttribute("href"), location.href); } catch { continue; }
    if (u.origin !== location.origin || !/^https?:$/.test(u.protocol)) continue;
    u.hash = "";
    seen.add(u.href);
    if (seen.size >= 50) break;
  }
  const urls = [...seen];
  const check = async (u) => {
    const c = new AbortController();
    const t = setTimeout(() => c.abort(), 5000);
    try {
      return (await fetch(u, { method: "HEAD", redirect: "follow", signal: c.signal, credentials: "same-origin" })).status;
    } catch {
      return 0;
    } finally {
      clearTimeout(t);
    }
  };
  const broken = [];
  for (let i = 0; i < urls.length; i += 5) {
    const got = await Promise.all(urls.slice(i, i + 5).map(check));
    got.forEach((s, k) => { if (s === 0 || (s >= 400 && s !== 405 && s !== 501)) broken.push({ path: new URL(urls[i + k]).pathname, status: s }); });
  }
  return JSON.stringify({ checked: urls.length, broken: broken.slice(0, 20) });
})()`;
// Before each capture: animations, transitions and the caret stopped, videos paused, and the
// project's $HIDE selectors blanked (their box kept), so only real changes count.
const HIDE = (() => {
  try {
    return JSON.parse(process.env.HIDE || "[]").filter((s) => typeof s === "string").slice(0, 20);
  } catch {
    return [];
  }
})();
const STILL = `(() => {
  const s = document.createElement("style");
  s.textContent = "*,*::before,*::after{animation:none!important;transition:none!important;caret-color:transparent!important;scroll-behavior:auto!important}"
    + ${JSON.stringify(HIDE)}.map((x) => x + "{visibility:hidden!important}").join("");
  (document.head || document.documentElement).appendChild(s);
  document.querySelectorAll("video").forEach((v) => { try { v.pause(); v.currentTime = 0; } catch {} });
  return true;
})()`;
// The project's page states ($STATES: name → {page, steps}), reached by their steps before the
// capture (Chromatic's interaction tests): `click`, `type` and `press` on the page's own elements,
// `wait`. Run in the checks' world (the page's DOM, none of its JavaScript); the first step that
// finds nothing ends the state's steps and is reported, and the page is taken as it is then.
const STATES = (() => {
  try {
    const s = JSON.parse(process.env.STATES || "{}");
    return s && typeof s === "object" ? s : {};
  } catch {
    return {};
  }
})();
// The project's flows ($FLOWS: name → {page, steps, stop?}; docs/previews.md, "Flows"): steps a
// team member took, from their session replay, and the assertions the team added, replayed once
// from the page's load, each checkpoint (`"shot"`; the page `flow:<name>.<n>` is its nth) taken
// on the way. Steps roll cut at one it can't replay come with why (`stop`). Each element is
// waited for up to 5 s, all of them 20 s; the replay stays on the preview's own origin.
const FLOWS = (() => {
  try {
    const f = JSON.parse(process.env.FLOWS || "{}");
    return f && typeof f === "object" ? f : {};
  } catch {
    return {};
  }
})();
// What each flow's pages ran ($COVERAGE, main's flows' run; docs/previews.md, "Flows picked by
// what a change's code reaches"): V8's precise coverage, taken since the flow began at each of its
// checkpoints, of the scripts from the preview's own origin that ran, each counted whole by the
// files its source map names. A map is fetched only from that origin (or read from a data: URL),
// bounded, and read as JSON for its `sources`, `sourcesContent` (only hashed) and `mappings`:
// never run, its contents never kept. A script with no map it can read is said by its path
// (`unmapped`). Where a map's mappings place a script's code and carry its files' contents, each
// file's lines are said too: which hold code of functions that ran in the flow (or between flows,
// counted as every flow's) and which only code that never did (`lines`, coverage.rs `Lines`).
// Written to $OUT.coverage.json as {<flow>: {sources, unmapped, lines, whole}}; `whole` is false
// where any of it couldn't be read.
const COVERAGE = process.env.COVERAGE === "1" && PAGES_ONLY;
// A flows' run's session recorder ($ROLL_RECORDER_JS, `recorder.js`; docs/previews.md, "A failed
// flow's run as a replay"): session replay's own, put into every document of a Chromium flows'
// run, main's too (so both sides' pages run the same), with nowhere to send what it keeps. Where
// roll keeps them ($RECORD: a change's or a branch's run that may keep a session), a flow that
// failed (a step that couldn't run, an assertion that didn't hold, its time up, its page broken)
// is handed back with its recording, taken where it stopped while the page was still the
// preview's: the recorder's JSON as it was (roll cleans and masks it as a session's) and when each
// of the steps up to there started on its clock (roll's word, never the page's). At most
// REC_FLOWS of them a run, REC_BYTES in all, to $OUT.recordings.json as
// {<flow>: {steps: [{n, t}], recording}}.
const RECORDER = PAGES_ONLY && typeof process.env.ROLL_RECORDER_JS === "string" && process.env.ROLL_RECORDER_JS.trim() ? process.env.ROLL_RECORDER_JS : null;
const RECORD = !!RECORDER && process.env.RECORD === "1";
const REC_FLOWS = 5;
const REC_BYTES = 8 << 20;
// Where the recorder is, on the page's window: a name the page can't know.
const REC_NAME = "__roll_rec_" + require("node:crypto").randomBytes(12).toString("hex");
const recordings = new Map();
let recordingBytes = 0;
const COV_URLS = 500;
const COV_SOURCES = 4000;
const MAP_BYTES = 16 << 20;
const COV_FUNCTIONS = 200000;
const COV_SEGMENTS = 2000000;
const COV_LINES = 1 << 20;
const LINES_BYTES = 256 << 10;
const scriptMaps = new Map();
const covered = Object.create(null);
let covering = false;
// Where what ran between flows (every flow's) can't be read, or a worker's script has no map roll
// can read, no flow of the run says lines.
let linesOff = false;
// Where a worker ran code roll may not have seen, the run's flows keep no coverage (they replay):
// its scripts may be missing from the files they name, not only from their lines. Why, the first
// reason ("worker ended", "worker not attached" or "too many worker scripts"; coverage.rs `Off`),
// said in each flow's coverage (`why`); "" while it's on.
let workersOff = "";
const offBy = (why) => (workersOff ||= why);
// A worker's script had no map roll could read: no flow says lines.
let workerUnmapped = false;
// The run's workers (dedicated, shared and service), by target id: each attached while it waited for
// a debugger, its precise coverage started before its first line ran, then let go (`ready`). Its
// scripts are folded in as the page's are: a dedicated worker's by the flow running when it ran
// them (it goes with its page); a shared or service worker's (`long`, outliving pages) all into
// every flow it ran code in (`flows`), and every flow's where it ran some between flows (`all`). A
// worker that ends between two takes ran code roll never saw, unless roll paused it first
// (`frozen`, before a navigation of roll's own that takes its page away).
const workers = new Map();
// Every worker the browser said it made: each must be one roll covered.
const workersSeen = new Set();
// The scripts workers ran.
const workerUrls = new Set();
let coverDone = false;
const WORKER_KINDS = ["worker", "shared_worker", "service_worker"];
const coverWorker = async ({ sessionId: s, targetInfo: t, waitingForDebugger }, parent) => {
  const go = () => send("Runtime.runIfWaitingForDebugger", {}, s).catch(() => null);
  if (!covering || workers.has(t.targetId)) return go();
  // A shared worker's own workers outlive pages as it does.
  const long = t.type !== "worker" || [...workers.values()].some((p) => p.session === parent && p.long);
  const w = { session: s, long, ready: false, frozen: false, gone: false, flows: new Set(), all: false, ran: new Map(), urls: new Set(), whole: true };
  workers.set(t.targetId, w);
  // One already running when roll attached may have run code roll never saw.
  let ok = waitingForDebugger === true;
  try {
    if (ok) {
      await send("Debugger.enable", {}, s);
      await send("Debugger.setSkipAllPauses", { skip: true }, s);
      await send("Profiler.enable", {}, s);
      await send("Profiler.startPreciseCoverage", { callCount: true, detailed: false }, s);
      // Its own workers wait for roll as it did.
      if (t.type !== "service_worker") await send("Target.setAutoAttach", { autoAttach: true, waitForDebuggerOnStart: true, flatten: true, filter: [{ type: "worker" }] }, s);
    }
  } catch {
    ok = false;
  }
  if (!ok) offBy("worker not attached");
  w.ready = ok;
  await go();
};
listeners.add((m) => {
  const p = m.params || {};
  if (m.method === "Target.targetCreated" && WORKER_KINDS.includes(p.targetInfo?.type)) workersSeen.add(p.targetInfo.targetId);
  else if (m.method === "Target.attachedToTarget" && WORKER_KINDS.includes(p.targetInfo?.type)) coverWorker(p, m.sessionId);
  else if (m.method === "Target.detachedFromTarget") {
    for (const w of workers.values()) {
      if (w.session !== p.sessionId || w.gone) continue;
      w.gone = true;
      if (!w.frozen && !coverDone) offBy("worker ended");
    }
  }
});
// Before a navigation of roll's own: each dedicated worker paused (its page goes, and it with it),
// then what it ran since its last take taken, as what ran between flows. Paused, it runs nothing
// more; a call already under way stops at its first statement.
const freezeWorkers = async () => {
  for (const w of workers.values()) {
    if (w.long || w.gone || w.frozen || !w.ready) continue;
    try {
      await send("Debugger.setSkipAllPauses", { skip: false }, w.session);
      await send("Debugger.pause", {}, w.session);
      w.frozen = true;
    } catch {
      offBy("worker ended");
      continue;
    }
    await takeWorker(w, null);
  }
};
// Each script's line starts (UTF-16 offsets), by URL, while every load of it is the same text (by
// V8's hash); null: not one roll can place (too long, lines a map may count otherwise, changed).
const lineStarts = new Map();
const scriptHash = new Map();
// The scripts' ran ranges since the last take, by flow ("" between flows: every flow's).
const ranAt = Object.create(null);
listeners.add((m) => {
  if (m.method !== "Debugger.scriptParsed" || !covering) return;
  const p = m.params || {};
  if (typeof p.url !== "string" || !p.url) return;
  if (scriptMaps.size < 5000 && !scriptMaps.has(p.url)) scriptMaps.set(p.url, typeof p.sourceMapURL === "string" ? p.sourceMapURL : "");
  if (scriptHash.has(p.url) && scriptHash.get(p.url) !== p.hash) lineStarts.set(p.url, null);
  else if (scriptHash.size < 5000) scriptHash.set(p.url, p.hash);
});
// The ranges of a script's functions that ran (innermost count over 0), merged, or null: all of it.
const ranRanges = (functions) => {
  const rs = [];
  for (const f of functions) {
    for (const r of Array.isArray(f?.ranges) ? f.ranges : []) {
      if (Number.isInteger(r?.startOffset) && Number.isInteger(r?.endOffset) && r.endOffset > r.startOffset) rs.push([r.startOffset, r.endOffset, r.count > 0]);
    }
    if (rs.length > COV_FUNCTIONS) return null;
  }
  rs.sort((a, b) => a[0] - b[0] || b[1] - a[1]);
  const out = [];
  const add = (from, to) => {
    if (to <= from) return;
    const last = out[out.length - 1];
    if (last && last[1] >= from) last[1] = Math.max(last[1], to);
    else out.push([from, to]);
  };
  const stack = [];
  let at = 0;
  const close = (until) => {
    while (stack.length && stack[stack.length - 1][1] <= until) {
      const top = stack.pop();
      if (top[2]) add(at, top[1]);
      at = Math.max(at, top[1]);
    }
  };
  for (const r of rs) {
    close(r[0]);
    const top = stack[stack.length - 1];
    // Ranges nest; one that doesn't says nothing roll can place.
    if (top && r[1] > top[1]) return null;
    if (top?.[2]) add(at, r[0]);
    at = r[0];
    stack.push(r);
  }
  close(Infinity);
  return out;
};
// A script's line starts from its text, or null where a map may count its lines otherwise.
const startsOf = async (sessionId, scriptId) => {
  const r = await Promise.race([send("Debugger.getScriptSource", { scriptId }, sessionId).catch(() => null), sleep(5000).then(() => null)]);
  const text = r?.scriptSource;
  if (typeof text !== "string" || text.length > MAP_BYTES || /[\r\u2028\u2029]/.test(text)) return null;
  const starts = [0];
  for (let i = text.indexOf("\n"); i >= 0; i = text.indexOf("\n", i + 1)) starts.push(i + 1);
  return Int32Array.from(starts);
};
const take = async (sessionId) => {
  const r = await Promise.race([send("Profiler.takePreciseCoverage", {}, sessionId).catch(() => null), sleep(5000).then(() => null)]);
  return r && Array.isArray(r.result) ? r : null;
};
// The scripts that ran since the last take (the flow's when `flow` names one), added to its own,
// the page's and then each running worker's.
const takeCoverage = async (sessionId, flow) => {
  if (!covering) return;
  const c = flow ? covered[flow] : null;
  const r = await take(sessionId);
  if (flow && !c) return;
  if (!r) {
    if (c) c.whole = false;
    else linesOff = true;
  } else await fold(r, sessionId, (ranAt[flow || ""] ??= new Map()), c, false);
  for (const w of workers.values()) if (w.ready && !w.gone && !w.frozen) await takeWorker(w, flow);
};
const takeWorker = async (w, flow) => {
  const r = await take(w.session);
  if (!r) offBy("worker ended");
  else if (!w.long) await fold(r, w.session, (ranAt[flow || ""] ??= new Map()), flow ? covered[flow] : null, true);
  else if (await fold(r, w.session, w.ran, w, true)) {
    if (flow) w.flows.add(flow);
    else w.all = true;
  }
};
// A take's scripts from the preview's origin that ran: each one's URL in `c` (its `urls`, bounded)
// and its ranges added to `at`'s. Whether any did.
const fold = async (r, sessionId, at, c, worker) => {
  let any = false;
  for (const s of r.result) {
    if (typeof s.url !== "string" || !Array.isArray(s.functions) || !s.functions.some((f) => f?.ranges?.[0]?.count > 0)) continue;
    let u;
    try {
      u = new URL(s.url);
    } catch {
      continue;
    }
    if (u.origin !== ORIGIN || u.pathname.startsWith("/__roll/")) continue;
    any = true;
    if (worker) {
      if (workerUrls.size >= COV_URLS && !workerUrls.has(s.url)) offBy("too many worker scripts");
      else workerUrls.add(s.url);
    }
    if (c) {
      if (c.urls.size >= COV_URLS && !c.urls.has(s.url)) c.whole = false;
      else c.urls.add(s.url);
    }
    if (!lineStarts.has(s.url) && lineStarts.size < COV_URLS * 2) lineStarts.set(s.url, await startsOf(sessionId, s.scriptId));
    const ran = ranRanges(s.functions);
    const was = at.get(s.url);
    at.set(s.url, ran === null || was === null ? null : [...(was || []), ...ran]);
  }
  return any;
};
// A source map's `sources` (with its `sourceRoot`), each one's content's digest (or null), and its
// segments decoded (an index map's sections' too, at their offsets), or null.
const B64 = new Int8Array(128).fill(-1);
[..."ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"].forEach((ch, i) => (B64[ch.charCodeAt(0)] = i));
const digestOf = (text) => require("node:crypto").createHash("sha256").update(text, "utf8").digest("hex").slice(0, 16);
// Segments as [generated line, generated column, source index, original line] each, in four
// arrays; false where the mappings aren't ones roll can read whole.
const decodeMappings = (str, line0, col0, src0, seg) => {
  if (typeof str !== "string") return false;
  let line = 0, col = 0, src = 0, oline = 0, ocol = 0;
  const f = [0, 0, 0, 0, 0];
  for (let i = 0; i < str.length; ) {
    const ch = str.charCodeAt(i);
    if (ch === 59) {
      line++;
      col = 0;
      i++;
      continue;
    }
    if (ch === 44) {
      i++;
      continue;
    }
    let k = 0;
    while (i < str.length && str.charCodeAt(i) !== 44 && str.charCodeAt(i) !== 59) {
      if (k === 5) return false;
      let v = 0, shift = 0, d;
      do {
        if (i >= str.length || shift > 30) return false;
        const c = str.charCodeAt(i++);
        d = c < 128 ? B64[c] : -1;
        if (d < 0) return false;
        v += (d & 31) * 2 ** shift;
        shift += 5;
      } while (d & 32);
      f[k++] = v % 2 ? -(v - 1) / 2 : v / 2;
    }
    if (k !== 1 && k !== 4 && k !== 5) return false;
    col += f[0];
    if (k === 1) continue;
    src += f[1];
    oline += f[2];
    ocol += f[3];
    if (col < 0 || src < 0 || oline < 0 || ocol < 0) return false;
    if (seg.n >= COV_SEGMENTS) return false;
    seg.line[seg.n] = line0 + line;
    seg.col[seg.n] = line === 0 ? col0 + col : col;
    seg.src[seg.n] = src0 + src;
    seg.oline[seg.n] = oline;
    seg.n++;
  }
  return true;
};
const readMapJson = (text) => {
  let map;
  try {
    map = JSON.parse(text.replace(/^\)\]\}'[^\n]*\n/, ""));
  } catch {
    return null;
  }
  const out = { sources: [], digests: [], seg: { n: 0, line: new Int32Array(COV_SEGMENTS), col: new Int32Array(COV_SEGMENTS), src: new Int32Array(COV_SEGMENTS), oline: new Int32Array(COV_SEGMENTS) }, placed: true };
  const add = (m, line0, col0) => {
    if (!m || typeof m !== "object" || !Array.isArray(m.sources)) return false;
    const root = typeof m.sourceRoot === "string" ? m.sourceRoot.replace(/\/?$/, m.sourceRoot ? "/" : "") : "";
    const src0 = out.sources.length;
    for (const [i, s] of m.sources.entries()) {
      out.sources.push(typeof s === "string" ? root + s : "");
      const content = Array.isArray(m.sourcesContent) ? m.sourcesContent[i] : null;
      out.digests.push(typeof content === "string" ? digestOf(content) : null);
    }
    if (out.placed && !decodeMappings(m.mappings, line0, col0, src0, out.seg)) out.placed = false;
    return true;
  };
  if (Array.isArray(map?.sections)) {
    for (const s of map.sections) {
      const line0 = s?.offset?.line, col0 = s?.offset?.column;
      if (!Number.isInteger(line0) || !Number.isInteger(col0) || line0 < 0 || col0 < 0 || !add(s?.map, line0, col0)) return null;
    }
  } else if (!add(map, 0, 0)) return null;
  if (!out.placed) out.seg = null;
  else for (const k of ["line", "col", "src", "oline"]) out.seg[k] = out.seg[k].slice(0, out.seg.n);
  return out;
};
const readMap = async (href) => {
  if (href.startsWith("data:")) {
    const at = href.indexOf(",");
    if (at < 0 || href.length > MAP_BYTES * 2) return null;
    const body = href.slice(at + 1);
    try {
      return readMapJson(/;base64$/i.test(href.slice(0, at)) ? Buffer.from(body, "base64").toString("utf8") : decodeURIComponent(body));
    } catch {
      return null;
    }
  }
  let u;
  try {
    u = new URL(href);
  } catch {
    return null;
  }
  if (u.origin !== ORIGIN) return null;
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort(), 5000);
  try {
    const r = await fetch(u.href, { redirect: "error", signal: ctl.signal });
    if (!r.ok || Number(r.headers.get("content-length") || 0) > MAP_BYTES) return null;
    const reader = r.body.getReader();
    const parts = [];
    let n = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      n += value.length;
      if (n > MAP_BYTES) {
        ctl.abort();
        return null;
      }
      parts.push(value);
    }
    return readMapJson(Buffer.concat(parts).toString("utf8"));
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
};
// A script's segments' generated offsets (by its line starts), sorted, or null where one is past
// the script's text (the map isn't this script's).
const offsetsOf = (seg, starts) => {
  const order = new Int32Array(seg.n);
  const off = new Float64Array(seg.n);
  let sorted = true;
  for (let i = 0; i < seg.n; i++) {
    if (seg.line[i] >= starts.length) return null;
    off[i] = starts[seg.line[i]] + seg.col[i];
    order[i] = i;
    if (i && off[i] < off[i - 1]) sorted = false;
  }
  if (!sorted) order.sort((a, b) => off[a] - off[b]);
  return { order, off };
};
// Every line state of a file as said: runs of a count and a state, `.` past the last.
const runsOf = (states) => {
  let out = "";
  let last = states.length;
  while (last > 0 && !states[last - 1]) last--;
  for (let i = 0; i < last; ) {
    let j = i;
    while (j < last && states[j] === states[i]) j++;
    out += j - i + ".mr"[states[i]];
    i = j;
  }
  return out;
};
// Every flow's scripts mapped (20 s for all their maps, 8 at once), to $OUT.coverage.json.
const writeCoverage = async () => {
  if (!covering) return;
  coverDone = true;
  for (const id of workersSeen) if (!workers.has(id)) offBy("worker not attached");
  if (workersOff) for (const c of Object.values(covered)) c.whole = false;
  // A shared or service worker's scripts, all of them, count for every flow it ran code in.
  for (const w of workers.values()) {
    if (!w.long) continue;
    for (const flow of w.all ? Object.keys(covered) : w.flows) {
      const c = covered[flow];
      if (!c) continue;
      if (!w.whole) c.whole = false;
      for (const url of w.urls) {
        if (c.urls.size < COV_URLS || c.urls.has(url)) c.urls.add(url);
        else c.whole = false;
      }
      const at = (ranAt[flow] ??= new Map());
      for (const [url, ran] of w.ran) {
        const was = at.get(url);
        at.set(url, ran === null || was === null ? null : [...(was || []), ...ran]);
      }
    }
  }
  const shared = ranAt[""] || new Map();
  // What ran between flows is every flow's.
  for (const c of Object.values(covered)) {
    for (const url of shared.keys()) {
      if (c.urls.size < COV_URLS || c.urls.has(url)) c.urls.add(url);
      else c.whole = false;
    }
  }
  const urls = [...new Set(Object.values(covered).flatMap((c) => [...c.urls]))];
  const maps = new Map();
  const until = Date.now() + 20000;
  const queue = [...urls];
  const worker = async () => {
    while (queue.length && Date.now() < until) {
      const url = queue.shift();
      const ref = scriptMaps.get(url) || "";
      let href = null;
      try {
        href = ref ? new URL(ref, url).href : /\.[cm]?js$/.test(new URL(url).pathname) ? url.replace(/[?#].*$/, "") + ".map" : null;
      } catch {}
      maps.set(url, href ? await Promise.race([readMap(href), sleep(Math.max(0, until - Date.now())).then(() => undefined)]) : null);
    }
  };
  await Promise.all(Array.from({ length: 8 }, worker));
  for (const url of workerUrls) if (maps.get(url) === null) linesOff = workerUnmapped = true;
  // Each script's segments in generated order, where the map places them in this very text.
  const placed = new Map();
  for (const [url, m] of maps) {
    const starts = lineStarts.get(url);
    if (m && m.seg && starts) placed.set(url, offsetsOf(m.seg, starts));
  }
  const out = {};
  for (const [flow, c] of Object.entries(covered)) {
    const files = new Set();
    const unmapped = new Set();
    let whole = c.whole;
    // Each file's line states (0 `.`, 1 `m`, 2 `r`) and digest, as every script naming it says.
    const lines = new Map();
    const loose = new Set();
    const ran = ranAt[flow] || new Map();
    for (const url of c.urls) {
      const m = maps.get(url);
      if (m === undefined) whole = false;
      else if (m === null) unmapped.add(new URL(url).pathname.slice(0, 200));
      else for (const f of m.sources) if (f) files.add(f.slice(0, 601));
      if (!m || linesOff) continue;
      const p = placed.get(url);
      const own = ran.get(url), all = shared.get(url);
      if (!p || own === null || all === null) {
        for (const f of m.sources) loose.add(f);
        continue;
      }
      const ranges = [...(own || []), ...(all || [])].sort((a, b) => a[0] - b[0]);
      let k = 0;
      for (let i = 0; i < p.order.length; i++) {
        const s = p.order[i];
        const at = p.off[s];
        while (k < ranges.length && ranges[k][1] <= at) k++;
        const name = m.sources[m.seg.src[s]];
        if (!name) continue;
        const digest = m.digests[m.seg.src[s]];
        const line = m.seg.oline[s];
        if (!digest || line >= COV_LINES) {
          loose.add(name);
          continue;
        }
        let l = lines.get(name);
        if (!l) lines.set(name, (l = { digest, states: [] }));
        else if (l.digest !== digest) loose.add(name);
        // Ranges are merged: one starting at or before `at` that ends past it holds it.
        const state = k < ranges.length && ranges[k][0] <= at ? 2 : 1;
        if ((l.states[line] || 0) < state) l.states[line] = state;
      }
      // A file the map names with no code placed in this script is said by its other scripts.
    }
    if (files.size > COV_SOURCES) whole = false;
    const said = {};
    let bytes = 0;
    for (const [name, l] of lines) {
      if (loose.has(name)) continue;
      const states = Array.from(l.states, (x) => x || 0);
      const s = l.digest + ":" + runsOf(states);
      bytes += name.length + s.length;
      said[name.slice(0, 601)] = s;
    }
    out[flow] = whole ? { sources: [...files], unmapped: [...unmapped].slice(0, 20), lines: bytes <= LINES_BYTES ? said : {}, whole } : { sources: [], unmapped: [], whole };
    // Why workers turned its coverage (or its lines) off.
    const why = workersOff || (workerUnmapped ? "worker unmapped" : "");
    if (why) out[flow].why = why;
  }
  // Within the run's line: past it, the flows with the most lines say none.
  const room = 3.5 * (1 << 20);
  let size = JSON.stringify(out).length;
  for (const flow of Object.keys(out).sort((a, b) => JSON.stringify(out[b].lines || {}).length - JSON.stringify(out[a].lines || {}).length)) {
    if (size <= room) break;
    size -= JSON.stringify(out[flow].lines || {}).length - 2;
    out[flow].lines = {};
  }
  fs.writeFileSync(process.env.OUT + ".coverage.json", JSON.stringify(out));
};
// The project's modes ($MODES: name → {color_scheme, locale, timezone}; Chromatic's Modes): the
// first page taken again in each (`mode:<name>`), the emulation undone after.
const MODES = (() => {
  try {
    const m = JSON.parse(process.env.MODES || "{}");
    return m && typeof m === "object" ? m : {};
  } catch {
    return {};
  }
})();
const KEYS = { Enter: 13, Escape: 27, Tab: 9, ArrowDown: 40, ArrowUp: 38, ArrowLeft: 37, ArrowRight: 39, Space: 32, Backspace: 8 };
// A click's or a typing's time to the next paint (its handlers' work and the frame after them:
// most of what Interaction to Next Paint counts, in the lab; the browser's own Event Timing
// counts only a person's input), the slowest one of a state's steps kept in the checks' world.
const PAINTED = "requestAnimationFrame(() => setTimeout(() => { globalThis.__rollStepMs = Math.max(globalThis.__rollStepMs || 0, performance.now() - t0); }, 0));";
const step = async (sessionId, s, until) => {
  const left = () => Math.max(until - Date.now(), 0);
  const check = (params, sid) => Promise.race([checkIn(params, sid), sleep(left()).then(() => null)]);
  const sel = (x) => JSON.stringify(String(x));
  if (typeof s.click === "string") {
    const r = await check({ expression: `(() => { const el = document.querySelector(${sel(s.click)}); if (!el) return false; el.scrollIntoView({ block: "center" }); const t0 = performance.now(); el.click(); ${PAINTED} return true; })()`, returnByValue: true }, sessionId);
    return r?.result?.value === true ? null : `click ${s.click}: nothing matched`;
  }
  if (Array.isArray(s.type) && s.type.length === 2) {
    const [target, text] = s.type;
    const r = await check({
      expression: `(() => { const el = document.querySelector(${sel(target)}); if (!el || !("value" in el)) return false; el.focus();
        const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : el instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
        Object.getOwnPropertyDescriptor(proto, "value").set.call(el, ${sel(text)});
        const t0 = performance.now(); el.dispatchEvent(new Event("input", { bubbles: true })); el.dispatchEvent(new Event("change", { bubbles: true })); ${PAINTED} return true; })()`,
      returnByValue: true,
    }, sessionId);
    return r?.result?.value === true ? null : `type ${target}: nothing to type into`;
  }
  if (typeof s.press === "string" && KEYS[s.press]) {
    const key = s.press === "Space" ? " " : s.press;
    // A key that types (Enter is "\r": it submits a form, presses a focused button) goes down
    // with its text, as a person's does; one that doesn't, as a raw key.
    const text = s.press === "Enter" ? "\r" : key.length === 1 ? key : undefined;
    for (const type of [text ? "keyDown" : "rawKeyDown", "keyUp"]) await send("Input.dispatchKeyEvent", { type, key, code: s.press, windowsVirtualKeyCode: KEYS[s.press], text: type === "keyUp" ? undefined : text }, sessionId).catch(() => null);
    return null;
  }
  if (Array.isArray(s.choose) && s.choose.length === 2 && Number.isInteger(s.choose[1])) {
    const [target, n] = s.choose;
    const r = await check({
      expression: `(() => { const el = document.querySelector(${sel(target)}); if (!(el instanceof HTMLSelectElement) || ${n} < 1 || ${n} > el.options.length) return false; el.focus();
        const t0 = performance.now(); el.selectedIndex = ${n} - 1; el.dispatchEvent(new Event("input", { bubbles: true })); el.dispatchEvent(new Event("change", { bubbles: true })); ${PAINTED} return true; })()`,
      returnByValue: true,
    }, sessionId);
    return r?.result?.value === true ? null : `choose ${target}: no option ${n} there`;
  }
  if (typeof s.wait === "number") {
    await sleep(Math.min(Math.max(s.wait, 0), 5000));
    return null;
  }
  return "a step roll doesn't know";
};
// One step of a flow: its element waited for (5 s at most), then done as a state's step is. A
// typed step without its value is never typed. What stopped it, if anything: {why, waited}
// (`waited`: what it waited for never came, an element or an assertion).
const flowStep = async (sessionId, s, until) => {
  const target = typeof s.click === "string" ? s.click : Array.isArray(s.type) ? s.type[0] : Array.isArray(s.press) ? s.press[0] : null;
  let came = true;
  if (typeof target === "string") {
    const by = Math.min(until, Date.now() + 5000);
    came = false;
    while (Date.now() < by) {
      const r = await checkIn({ expression: `!!document.querySelector(${JSON.stringify(target)})`, returnByValue: true }, sessionId).catch(() => null);
      if (r?.result?.value === true) {
        came = true;
        break;
      }
      await sleep(100);
    }
  }
  const said = (why) => (why ? { why, waited: !came } : null);
  if (typeof s.click === "string") return said(await step(sessionId, { click: s.click }, until));
  if (Array.isArray(s.type) && s.type.length === 2) return said(typeof s.type[1] === "string" ? await step(sessionId, { type: s.type }, until) : `type ${s.type[0]}: its value wasn't kept; give one in the flow`);
  if (Array.isArray(s.press) && s.press.length === 2 && typeof s.press[0] === "string") {
    const r = await checkIn({ expression: `(() => { const el = document.querySelector(${JSON.stringify(s.press[0])}); if (!el) return false; el.focus(); return true; })()`, returnByValue: true }, sessionId).catch(() => null);
    return said(r?.result?.value === true ? await step(sessionId, { press: s.press[1] }, until) : `press ${s.press[0]}: nothing matched`);
  }
  if (typeof s.scroll === "number") {
    await checkIn({ expression: `scrollTo(0, ${Math.max(0, Math.min(Math.floor(s.scroll), 100000))})`, returnByValue: true }, sessionId).catch(() => null);
    await sleep(150);
    return null;
  }
  if (typeof s.wait === "number") return said(await step(sessionId, { wait: s.wait }, until));
  // An assertion: waited for up to 5 s (the page may still be answering the step before), then
  // failed. Its words and selector go in as JSON string literals, only ever compared.
  const holds = ASSERTS.find(([k]) => typeof s[k] === "string");
  if (holds) {
    const [k, test, said] = holds;
    const by = Math.min(until, Date.now() + 5000);
    let got = null;
    for (;;) {
      got = await checkIn({ expression: test(JSON.stringify(s[k])), returnByValue: true }, sessionId).catch(() => null);
      if (got?.result?.value === true || Date.now() >= by) break;
      await sleep(100);
    }
    if (got?.result?.value === true) return null;
    const now = k === "path" ? await checkIn({ expression: "location.pathname", returnByValue: true }, sessionId).catch(() => null) : null;
    return { why: said(s[k], String(now?.result?.value ?? "").slice(0, 100)), waited: true };
  }
  return { why: "a step roll doesn't know", waited: false };
};
// A flow's assertions: [key, the check's expression for its JSON-quoted value, what a failure says].
// Shown means it has a box (`display: none` and detached aren't).
const SHOWN = (sel) => `[...document.querySelectorAll(${sel})].some((el) => el.getClientRects().length > 0)`;
const ASSERTS = [
  ["text", (t) => `(() => { const w = (x) => String(x).replace(/\\s+/g, " ").trim(); return !!document.body && w(document.body.innerText).includes(w(${t})); })()`, (t) => `text "${t}" isn't on the page`],
  ["present", (sel) => SHOWN(sel), (sel) => `present ${sel}: nothing shown matches`],
  ["absent", (sel) => `!(${SHOWN(sel)})`, (sel) => `absent ${sel}: still shown`],
  ["path", (p) => `location.pathname === ${p}`, (p, now) => `path is ${p}: it's ${now}`],
];
// Whether the page is still loading: a request its document sent in the last 10 s, during this
// step or the two before it, unanswered; or its document not loaded yet (or unreadable: a page
// between documents).
const loading = async (sessionId) => {
  const now = Date.now();
  if ([...unanswered.values()].some((r) => now - r.at < 10000 && r.step >= stepNo - 2 && (loader == null || r.loader === loader))) return true;
  const r = await checkIn({ expression: "document.readyState", returnByValue: true }, sessionId).catch(() => null);
  return r?.result?.value !== "complete";
};
// Whether the page is still on the preview's origin (a flow's page may have left it).
const onOrigin = async (sessionId) => {
  const here = await checkIn({ expression: "location.origin", returnByValue: true }, sessionId).catch(() => null);
  return here?.result?.value === new URL(process.env.URL).origin;
};
// A failed flow's recording ($RECORD), taken once, where it stopped, while its page is still the
// preview's (another origin's page is another site's): the recorder's JSON, bounded, and when each
// of its steps started on that page's clock (a step before its document began isn't on it). The
// page answers in its own world, so the JSON is only ever read as its word; 5 s at most.
const keepRecording = async (sessionId, live) => {
  if (!RECORD || !live || recordings.has(live.name) || recordings.size >= REC_FLOWS || !(await onOrigin(sessionId))) return;
  const expression = `(async () => { const r = window[${JSON.stringify(REC_NAME)}]; const b = r && r.take(location.pathname); return b ? await b.text() : null; })()`;
  const took = await Promise.race([send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, sessionId).catch(() => null), sleep(5000).then(() => null)]);
  const json = took?.result?.value;
  if (typeof json !== "string" || Buffer.byteLength(json) > 2 << 20 || recordingBytes + Buffer.byteLength(json) > REC_BYTES) return;
  try {
    JSON.parse(json);
  } catch {
    return;
  }
  const origin = (await checkIn({ expression: "performance.timeOrigin", returnByValue: true }, sessionId).catch(() => null))?.result?.value;
  if (typeof origin !== "number" || !Number.isFinite(origin)) return;
  const steps = live.marks.map((m) => ({ n: m.n, t: Math.round(m.at - origin) })).filter((s) => s.t >= 0);
  recordingBytes += Buffer.byteLength(json);
  recordings.set(live.name, { steps, json });
};
// A flow's replay ($FLOWS' `live`: {name, i, shots, until, failed, marks}) on from where it is to its
// `k`th checkpoint: null, or what stopped it ({why, at, timing}: `at` the step that failed, 1 on,
// of its steps as listed, none where roll stopped it before a value to give; `timing`: its 20 s
// ran out, or a wait did while the page was still loading). Its 20 s are the whole flow's.
const replayFlow = async (sessionId, flow, live, k) => {
  const steps = (Array.isArray(flow.steps) ? flow.steps : []).slice(0, 30);
  while (live.i < steps.length) {
    const s = steps[live.i++];
    const at = live.i;
    if (s === "shot") {
      if (++live.shots >= k) return null;
      continue;
    }
    // When it started, for its recording's timeline (the browser's clock, the page's later).
    live.marks.push({ n: at, at: Date.now() });
    if (Date.now() > live.until) return { why: "its 20 s were up", at, timing: true };
    // Never a step on a page another origin serves (a link away, a redirect).
    if (!(await onOrigin(sessionId))) return { why: "the page left the preview's origin", at };
    stepNo++;
    const failed = await flowStep(sessionId, s || {}, live.until);
    if (failed) return { why: failed.why, at, timing: Date.now() >= live.until || (failed.waited && (await loading(sessionId))) };
    await sleep(150);
  }
  return { why: typeof flow.stop === "string" ? flow.stop.slice(0, 200) : "its steps ended before this checkpoint", at: null };
};
const still = async (sessionId) => {
  await send("Runtime.evaluate", { expression: STILL }, sessionId).catch(() => null);
  await sleep(100);
};
// Whether the page moves by itself (Argos's and Chromatic's flake detection): a second capture a
// second after the first, stilled as it was. Chrome encodes the same pixels the same way, so
// different data is a page that changed with nobody touching it (a clock, a carousel, an
// animation `hide` didn't name), and a visual change there may be only that.
const moves = async (sessionId, first) => {
  await sleep(1000);
  const again = await send("Page.captureScreenshot", { format: "png" }, sessionId).catch(() => null);
  return !!again && again.data !== first.data;
};
// Storybook's stories ($STORIES: where the service serves Storybook, "/" or "/storybook/";
// Chromatic's stories), in a run of their own: its index (`index.json`, Storybook 7 and later;
// `stories.json` before), the first 40 stories (docs left out), each loaded alone
// (`iframe.html?id=…&viewMode=story`) at the desktop width and captured clipped to what it
// rendered (with a margin, at most 1280 by 2000), to $OUT.story.<n>.png; which story each is and
// what went wrong while it rendered, to $OUT.stories.json. 100 s in all. The index is the
// preview's code's: roll checks each id again.
const STORY_ID = /^[a-z0-9][a-z0-9-]{0,99}--[a-z0-9][a-z0-9-]{0,99}$/;
const ROOT_BOX = `JSON.stringify((() => {
  const root = document.querySelector("#storybook-root") || document.querySelector("#root");
  if (!root || !root.firstElementChild) return null;
  let x1 = Infinity, y1 = Infinity, x2 = -Infinity, y2 = -Infinity;
  for (const el of root.children) {
    const b = el.getBoundingClientRect();
    if (b.width <= 0 || b.height <= 0) continue;
    x1 = Math.min(x1, b.left + scrollX); y1 = Math.min(y1, b.top + scrollY);
    x2 = Math.max(x2, b.right + scrollX); y2 = Math.max(y2, b.bottom + scrollY);
  }
  return x2 > x1 && y2 > y1 ? { x: x1, y: y1, w: x2 - x1, h: y2 - y1 } : null;
})())`;
// A story's interaction test as Storybook ran it (Chromatic's interaction tests): its render in
// Storybook's own preview (`__STORYBOOK_PREVIEW__.storyRenders`, 7 and later; read in the page's
// own world, `pageSays`), "failed" when it
// threw (its `play` function or its render: phase `errored`), "passed" when a `play` function ran
// to its end, "pending" while it runs, "none" without one.
const PLAY = (id) => `(() => {
  const p = globalThis.__STORYBOOK_PREVIEW__;
  const r = p && Array.isArray(p.storyRenders) ? p.storyRenders.find((x) => x && x.id === ${JSON.stringify(id)}) : null;
  if (!r) return "none";
  if (r.phase === "errored") return "failed";
  if (!(r.story && r.story.playFunction)) return "none";
  if (["played", "completing", "completed", "afterEach", "finished"].includes(r.phase)) return "passed";
  return r.phase === "aborted" ? "none" : "pending";
})()`;
// Where a failed one stopped, from Storybook's interactions log (the instrumenter's state, on
// the frame itself when it's opened alone: `__STORYBOOK_ADDON_INTERACTIONS_INSTRUMENTER_STATE__`,
// by story id, its `calls`): the call whose status is `error`, as its path and method (a chained
// call's path names the call it hangs off by id: `expect(el).toBeVisible()` is `expect.toBeVisible`).
const PLAY_STEP = (id) => `(() => {
  const st = (globalThis.__STORYBOOK_ADDON_INTERACTIONS_INSTRUMENTER_STATE__ || {})[${JSON.stringify(id)}];
  const calls = st && Array.isArray(st.calls) ? st.calls : [];
  const c = calls.find((x) => x && String(x.status).toLowerCase() === "error");
  if (!c) return "";
  const named = (p) => (typeof p === "string" ? p : p && typeof p === "object" ? (calls.find((x) => x && x.id === p.__callId__) || {}).method : "");
  const path = Array.isArray(c.path) ? c.path.map(named).filter((p) => typeof p === "string" && p).join(".") : "";
  return ((path ? path + "." : "") + String(c.method || "")).slice(0, 120);
})()`;
// touched-first: start
// Stories the change touched first (Chromatic's TurboSnap): a story whose own file the change
// changed, then one that imports a changed file from anywhere (through the bundler's module
// graph, `stats`: Storybook's `--stats-json`, `preview-stats.json`, each module's `name` and the
// `reasons` that import it), then one beside a file it changed (its component, its styles), then
// the rest in the index's order. `changed` are paths in the repo; a story's `importPath` and a
// module's name are its project's (`./src/Button.stories.tsx`), so a path matches by its end.
// The graph is the preview's code's: it only orders, and its walk is bounded.
const scored = (listed, changed, stats, first = []) => {
  const norm = (p) => String(p || "").replace(/ \+ \d+ modules?$/, "").replace(/[?#].*$/, "").replace(/^\.\//, "").replace(/^\/+/, "");
  const ends = (path, tail) => !!tail && (path === tail || path.endsWith("/" + tail));
  const dir = (p) => (p.includes("/") ? p.slice(0, p.lastIndexOf("/")) : "");
  const touched = (name) => changed.some((c) => ends(c, name));
  // Who imports whom, at most 200,000 edges; then up from what the change touched.
  const importers = new Map();
  let edges = 0;
  const modules = Array.isArray(stats?.modules) ? stats.modules.slice(0, 50000) : [];
  for (const m of modules) {
    const names = [m?.name, ...(Array.isArray(m?.modules) ? m.modules.slice(0, 200).map((x) => x?.name) : [])].map(norm).filter(Boolean);
    for (const r of Array.isArray(m?.reasons) ? m.reasons.slice(0, 1000) : []) {
      const by = norm(r?.moduleName);
      if (!by || ++edges > 200000) continue;
      for (const n of names) (importers.get(n) || importers.set(n, new Set()).get(n)).add(by);
    }
  }
  const reached = new Set([...importers.keys()].filter(touched));
  for (const queue = [...reached]; queue.length && reached.size < 50000; ) {
    for (const by of importers.get(queue.pop()) || []) {
      if (!reached.has(by)) reached.add(by), queue.push(by);
    }
  }
  const score = (e) => {
    // Asked for first (a default branch's preview: the stories the open changes took).
    if (first.includes(e.id)) return 4;
    const own = norm(e.importPath);
    if (!own) return 0;
    if (touched(own)) return 3;
    if (reached.has(own)) return 2;
    const d = dir(own);
    return d && changed.some((c) => ends(dir(c), d)) ? 1 : 0;
  };
  return listed.map((e, i) => [score(e), i, e]).sort((a, b) => b[0] - a[0] || a[1] - b[1]);
};
const touchedFirst = (listed, changed, stats, first = []) => scored(listed, changed, stats, first).map((x) => x[2]);
// The change touched it: its own file, or (through the module graph) a file it imports; without
// a graph, a file beside it too, the only sign a component's change reaches its story.
const touchedBy = (score, stats) => score === 3 || score === 2 || (score === 1 && !stats);
// touched-first: end
// The stories to take before the rest ($STORIES_FIRST, roll's: a default branch's preview takes
// those the open changes took and it hasn't, so each has main's to be compared with).
const FIRST = (() => {
  try {
    const f = JSON.parse(process.env.STORIES_FIRST || "[]");
    return Array.isArray(f) ? f.filter((i) => typeof i === "string" && STORY_ID.test(i)).slice(0, 40) : [];
  } catch {
    return [];
  }
})();
// The paths the change touched ($STORIES_CHANGED, roll's: the repo's, since the default branch).
const CHANGED = (() => {
  try {
    const c = JSON.parse(process.env.STORIES_CHANGED || "[]");
    return Array.isArray(c) ? c.filter((p) => typeof p === "string").slice(0, 2000) : [];
  } catch {
    return [];
  }
})();
const stories = async (sessionId) => {
  const base = new URL(process.env.STORIES, process.env.URL);
  let entries = [];
  for (const name of ["index.json", "stories.json"]) {
    try {
      const r = await fetch(new URL(name, base), { signal: AbortSignal.timeout(10000) });
      const text = r.ok ? await r.text() : "";
      if (!text || text.length > 8 << 20) continue;
      const j = JSON.parse(text);
      entries = Object.values((j && (j.entries || j.stories)) || {});
      if (entries.length) break;
    } catch {}
  }
  // Its module graph, when it was built with `--stats-json` (only worth reading for a change).
  let stats = null;
  if (CHANGED.length) {
    try {
      const r = await fetch(new URL("preview-stats.json", base), { signal: AbortSignal.timeout(15000) });
      const text = r.ok && Number(r.headers.get("content-length") || 0) <= 64 << 20 ? await r.text() : "";
      if (text && text.length <= 64 << 20) stats = JSON.parse(text);
    } catch {}
  }
  // The ones the change touched first, so the 40 a run takes are those that matter.
  const ranked = scored(entries.filter((e) => e && typeof e.id === "string" && STORY_ID.test(e.id) && (e.type == null || e.type === "story")), CHANGED, stats, FIRST);
  // This container's share when several take them (`$STORIES_SHARD`, `i/k`: every k-th from the
  // i-th), so each takes its part of the ones that matter first.
  const [shard, shards] = (() => {
    const m = /^([0-3])\/([1-4])$/.exec(process.env.STORIES_SHARD || "");
    return m && +m[1] < +m[2] ? [+m[1], +m[2]] : [0, 1];
  })();
  const listed = ranked.map((x) => x[2]).filter((_, n) => n % shards === shard);
  const touched = new Set(ranked.filter(([score]) => touchedBy(score, stats)).map((x) => x[2].id));
  const picked = listed.slice(0, 40);
  const out = [];
  const until = Date.now() + 100000;
  for (const e of picked) {
    if (Date.now() > until) break;
    const before = errors.length + failed.length;
    const done = once("Page.loadEventFired");
    await send("Page.navigate", { url: new URL(`iframe.html?id=${e.id}&viewMode=story`, base).href }, sessionId);
    await Promise.race([done, sleep(10000)]);
    // A story renders after the load: until its root holds something, 3 s at most.
    let box = null;
    for (let i = 0; i < 30 && !box; i++) {
      const r = await check({ expression: ROOT_BOX, returnByValue: true }, sessionId);
      try {
        box = JSON.parse(r?.result?.value || "null");
      } catch {}
      if (!box) await sleep(100);
    }
    // Its play function runs on render: until it ends (5 s at most), so the picture is after it.
    let play = null;
    for (let i = 0; i < 50 && Date.now() < until; i++) {
      const r = await pageSays({ expression: PLAY(e.id), returnByValue: true }, sessionId);
      const v = r?.result?.value;
      if (v === "passed" || v === "failed") {
        play = v;
        break;
      }
      if (v !== "pending") break;
      await sleep(100);
    }
    await still(sessionId);
    const m = 8;
    const ok = box && [box.x, box.y, box.w, box.h].every(Number.isFinite);
    const clip = ok ? { x: Math.max(0, box.x - m), y: Math.max(0, box.y - m), width: Math.min(box.w + 2 * m, 1280), height: Math.min(box.h + 2 * m, 2000), scale: 1 } : null;
    const shot = await send("Page.captureScreenshot", clip ? { format: "png", clip, captureBeyondViewport: true } : { format: "png" }, sessionId).catch(() => null);
    if (!shot) continue;
    fs.writeFileSync(`${process.env.OUT}.story.${out.length}.png`, Buffer.from(shot.data, "base64"));
    // Its accessibility too (Chromatic's accessibility tests): axe on the story alone, while more
    // than 30 s of the run are left, so a big Storybook still gets its pictures. 8 KB at most,
    // without the elements' places (nobody visits a story through the toolbar).
    const a11y = until - Date.now() > 30000 ? await axeReport(sessionId).catch(() => null) : null;
    if (a11y && Array.isArray(a11y.issues)) for (const i of a11y.issues) delete i.selector;
    const said = { id: e.id, errors: errors.length + failed.length - before };
    if (play) said.play = play;
    // What it threw, as Storybook's frame shows it (its error display, `#error-message`: the DOM,
    // so read in the isolated world), one line of 300 characters at most.
    if (play === "failed") {
      const m = await check({ expression: `(document.querySelector("#error-message")?.textContent || "").replace(/\\s+/g, " ").trim().slice(0, 300)`, returnByValue: true }, sessionId);
      if (typeof m?.result?.value === "string" && m.result.value) said.play_error = m.result.value;
      const at = await pageSays({ expression: PLAY_STEP(e.id), returnByValue: true }, sessionId);
      if (typeof at?.result?.value === "string" && at.result.value) said.play_step = at.result.value;
    }
    if (a11y && JSON.stringify(a11y).length <= 8000) said.a11y = a11y;
    out.push(said);
  }
  // And what it didn't take (past the first 40, or out of its time), so roll can say so.
  const left = listed.filter((e) => !out.some((o) => o.id === e.id)).map((e) => e.id);
  // Of those, the ones the change touched: unreviewed, so the visual review holds on them.
  const touched_left = left.filter((id) => touched.has(id)).length;
  // And how many the change touched in all, and of those this run took: a share that failed is
  // what the others neither took nor left.
  const touched_taken = out.filter((o) => touched.has(o.id)).length;
  fs.writeFileSync(process.env.OUT + ".stories.json", JSON.stringify({ stories: out, left: left.length, first_left: left.slice(0, 10), touched_left, touched_total: touched.size, touched_taken, by_files: CHANGED.length > 0 && !stats }));
};
// A run an agent asked for ($TRY: {path, steps}; roll previews' `…/try`): the page loaded, its
// steps taken as a page state's are (10 at most, 15 s), then its picture to $OUT, and to
// $OUT.try.json its status, the step that found nothing, its visible text (its own line breaks
// kept) and what went wrong on the way.
// The app's own sign-in ($LOGIN_FILE: {page, steps}, a trusted preview's, its typed values put
// in by roll): the file goes once read, the steps taken on its page (15 s at most; the first that
// finds nothing ends them), and what the sign-in page went through counts for no page. Where it
// went and where it stopped, or null for none.
const signIn = async (sessionId) => {
  let login = null;
  try {
    login = JSON.parse(fs.readFileSync(process.env.LOGIN_FILE || "", "utf8"));
  } catch {}
  try {
    fs.unlinkSync(process.env.LOGIN_FILE || "");
  } catch {}
  if (!login || typeof login.page !== "string" || !/^\/(?!\/)[^\s#"'`\\]{0,199}$/.test(login.page)) return null;
  const at = once("Page.loadEventFired");
  await send("Page.navigate", { url: new URL(login.page, process.env.URL).href }, sessionId);
  await Promise.race([at, sleep(15000)]);
  await sleep(300);
  const until = Date.now() + 15000;
  let stopped = null;
  for (const s of (Array.isArray(login.steps) ? login.steps : []).slice(0, 10)) {
    if (Date.now() > until) break;
    stopped = await step(sessionId, s || {}, until);
    if (stopped) break;
    await sleep(150);
  }
  const page = login.page;
  login = null;
  // Its last step usually submits: what that loads, settled.
  await sleep(1500);
  errors.length = 0;
  failed.length = 0;
  return { page, stopped };
};
const tryIt = async (sessionId) => {
  // Signed in first, as the screenshots are (`checks.login`).
  const signed = await signIn(sessionId);
  let t = {};
  try {
    t = JSON.parse(process.env.TRY_FILE ? fs.readFileSync(process.env.TRY_FILE, "utf8") : process.env.TRY);
  } catch {}
  const path = typeof t.path === "string" && /^\/(?!\/)[^\s#"'`\\]{0,199}$/.test(t.path) ? t.path : "/";
  let status = 0;
  listeners.add((m) => {
    if (m.method === "Network.responseReceived" && m.params?.type === "Document" && !status) status = m.params.response?.status || 0;
  });
  const done = once("Page.loadEventFired");
  await send("Page.navigate", { url: new URL(path, process.env.URL).href }, sessionId);
  await Promise.race([done, sleep(15000)]);
  await sleep(300);
  let stepFailed = null;
  const until = Date.now() + 15000;
  for (const s of (Array.isArray(t.steps) ? t.steps : []).slice(0, 10)) {
    if (Date.now() > until) break;
    stepFailed = await step(sessionId, s || {}, until);
    if (stepFailed) break;
    await sleep(150);
  }
  await sleep(300);
  await still(sessionId);
  const shot = await send("Page.captureScreenshot", { format: "png" }, sessionId).catch(() => null);
  if (shot) fs.writeFileSync(process.env.OUT, Buffer.from(shot.data, "base64"));
  const r = await check({ expression: `JSON.stringify(document.body ? String(document.body.innerText || "").slice(0, 40000) : "")`, returnByValue: true }, sessionId);
  let text = "";
  try {
    text = JSON.parse(r?.result?.value || '""');
  } catch {}
  const login = signed && (signed.stopped ? `signing in stopped at ${signed.stopped}: the page is the signed-out one` : `signed in through ${signed.page} first`);
  fs.writeFileSync(process.env.OUT + ".try.json", JSON.stringify({ status, step_failed: stepFailed, text, errors: [...errors, ...failed].slice(0, 20), login }));
};
(async () => {
  const { targetId } = await send("Target.createTarget", { url: "about:blank" });
  const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
  await send("Page.enable", {}, sessionId);
  // A renderer that crashed answers nothing: what waits on it fails now, so its page is said as
  // broken and the next one loads in a new one.
  await send("Inspector.enable", {}, sessionId).catch(() => null);
  listeners.add((m) => {
    if (m.method !== "Inspector.targetCrashed") return;
    for (const [id, { fail }] of [...pending]) {
      pending.delete(id);
      fail(new Error("the page's renderer crashed"));
    }
  });
  // A dialog (`alert`, `confirm`, a "leave this page?") would hold the page until answered:
  // dismissed at once, as Playwright does.
  listeners.add((m) => {
    if (m.method === "Page.javascriptDialogOpening") send("Page.handleJavaScriptDialog", { accept: false }, sessionId).catch(() => null);
  });
  await send("Runtime.enable", {}, sessionId);
  await send("Network.enable", {}, sessionId);
  // Where this browser isn't in the service's network (a task of its own on the fleet) it comes
  // in through roll's proxy as a visitor does: the run's key ($COOKIES_FILE: [{name, value,
  // url}], removed once read) as a cookie of each of the preview's hosts alone, which no page's
  // script reads. Without the file nothing is set.
  if (process.env.COOKIES_FILE) {
    let cookies = [];
    try {
      cookies = JSON.parse(fs.readFileSync(process.env.COOKIES_FILE, "utf8"));
    } catch {}
    try {
      fs.unlinkSync(process.env.COOKIES_FILE);
    } catch {}
    for (const c of (Array.isArray(cookies) ? cookies : []).slice(0, 50)) {
      if (!c || typeof c.name !== "string" || typeof c.value !== "string" || typeof c.url !== "string") continue;
      await send("Network.setCookie", { name: c.name, value: c.value, url: c.url, path: "/", httpOnly: true, secure: c.url.startsWith("https:"), sameSite: "Lax" }, sessionId).catch(() => null);
    }
  }
  // What the pages served (documents, the origin's own scripts, fetch and XHR answers), for roll
  // to look for the preview's secret values in (this run is never given them): at most 40
  // bodies, 2 MiB each and 8 MiB in all, to $OUT.bodies.json. Paths only, never a query.
  const served = [];
  let servedBytes = 0;
  const servedWanted = new Map();
  const origin = new URL(process.env.URL).origin;
  listeners.add((m) => {
    const p = m.params || {};
    if (m.method === "Network.responseReceived" && ["Document", "Script", "XHR", "Fetch"].includes(p.type) && p.response?.status < 400) {
      try {
        const u = new URL(p.response.url);
        if (u.origin === origin) servedWanted.set(p.requestId, u.pathname);
      } catch {}
    } else if (m.method === "Network.loadingFinished" && servedWanted.has(p.requestId)) {
      const path = servedWanted.get(p.requestId);
      servedWanted.delete(p.requestId);
      // Each path once (a reload serves it again).
      if (served.length >= 40 || servedBytes >= 8 << 20 || (p.encodedDataLength || 0) > 4 << 20 || served.some((x) => x.path === path)) return;
      send("Network.getResponseBody", { requestId: p.requestId }, sessionId)
        .then((b) => {
          const bytes = Buffer.from(b.body || "", b.base64Encoded ? "base64" : "utf8");
          if (bytes.length > 2 << 20 || served.length >= 40 || servedBytes + bytes.length > 8 << 20 || served.some((x) => x.path === path)) return;
          servedBytes += bytes.length;
          served.push({ path: path.slice(0, 200), b64: bytes.toString("base64") });
        })
        .catch(() => {});
    }
  });
  if (COVERAGE) {
    // A `debugger` statement never pauses the page: coverage only reads what ran.
    covering = true;
    try {
      await send("Debugger.enable", {}, sessionId);
      await send("Debugger.setSkipAllPauses", { skip: true }, sessionId);
      await send("Profiler.enable", {}, sessionId);
      await send("Profiler.startPreciseCoverage", { callCount: true, detailed: false }, sessionId);
    } catch {
      covering = false;
    }
    // Every worker held at its start until its coverage is on: the page's own (dedicated), and the
    // browser's (shared, service), as Playwright attaches them; and each one the browser makes
    // seen, so one roll didn't attach to says no lines.
    const attach = (filter, on) => send("Target.setAutoAttach", { autoAttach: true, waitForDebuggerOnStart: true, flatten: true, filter }, on).catch(() => offBy("worker not attached"));
    await attach([{ type: "worker" }], sessionId);
    await attach([{ type: "shared_worker" }, { type: "service_worker" }]);
    await send("Target.setDiscoverTargets", { discover: true, filter: WORKER_KINDS.map((type) => ({ type })) }).catch(() => offBy("worker not attached"));
  }
  mainFrame = (await send("Page.getFrameTree", {}, sessionId)).frameTree.frame.id;
  // In the checks' world, made with each document before its first script.
  await send("Page.addScriptToEvaluateOnNewDocument", { source: VITALS, worldName: WORLD }, sessionId).catch(() => null);
  // The recorder in the page's own world, as a person's page has it (it hears the page's console
  // and the shadow roots it attaches), once its document is parsed, under a name only roll knows.
  if (RECORDER) {
    const source = `(() => { const make = (${RECORDER}\n); const go = () => { try { Object.defineProperty(window, ${JSON.stringify(REC_NAME)}, { value: make(null, false, true) }); } catch {} }; if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", go, { once: true }); else go(); })()`;
    await send("Page.addScriptToEvaluateOnNewDocument", { source }, sessionId).catch(() => null);
  }
  if (process.env.STORIES) {
    await stories(sessionId);
    chrome.kill();
    process.exit(0);
  }
  if (process.env.TRY) {
    await tryIt(sessionId);
    chrome.kill();
    process.exit(0);
  }
  // Signed in first, so every page, state, crop and timing after it is the signed-in one: its
  // cookies stay in this browser. What it said is the report's `login`.
  const signed = await signIn(sessionId);
  const loginSaid = signed && (signed.stopped ? `signing in stopped at ${signed.stopped}: its pages are the signed-out ones` : `signed in through ${signed.page} before its pages`);
  const loaded = once("Page.loadEventFired");
  await freezeWorkers();
  await send("Page.navigate", { url: process.env.URL }, sessionId);
  await Promise.race([loaded, sleep(45000)]);
  await sleep(300);
  const speed = await check({ expression: SPEED, returnByValue: true }, sessionId);
  await still(sessionId);
  const shot = await send("Page.captureScreenshot", { format: "png" }, sessionId);
  fs.writeFileSync(process.env.OUT, Buffer.from(shot.data, "base64"));
  let report = {};
  try {
    report = JSON.parse(speed?.result?.value || "{}");
  } catch {}
  report.unstable = await moves(sessionId, shot);
  // Copies: what's caught later (the link check's own requests, other pages) isn't this page's.
  report.errors = errors.slice();
  report.failed = failed.slice();
  const links = PAGES_ONLY ? null : await Promise.race([check({ expression: LINKS, awaitPromise: true, returnByValue: true }, sessionId), sleep(30000).then(() => null)]);
  try {
    report.links = JSON.parse(links?.result?.value || "null");
  } catch {}
  const seo = await check({ expression: SEO, returnByValue: true }, sessionId);
  try {
    report.seo = JSON.parse(seo?.result?.value || "null");
  } catch {}
  if (TIMES) {
    const times = await Promise.race([check({ expression: TIMES, awaitPromise: true, returnByValue: true }, sessionId), sleep(25000).then(() => null)]);
    try {
      report.endpoints = JSON.parse(times?.result?.value || "[]");
    } catch {}
  }
  if (API) {
    const api = await Promise.race([check({ expression: API, awaitPromise: true, returnByValue: true }, sessionId), sleep(6000).then(() => null)]);
    try {
      report.api = JSON.parse(api?.result?.value || "null");
    } catch {}
  }
  report.a11y = PAGES_ONLY ? null : await axeReport(sessionId);
  if (!report.a11y && !PAGES_ONLY) {
    const a11y = await check({ expression: A11Y, returnByValue: true }, sessionId);
    try {
      report.a11y = JSON.parse(a11y?.result?.value || "null");
    } catch {}
  }
  if (loginSaid) report.login = loginSaid;
  fs.writeFileSync(process.env.OUT + ".json", JSON.stringify(report));
  // The same page at a phone's width (390 × 844, at twice the density), to $OUT.phone.png. Best
  // effort: the desktop one is kept whatever happens here.
  try {
    if (PAGES_ONLY) throw new Error("pages only");
    await send("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 2, mobile: true }, sessionId);
    const again = once("Page.loadEventFired");
    await send("Page.reload", {}, sessionId);
    await Promise.race([again, sleep(30000)]);
    await sleep(300);
    await still(sessionId);
    const phone = await send("Page.captureScreenshot", { format: "png" }, sessionId);
    fs.writeFileSync(process.env.OUT + ".phone.png", Buffer.from(phone.data, "base64"));
  } catch {}
  // The project's other pages ($PAGES, paths roll checked), at the desktop width, and the first
  // page at its other widths (`@768`), each to $OUT.<n>.png, and what went wrong while each
  // loaded to $OUT.pages.json. Best effort too.
  const pages = [];
  // The flow being replayed: each of its checkpoints after the first goes on from where the one
  // before left the page (its steps run once: an order placed once), and once it failed, the
  // rest are taken where it stopped.
  let live = null;
  let asked = [];
  try {
    asked = JSON.parse(process.env.PAGES || "[]");
  } catch {}
  // One page: what it said, and its picture (base64). Written by the loop, never from here: one
  // abandoned past its time writes nothing.
  const takePage = async (path, flowAt) => {
    const width = /^@[1-9][0-9]*$/.test(path) ? Number(path.slice(1)) : null;
    const mode = /^mode:[a-z0-9-]{1,20}$/.test(path) ? MODES[path.slice(5)] : null;
    if (mode) {
      if (mode.color_scheme) await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: mode.color_scheme }] }, sessionId).catch(() => null);
      if (mode.locale) {
        await send("Emulation.setLocaleOverride", { locale: mode.locale }, sessionId).catch(() => null);
        await send("Network.setExtraHTTPHeaders", { headers: { "Accept-Language": mode.locale } }, sessionId).catch(() => null);
      }
      if (mode.timezone) await send("Emulation.setTimezoneOverride", { timezoneId: mode.timezone }, sessionId).catch(() => null);
    }
    const state = /^state:[a-z0-9-]{1,40}$/.test(path) ? STATES[path.slice(6)] : null;
    const flow = flowAt && FLOWS[flowAt[1]] && typeof FLOWS[flowAt[1]] === "object" ? FLOWS[flowAt[1]] : null;
    const k = flowAt ? Number(flowAt[2]) : 0;
    const goesOn = !!flow && live?.name === flowAt[1] && (!!live.failed || live.shots === k - 1);
    if (flow && !goesOn) {
      live = { name: flowAt[1], i: 0, shots: 0, until: Date.now() + 20000, failed: null, marks: [] };
      authAsked = false;
      // What ran before it isn't its alone: its lines count it as every flow's.
      await takeCoverage(sessionId, null);
      if (covering) covered[flowAt[1]] = { urls: new Set(), whole: true };
    }
    const from = state || flow;
    const at = from && typeof from.page === "string" && /^\/(?!\/)[^\s#"'`\\]{0,199}$/.test(from.page) ? from.page : null;
    if (width) await send("Emulation.setDeviceMetricsOverride", { width, height: 900, deviceScaleFactor: 1, mobile: width < 600 }, sessionId);
    else await send("Emulation.clearDeviceMetricsOverride", {}, sessionId);
    const before = errors.length + failed.length;
    if (flowAt) elsewhere.clear();
    if (!goesOn) {
      stepNo++;
      const done = once("Page.loadEventFired");
      await freezeWorkers();
      await send("Page.navigate", { url: width || mode ? process.env.URL : new URL(at || (flowAt ? "/" : path), process.env.URL).href }, sessionId);
      await Promise.race([done, sleep(10000)]);
      await sleep(300);
    }
    // A state's steps, at most 10, 15 s in all; the first that fails ends them.
    let stepFailed = null;
    let stepAt = null;
    let stepMs = null;
    if (state) {
      await checkIn({ expression: "globalThis.__rollStepMs = 0", returnByValue: true }, sessionId).catch(() => null);
      const until = Date.now() + 15000;
      for (const s of (Array.isArray(state.steps) ? state.steps : []).slice(0, 10)) {
        if (Date.now() > until) break;
        stepFailed = await step(sessionId, s || {}, until);
        if (stepFailed) break;
        await sleep(150);
      }
      await sleep(300);
      const slowest = await checkIn({ expression: "globalThis.__rollStepMs || 0", returnByValue: true }, sessionId).catch(() => null);
      if (typeof slowest?.result?.value === "number" && slowest.result.value > 0) stepMs = Math.round(slowest.result.value);
    } else if (flowAt && !flow) {
      stepFailed = "its flow wasn't given";
    } else if (flowAt) {
      if (!live.failed) {
        live.failed = await replayFlow(sessionId, flow, live, k);
        await sleep(300);
        if (live.failed?.at) await keepRecording(sessionId, live);
      }
      stepFailed = live.failed?.why ?? null;
      stepAt = live.failed?.at ?? null;
    }
    await still(sessionId);
    let shot = await send("Page.captureScreenshot", { format: "png" }, sessionId);
    // A flow's checkpoint is the preview's page only: one that left its origin (a click away,
    // a redirect, before or while it was taken) is a blank page, its checks too, and said.
    // Its flow fails there (at the checkpoint), and goes no further.
    if (flowAt && !(await onOrigin(sessionId))) {
      await send("Page.navigate", { url: "about:blank" }, sessionId).catch(() => null);
      await sleep(200);
      shot = await send("Page.captureScreenshot", { format: "png" }, sessionId);
      if (live && live.name === flowAt[1] && !live.failed?.at) live.failed = { why: "the page left the preview's origin", at: live.i };
      stepFailed = live?.failed?.why ?? "the page left the preview's origin";
      stepAt = live?.failed?.at ?? null;
    }
    if (flow) await takeCoverage(sessionId, flowAt[1]);
    const page = { path, errors: errors.length + failed.length - before, unstable: await moves(sessionId, shot) };
    if (mode) {
      await send("Emulation.setEmulatedMedia", { features: [] }, sessionId).catch(() => null);
      await send("Emulation.setLocaleOverride", {}, sessionId).catch(() => null);
      await send("Network.setExtraHTTPHeaders", { headers: {} }, sessionId).catch(() => null);
      await send("Emulation.setTimezoneOverride", { timezoneId: "" }, sessionId).catch(() => null);
    }
    if (stepFailed) page.step = stepFailed;
    if (stepFailed && stepAt) page.step_at = stepAt;
    if (stepFailed && stepAt && flowAt && live?.failed?.timing) page.timing = true;
    if (stepFailed && stepAt && flowAt && (authAsked || (await checkIn({ expression: PASSWORD_SHOWN, returnByValue: true }, sessionId).catch(() => null))?.result?.value === true)) page.signin = true;
    if (flowAt && elsewhere.size) page.sent_elsewhere = [...elsewhere];
    if (stepMs != null) page.step_ms = stepMs;
    // The same checks as the first page's, each bounded in time.
    const value = async (expression, wait) => {
      const r = await Promise.race([check({ expression, awaitPromise: !!wait, returnByValue: true }, sessionId), sleep(wait || 5000).then(() => null)]);
      try {
        return JSON.parse(r?.result?.value || "null");
      } catch {
        return null;
      }
    };
    const textOf = await value(`JSON.stringify(document.body ? String(document.body.innerText || "").slice(0, 40000) : "")`);
    if (typeof textOf === "string") page.text = textOf;
    page.seo = await value(SEO);
    page.links = await value(LINKS, 20000);
    page.a11y = (await axeReport(sessionId)) || (await value(A11Y));
    return { page, png: shot.data };
  };
  for (const [n, path] of (Array.isArray(asked) ? asked : []).slice(0, MAX_PAGES).entries()) {
    const flowAt = typeof path === "string" ? /^flow:([a-z0-9-]{1,40})\.([1-5])$/.exec(path) : null;
    let timer = null;
    try {
      const took = await Promise.race([takePage(path, flowAt), new Promise((_, fail) => (timer = setTimeout(() => fail(new Error(`it took over ${PAGE_MS / 1000} s`)), PAGE_MS)))]);
      fs.writeFileSync(`${process.env.OUT}.${n}.png`, Buffer.from(took.png, "base64"));
      pages.push(took.page);
    } catch (e) {
      // This page broke (a call the browser refused, a renderer that crashed or stopped
      // answering): said, and the run goes on. A flow's checkpoint fails its flow there (its
      // later ones are taken where it stopped), with a picture, blank where the page gives none.
      const why = `the page broke while it was taken: ${String(e?.message || e).replace(/[\x00-\x1f]/g, " ").slice(0, 150)}`;
      const page = { path: String(path), errors: 0, step: why };
      if (flowAt && covered[flowAt[1]]) covered[flowAt[1]].whole = false;
      if (flowAt && elsewhere.size) page.sent_elsewhere = [...elsewhere];
      const bounded = (p) => Promise.race([p.catch(() => null), sleep(5000).then(() => null)]);
      await bounded(send("Runtime.terminateExecution", {}, sessionId));
      await bounded(send("Emulation.clearDeviceMetricsOverride", {}, sessionId));
      if (/^mode:/.test(String(path))) {
        await bounded(send("Emulation.setEmulatedMedia", { features: [] }, sessionId));
        await bounded(send("Emulation.setLocaleOverride", {}, sessionId));
        await bounded(send("Network.setExtraHTTPHeaders", { headers: {} }, sessionId));
        await bounded(send("Emulation.setTimezoneOverride", { timezoneId: "" }, sessionId));
      }
      if (flowAt) {
        if (live?.name === flowAt[1]) {
          if (!live.failed?.at) live.failed = { why, at: Math.max(live.i, 1) };
          await bounded(keepRecording(sessionId, live));
          page.step = live.failed.why;
          page.step_at = live.failed.at;
        } else {
          page.step_at = 1;
        }
        await bounded(send("Page.navigate", { url: "about:blank" }, sessionId));
        const blank = await bounded(send("Page.captureScreenshot", { format: "png" }, sessionId));
        fs.writeFileSync(`${process.env.OUT}.${n}.png`, Buffer.from(blank?.data || BLANK_PNG, "base64"));
      }
      pages.push(page);
    } finally {
      clearTimeout(timer);
    }
  }
  fs.writeFileSync(process.env.OUT + ".pages.json", JSON.stringify(pages));
  await writeCoverage().catch(() => null);
  if (RECORD) fs.writeFileSync(process.env.OUT + ".recordings.json", `{${[...recordings].map(([name, r]) => `${JSON.stringify(name)}:{"steps":${JSON.stringify(r.steps)},"recording":${r.json}}`).join(",")}}`);
  // The open notes' elements ($CROPS: [{note, path, selector, width?, height?, steps?}], checked
  // by roll), each found by its selector in roll's world on its page, scrolled into view and
  // cropped with a margin, to $OUT.crop.<n>.png; which note each is to $OUT.crops.json. As its
  // reviewer saw it when the note says: at their viewport (a phone's emulated as one), after
  // their clicks and keys on the page (a state's steps, 10 s at most; the first that finds
  // nothing ends them); else at the desktop width. A selector that finds nothing, or nothing
  // visible, is left out. Best effort, as the pages are.
  const crops = [];
  try {
    // Another engine's (a Safari or Firefox reviewer's) are the other browsers' run's.
    const asked = JSON.parse(process.env.CROPS || "[]").filter((c) => c && typeof c.note === "string" && typeof c.path === "string" && typeof c.selector === "string" && !c.browser).slice(0, 10);
    for (const c of asked) {
      if (!/^\/(?!\/)[^\s#"'`\\]{0,199}$/.test(c.path)) continue;
      const w = Number.isInteger(c.width) && c.width >= 320 && c.width <= 2560 ? c.width : null;
      const h = Number.isInteger(c.height) && c.height >= 320 && c.height <= 2000 ? c.height : 900;
      if (w) await send("Emulation.setDeviceMetricsOverride", { width: w, height: h, deviceScaleFactor: 1, mobile: w < 600 }, sessionId);
      else await send("Emulation.clearDeviceMetricsOverride", {}, sessionId);
      const done = once("Page.loadEventFired");
      await send("Page.navigate", { url: new URL(c.path, process.env.URL).href }, sessionId);
      await Promise.race([done, sleep(10000)]);
      await sleep(300);
      if (Array.isArray(c.steps) && c.steps.length) {
        const until = Date.now() + 10000;
        for (const s of c.steps.slice(0, 10)) {
          if (Date.now() > until || (await step(sessionId, s || {}, until))) break;
          await sleep(150);
        }
        await sleep(300);
      }
      await still(sessionId);
      const r = await Promise.race([
        check(
          {
            expression: `JSON.stringify((() => { const el = document.querySelector(${JSON.stringify(c.selector)}); if (!el) return null; el.scrollIntoView({ block: "center", inline: "center" }); const b = el.getBoundingClientRect(); return b.width > 0 && b.height > 0 ? { x: b.left + scrollX, y: b.top + scrollY, w: b.width, h: b.height } : null; })())`,
            returnByValue: true,
          },
          sessionId,
        ),
        sleep(5000).then(() => null),
      ]);
      let box = null;
      try {
        box = JSON.parse(r?.result?.value || "null");
      } catch {}
      if (!box || ![box.x, box.y, box.w, box.h].every(Number.isFinite)) continue;
      await sleep(150);
      // A margin around it, at most 1280 by 800 (a huge element is cropped to its top left).
      const m = 24;
      const x = Math.max(0, box.x - m), y = Math.max(0, box.y - m);
      const clip = { x, y, width: Math.min(box.w + 2 * m, 1280), height: Math.min(box.h + 2 * m, 800), scale: 1 };
      const shot = await send("Page.captureScreenshot", { format: "png", clip, captureBeyondViewport: true }, sessionId).catch(() => null);
      if (!shot) continue;
      fs.writeFileSync(`${process.env.OUT}.crop.${crops.length}.png`, Buffer.from(shot.data, "base64"));
      crops.push({ note: c.note, n: crops.length });
    }
    await send("Emulation.clearDeviceMetricsOverride", {}, sessionId).catch(() => null);
  } catch {}
  fs.writeFileSync(process.env.OUT + ".crops.json", JSON.stringify(crops));
  await sleep(200);
  fs.writeFileSync(process.env.OUT + ".bodies.json", JSON.stringify(served));
  chrome.kill();
  process.exit(0);
})().catch((e) => {
  console.error(e.message);
  chrome.kill();
  process.exit(1);
});
