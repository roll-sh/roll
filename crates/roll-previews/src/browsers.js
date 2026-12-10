// roll previews' other browsers (docs/previews.md, "Surfaces"; `github.browsers`): the first page
// taken in Firefox and WebKit too, and in WebKit at a phone's size (mobile Safari's engine), as
// Percy and Chromatic do, with Playwright's builds in the screenshot image and `playwright-core`
// in the derived one (`runtime::BROWSERS_IMAGE`).
// Stilled as Chromium's capture is (animations and transitions off, the caret hidden, $HIDE
// blanked). One JSON line per browser on stdout: {browser, errors, png (base64)}; a browser that
// fails is left out. The page is the preview's code: roll bounds what it reads back.
// And the open notes' elements whose reviewer's browser was another engine ($CROPS: [{note,
// path, selector, width?, height?, steps?, browser}], checked by roll), each in that engine at
// their viewport after their clicks and keys, cropped with a margin: {crop: note, png}.
const pw = require("playwright-core");
const HIDE = (() => {
  try {
    return JSON.parse(process.env.HIDE || "[]").filter((s) => typeof s === "string").slice(0, 20);
  } catch {
    return [];
  }
})();
const STILL =
  "*,*::before,*::after{animation:none!important;transition:none!important;caret-color:transparent!important;scroll-behavior:auto!important}" +
  HIDE.map((x) => x + "{visibility:hidden!important}").join("");
const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms));
// The app's sign-in ($LOGIN_FILE: {page, steps}, a trusted preview's, its typed values put in by
// roll): read once and removed. Each browser signs in on its own page before its capture.
const LOGIN = (() => {
  const fs = require("fs");
  let l = null;
  try {
    l = JSON.parse(fs.readFileSync(process.env.LOGIN_FILE || "", "utf8"));
  } catch {}
  try {
    fs.unlinkSync(process.env.LOGIN_FILE || "");
  } catch {}
  return l && typeof l.page === "string" && /^\/(?!\/)[^\s#"'`\\]{0,199}$/.test(l.page) && Array.isArray(l.steps) ? l : null;
})();
const KEYS = ["Enter", "Escape", "Tab", "ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Space", "Backspace"];
// The sign-in's steps on `page`, 15 s at most; the first that fails ends them (the page is then
// the signed-out one, as Chromium's run says).
const signIn = async (page) => {
  if (!LOGIN) return;
  await page.goto(new URL(LOGIN.page, process.env.URL).href, { waitUntil: "load", timeout: 20000 });
  const until = Date.now() + 15000;
  for (const s of LOGIN.steps.slice(0, 10)) {
    const left = Math.max(until - Date.now(), 0);
    if (!left || !s) break;
    const timeout = Math.min(left, 3000);
    try {
      if (typeof s.click === "string") await page.click(s.click, { timeout });
      else if (Array.isArray(s.type) && s.type.length === 2) await page.fill(String(s.type[0]), String(s.type[1]).slice(0, 200), { timeout });
      else if (Array.isArray(s.choose) && s.choose.length === 2 && Number.isInteger(s.choose[1]) && s.choose[1] >= 1) await page.selectOption(String(s.choose[0]), { index: s.choose[1] - 1 }, { timeout });
      else if (KEYS.includes(s.press)) await page.keyboard.press(s.press === "Space" ? " " : s.press);
      else if (typeof s.wait === "number") await sleep(Math.min(Math.max(s.wait, 0), 5000));
      else break;
    } catch {
      break;
    }
    await sleep(150);
  }
  // Its last step usually submits: what that loads, settled.
  await sleep(1500);
};
const CROPS = (() => {
  try {
    return JSON.parse(process.env.CROPS || "[]").filter((c) => c && typeof c.note === "string" && typeof c.path === "string" && typeof c.selector === "string" && ["firefox", "webkit", "webkit-phone"].includes(c.browser)).slice(0, 10);
  } catch {
    return [];
  }
})();
// A note's element in its reviewer's engine: at their viewport (a phone's for WebKit on iOS),
// after their clicks and keys (10 s at most; the first that finds nothing ends them).
const crop = async (c) => {
  let browser = null;
  try {
    const phone = c.browser === "webkit-phone";
    browser = await pw[phone ? "webkit" : c.browser].launch();
    const w = Number.isInteger(c.width) && c.width >= 320 && c.width <= 2560 ? c.width : phone ? 390 : 1280;
    const h = Number.isInteger(c.height) && c.height >= 320 && c.height <= 2000 ? c.height : phone ? 844 : 800;
    const page = await browser.newPage(phone ? { viewport: { width: w, height: h }, deviceScaleFactor: 2, isMobile: true, hasTouch: true } : { viewport: { width: w, height: h } });
    if (!/^\/(?!\/)[^\s#"'`\\]{0,199}$/.test(c.path)) return;
    await signIn(page);
    await page.goto(new URL(c.path, process.env.URL).href, { waitUntil: "load", timeout: 30000 });
    await sleep(300);
    const until = Date.now() + 10000;
    for (const s of (Array.isArray(c.steps) ? c.steps : []).slice(0, 10)) {
      const left = Math.max(until - Date.now(), 0);
      if (!left) break;
      try {
        if (typeof s.click === "string") await page.click(s.click, { timeout: Math.min(left, 3000) });
        // Typing as long as theirs (never their words: roll types `x`s).
        else if (Array.isArray(s.type) && s.type.length === 2 && typeof s.type[0] === "string" && typeof s.type[1] === "string") await page.fill(s.type[0], s.type[1].slice(0, 200), { timeout: Math.min(left, 3000) });
        else if (Array.isArray(s.choose) && s.choose.length === 2 && typeof s.choose[0] === "string" && Number.isInteger(s.choose[1]) && s.choose[1] >= 1) await page.selectOption(s.choose[0], { index: s.choose[1] - 1 }, { timeout: Math.min(left, 3000) });
        else if (s.press === "Enter" || s.press === "Escape") await page.keyboard.press(s.press);
        else break;
      } catch {
        break;
      }
      await sleep(150);
    }
    await sleep(300);
    await page.addStyleTag({ content: STILL }).catch(() => null);
    const el = page.locator(c.selector).first();
    await el.scrollIntoViewIfNeeded({ timeout: 3000 });
    const b = await el.boundingBox();
    if (!b || !(b.width > 0 && b.height > 0)) return;
    // A margin around it, within the page's width (a clip past it is refused), at most 1280 by
    // 800, from the whole page (it may sit below the fold).
    const m = 24;
    const x = Math.max(0, b.x - m), y = Math.max(0, b.y + (await page.evaluate(() => scrollY)) - m);
    const width = Math.max(1, Math.min(b.width + 2 * m, 1280, w - x));
    const png = await page.screenshot({ fullPage: true, clip: { x, y, width, height: Math.min(b.height + 2 * m, 800) } });
    if (png.length > 512 * 1024) return;
    process.stdout.write(JSON.stringify({ crop: c.note, png: png.toString("base64") }) + "\n");
  } catch (e) {
    console.error(`crop ${c.note}: ${e.message}`);
  } finally {
    if (browser) await browser.close().catch(() => null);
  }
};
// A story's interaction test as Storybook ran it (its render in Storybook's own preview, in the
// page's world: a forged "passed" only hides its own failure), as shot.js reads it in Chromium:
// "failed", "passed", "pending" while it runs, "none" without one; bounded to 2 s a read.
const playOf = (page, id) =>
  Promise.race([
    page
      .evaluate((id) => {
        const p = globalThis.__STORYBOOK_PREVIEW__;
        const r = p && Array.isArray(p.storyRenders) ? p.storyRenders.find((x) => x && x.id === id) : null;
        if (!r) return "none";
        if (r.phase === "errored") return "failed";
        if (!(r.story && r.story.playFunction)) return "none";
        if (["played", "completing", "completed", "afterEach", "finished"].includes(r.phase)) return "passed";
        return r.phase === "aborted" ? "none" : "pending";
      }, id)
      .catch(() => null),
    sleep(2000).then(() => null),
  ]);
// Where a failed one stopped (Storybook's interactions log, as shot.js reads it): its path and
// method, bounded to 2 s.
const stepOf = (page, id) =>
  Promise.race([
    page
      .evaluate((id) => {
        const st = (globalThis.__STORYBOOK_ADDON_INTERACTIONS_INSTRUMENTER_STATE__ || {})[id];
        const calls = st && Array.isArray(st.calls) ? st.calls : [];
        const c = calls.find((x) => x && String(x.status).toLowerCase() === "error");
        if (!c) return "";
        const named = (p) => (typeof p === "string" ? p : p && typeof p === "object" ? (calls.find((x) => x && x.id === p.__callId__) || {}).method : "");
        const path = Array.isArray(c.path) ? c.path.map(named).filter((p) => typeof p === "string" && p).join(".") : "";
        return ((path ? path + "." : "") + String(c.method || "")).slice(0, 120);
      }, id)
      .catch(() => ""),
    sleep(2000).then(() => ""),
  ]);
// The change's first stories in each browser ($STORIES: where the service serves Storybook,
// $STORY_IDS: the ids Chromium's run took first, at most 5; Chromatic's cross-browser stories):
// each loaded alone and captured clipped to its root, a `{story, browser, errors, png}` line each.
const stories = async (names) => {
  let ids = [];
  try {
    ids = JSON.parse(process.env.STORY_IDS || "[]").filter((i) => typeof i === "string" && /^[a-z0-9][a-z0-9-]{0,99}--[a-z0-9][a-z0-9-]{0,99}$/.test(i)).slice(0, 5);
  } catch {}
  const base = new URL(process.env.STORIES || "/", process.env.URL);
  for (const name of names) {
    let browser = null;
    try {
      const phone = name === "webkit-phone";
      browser = await pw[phone ? "webkit" : name].launch();
      const page = await browser.newPage(phone ? { viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true } : { viewport: { width: 1280, height: 800 } });
      let errors = 0;
      page.on("pageerror", () => errors++);
      page.on("console", (m) => m.type() === "error" && errors++);
      page.on("requestfailed", () => errors++);
      for (const id of ids) {
        const before = errors;
        try {
          await page.goto(new URL(`iframe.html?id=${id}&viewMode=story`, base).href, { waitUntil: "load", timeout: 20000 });
          const root = page.locator("#storybook-root, #root").first();
          // A story renders after the load: until its root holds something, 3 s at most.
          await root.locator(":scope > *").first().waitFor({ timeout: 3000 }).catch(() => null);
          // Its interaction test, until it ends (5 s at most), so the picture is after it.
          let play = null;
          for (let i = 0; i < 50; i++) {
            const v = await playOf(page, id);
            if (v === "passed" || v === "failed") {
              play = v;
              break;
            }
            if (v !== "pending") break;
            await sleep(100);
          }
          await page.addStyleTag({ content: STILL }).catch(() => null);
          await sleep(150);
          const png = await root.screenshot({ timeout: 5000 });
          if (png.length > 256 * 1024) continue;
          const line = { story: id, browser: name, errors: Math.min(errors - before, 10000), png: png.toString("base64") };
          if (play) line.play = play;
          // What a failed one threw, as Storybook's frame shows it (its error display).
          if (play === "failed") {
            const m = await page.locator("#error-message").first().textContent({ timeout: 1000 }).catch(() => null);
            const said = (m || "").replace(/\s+/g, " ").trim().slice(0, 300);
            if (said) line.play_error = said;
            const at = await stepOf(page, id);
            if (typeof at === "string" && at) line.play_step = at;
          }
          process.stdout.write(JSON.stringify(line) + "\n");
        } catch (e) {
          console.error(`${name} ${id}: ${e.message}`);
        }
      }
    } catch (e) {
      console.error(`${name}: ${e.message}`);
    } finally {
      if (browser) await browser.close().catch(() => null);
    }
  }
};
// A project's flows in another engine (docs/previews.md, "In Firefox and WebKit too";
// `github.flow_browsers`): $FLOWS (name → {page, steps, stop?}, as shot.js gets them) replayed as
// shot.js replays them in Chromium, each checkpoint ($PAGES: `flow:<name>.<n>@<engine>`) taken on
// the way, in the one engine $BROWSERS names, on a copy of the data of its own. Written as shot.js
// writes its pages: what each said to $OUT.pages.json ({path, errors, step?, step_at?, timing?,
// signin?, sent_elsewhere?}), its picture to $OUT.<n>.png. Elements are found and assertions checked through
// Playwright's locators, which run in its utility world (the page's DOM, none of its JavaScript),
// as shot.js's run in roll's own world; a click is dispatched to the element as shot.js's
// `el.click()` is, and typing sets the field's value as shot.js does. `webkit-phone` is WebKit at a
// phone's size (390 px wide, touch on): a flow recorded at a desktop's width acts there only on
// what's shown, so a step on what only a desktop shows (a menu hidden at a phone's width) fails
// at its step, saying so, never clicked through as an element hidden at that size.
const FLOW_PAGE = /^flow:([a-z0-9-]{1,40})\.([1-5])@(firefox|webkit|webkit-phone)$/;
const PHONE = { viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true };
const FLOW_PAGES = 40;
const BLANK_PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8/5+hHgAHggJ/PchI7wAAAABJRU5ErkJggg==";
const flowsIn = async (name) => {
  const fs = require("fs");
  let flows = {}, asked = [];
  try {
    flows = JSON.parse(process.env.FLOWS || "{}") || {};
    asked = JSON.parse(process.env.PAGES || "[]");
  } catch {}
  asked = (Array.isArray(asked) ? asked : []).filter((p) => typeof p === "string" && FLOW_PAGE.exec(p)?.[3] === name).slice(0, FLOW_PAGES);
  const origin = new URL(process.env.URL).origin;
  const out = process.env.OUT || "/tmp/f";
  const said = [];
  // What the pages served (documents, the origin's own scripts, fetch and XHR answers), for roll to
  // look for the preview's secret values in, as shot.js keeps them: at most 40 bodies, 2 MiB each
  // and 8 MiB in all, each path once, to $OUT.bodies.json. Paths only, never a query.
  const served = [];
  let servedBytes = 0;
  const reading = [];
  let browser = null;
  try {
    const phone = name === "webkit-phone";
    browser = await pw[phone ? "webkit" : name].launch();
    const context = await browser.newContext(phone ? PHONE : { viewport: { width: 1280, height: 800 } });
    context.on("response", (r) => {
      let path = null;
      try {
        const u = new URL(r.url());
        if (u.origin === origin && r.status() < 400 && ["document", "script", "xhr", "fetch"].includes(r.request().resourceType())) path = u.pathname.slice(0, 200);
      } catch {}
      if (!path || served.length >= 40 || servedBytes >= 8 << 20 || served.some((x) => x.path === path)) return;
      reading.push(
        r.body().then(
          (bytes) => {
            if (bytes.length > 2 << 20 || served.length >= 40 || servedBytes + bytes.length > 8 << 20 || served.some((x) => x.path === path)) return;
            servedBytes += bytes.length;
            served.push({ path, b64: bytes.toString("base64") });
          },
          () => {},
        ),
      );
    });
    // What's still out, by request: when it was sent, by which document (`doc`: a main-frame
    // navigation starts another) and during which step (shot.js's `unanswered`, as Playwright
    // sees it); what was written to another origin (`elsewhere`); what went wrong (`errors`).
    let doc = 0, stepNo = 0, errors = 0;
    // The flow's own origin answered 401 or 403 to its document or a fetch since its replay
    // began: it asked to sign in (shot.js's `authAsked`).
    let authAsked = false;
    const unanswered = new Map();
    const elsewhere = new Set();
    let page = null;
    const open = async () => {
      page = await context.newPage();
      page.on("dialog", (d) => d.dismiss().catch(() => null));
      page.on("pageerror", () => errors++);
      page.on("console", (m) => m.type() === "error" && errors++);
      page.on("response", (r) => {
        if (r.status() >= 400) errors++;
        try {
          if ((r.status() === 401 || r.status() === 403) && new URL(r.url()).origin === origin && ["document", "xhr", "fetch"].includes(r.request().resourceType())) authAsked = true;
        } catch {}
      });
      page.on("request", (q) => {
        // A service worker's request has no frame (Playwright throws for it): never the page's.
        let main = false;
        try {
          main = q.frame() === page.mainFrame();
        } catch {}
        if (main && q.isNavigationRequest()) doc++;
        if (q.resourceType() !== "eventsource" && main) {
          if (unanswered.size >= 1000) unanswered.delete(unanswered.keys().next().value);
          unanswered.set(q, { at: Date.now(), doc, step: stepNo });
        }
        if (!["GET", "HEAD", "OPTIONS"].includes(q.method().toUpperCase()) && elsewhere.size < 5) {
          try {
            const u = new URL(q.url());
            if (/^https?:$/.test(u.protocol) && u.origin !== origin) elsewhere.add(u.hostname.slice(0, 253));
          } catch {}
        }
      });
      page.on("requestfinished", (q) => unanswered.delete(q));
      page.on("requestfailed", (q) => {
        unanswered.delete(q);
        errors++;
      });
      page.on("crash", () => unanswered.clear());
    };
    await open();
    // Signed in first, as Chromium's run is (its cookies are the context's).
    await signIn(page);
    const onOrigin = () => {
      try {
        return new URL(page.url()).origin === origin;
      } catch {
        return false;
      }
    };
    const loading = async () => {
      const now = Date.now();
      if ([...unanswered.values()].some((r) => now - r.at < 10000 && r.step >= stepNo - 2 && r.doc === doc)) return true;
      return await page.waitForLoadState("load", { timeout: 1 }).then(() => false, () => true);
    };
    // Some element the selector matches has a box (`display: none` and detached haven't), as
    // shot.js's SHOWN; the box is the browser's word, never the page's.
    const shown = async (sel) => {
      const all = page.locator(sel);
      const n = Math.min(await all.count().catch(() => 0), 20);
      for (let i = 0; i < n; i++) if (await all.nth(i).boundingBox({ timeout: 1000 }).catch(() => null)) return true;
      return false;
    };
    const ASSERTS = [
      ["text", async (t) => {
        const w = (x) => String(x).replace(/\s+/g, " ").trim();
        const body = await page.locator("body").innerText({ timeout: 1000 }).catch(() => "");
        return w(body).includes(w(t));
      }, (t) => `text "${t}" isn't on the page`],
      ["present", (sel) => shown(sel), (sel) => `present ${sel}: nothing shown matches`],
      ["absent", async (sel) => !(await shown(sel)), (sel) => `absent ${sel}: still shown`],
      ["path", async (p) => new URL(page.url()).pathname === p, (p, now) => `path is ${p}: it's ${now}`],
    ];
    // One step of a flow, as shot.js's `flowStep`: its element waited for (5 s at most), then done.
    const flowStep = async (s, until) => {
      const target = typeof s.click === "string" ? s.click : Array.isArray(s.type) ? s.type[0] : Array.isArray(s.press) ? s.press[0] : null;
      let el = null;
      if (typeof target === "string") {
        const timeout = Math.max(Math.min(until, Date.now() + 5000) - Date.now(), 1);
        // At a phone's size, only what's shown there: its first match with a box.
        const all = page.locator(target);
        el = phone ? all.filter({ visible: true }).first() : all.first();
        if (!(await el.waitFor({ state: "attached", timeout }).then(() => true, () => false))) {
          el = null;
          // There, but hidden at a phone's width (a desktop's menu): said so, never acted on.
          if (phone && (await all.count().catch(() => 0)) > 0) {
            return { why: `${typeof s.click === "string" ? "click" : Array.isArray(s.type) ? "type" : "press"} ${target}: it isn't shown at a phone's size (390 px wide); the flow was recorded at a desktop's`, waited: true };
          }
        }
      }
      const said = (why) => (why ? { why, waited: !el } : null);
      if (typeof s.click === "string") {
        if (!el) return said(`click ${s.click}: nothing matched`);
        await el.scrollIntoViewIfNeeded({ timeout: 1000 }).catch(() => null);
        return said((await el.dispatchEvent("click", {}, { timeout: 1000 }).then(() => null, () => "")) === null ? null : `click ${s.click}: nothing matched`);
      }
      if (Array.isArray(s.type) && s.type.length === 2) {
        if (typeof s.type[1] !== "string") return said(`type ${s.type[0]}: its value wasn't kept; give one in the flow`);
        const typed = el && (await el.evaluate((el, text) => {
          if (!("value" in el)) return false;
          el.focus();
          const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : el instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
          Object.getOwnPropertyDescriptor(proto, "value").set.call(el, text);
          el.dispatchEvent(new Event("input", { bubbles: true }));
          el.dispatchEvent(new Event("change", { bubbles: true }));
          return true;
        }, s.type[1].slice(0, 200), { timeout: 1000 }).catch(() => false));
        return said(typed === true ? null : `type ${s.type[0]}: nothing to type into`);
      }
      if (Array.isArray(s.press) && s.press.length === 2) {
        if (!el || !(await el.focus({ timeout: 1000 }).then(() => true, () => false))) return said(`press ${s.press[0]}: nothing matched`);
        if (KEYS.includes(s.press[1])) await page.keyboard.press(s.press[1] === "Space" ? " " : s.press[1]).catch(() => null);
        return null;
      }
      if (typeof s.scroll === "number") {
        await page.evaluate((y) => scrollTo(0, y), Math.max(0, Math.min(Math.floor(s.scroll), 100000))).catch(() => null);
        await sleep(150);
        return null;
      }
      if (typeof s.wait === "number") {
        await sleep(Math.min(Math.max(s.wait, 0), 5000));
        return null;
      }
      const holds = ASSERTS.find(([k]) => typeof s[k] === "string");
      if (holds) {
        const [k, test, says] = holds;
        const by = Math.min(until, Date.now() + 5000);
        for (;;) {
          if (await test(s[k]).catch(() => false)) return null;
          if (Date.now() >= by) break;
          await sleep(100);
        }
        const now = k === "path" ? (() => { try { return new URL(page.url()).pathname.slice(0, 100); } catch { return ""; } })() : "";
        return { why: says(s[k], now), waited: true };
      }
      return { why: "a step roll doesn't know", waited: false };
    };
    // A flow's replay from where it is to its `k`th checkpoint, as shot.js's `replayFlow`.
    const replayFlow = async (flow, live, k) => {
      const steps = (Array.isArray(flow.steps) ? flow.steps : []).slice(0, 30);
      while (live.i < steps.length) {
        const s = steps[live.i++];
        const at = live.i;
        if (s === "shot") {
          if (++live.shots >= k) return null;
          continue;
        }
        if (Date.now() > live.until) return { why: "its 20 s were up", at, timing: true };
        if (!onOrigin()) return { why: "the page left the preview's origin", at };
        stepNo++;
        const failed = await flowStep(s || {}, live.until);
        if (failed) return { why: failed.why, at, timing: Date.now() >= live.until || (failed.waited && (await loading())) };
        await sleep(150);
      }
      return { why: typeof flow.stop === "string" ? flow.stop.slice(0, 200) : "its steps ended before this checkpoint", at: null };
    };
    const still = async () => {
      await page.addStyleTag({ content: STILL }).catch(() => null);
      await page.evaluate(() => document.querySelectorAll("video").forEach((v) => { try { v.pause(); v.currentTime = 0; } catch {} })).catch(() => null);
      await sleep(100);
    };
    let live = null;
    const takePage = async (path, m) => {
      const flow = flows[m[1]] && typeof flows[m[1]] === "object" ? flows[m[1]] : null;
      const k = Number(m[2]);
      const goesOn = !!flow && live?.name === m[1] && (!!live.failed || live.shots === k - 1);
      if (flow && !goesOn) {
        live = { name: m[1], i: 0, shots: 0, until: Date.now() + 20000, failed: null };
        authAsked = false;
      }
      const at = flow && typeof flow.page === "string" && /^\/(?!\/)[^\s#"'`\\]{0,199}$/.test(flow.page) ? flow.page : "/";
      const before = errors;
      elsewhere.clear();
      if (!goesOn) {
        stepNo++;
        await page.goto(new URL(at, process.env.URL).href, { waitUntil: "load", timeout: 10000 }).catch(() => null);
        await sleep(300);
      }
      let step = null, stepAt = null;
      if (!flow) step = "its flow wasn't given";
      else {
        if (!live.failed) {
          live.failed = await replayFlow(flow, live, k);
          await sleep(300);
        }
        step = live.failed?.why ?? null;
        stepAt = live.failed?.at ?? null;
      }
      await still();
      let png = await page.screenshot({ timeout: 20000 });
      // Never a picture of another origin's page: a blank one, and its flow fails there.
      if (!onOrigin()) {
        await page.goto("about:blank").catch(() => null);
        png = await page.screenshot({ timeout: 20000 });
        if (live && live.name === m[1] && !live.failed?.at) live.failed = { why: "the page left the preview's origin", at: live.i };
        step = live?.failed?.why ?? "the page left the preview's origin";
        stepAt = live?.failed?.at ?? null;
      }
      const report = { path, errors: Math.min(errors - before, 10000) };
      if (step) report.step = step;
      if (step && stepAt) report.step_at = stepAt;
      if (step && stepAt && live?.failed?.timing) report.timing = true;
      // It failed where the page asked to sign in: a password field shown, or a 401 or 403.
      if (step && stepAt && (authAsked || (onOrigin() && (await shown("input[type=password]").catch(() => false))))) report.signin = true;
      if (elsewhere.size) report.sent_elsewhere = [...elsewhere];
      return { report, png };
    };
    for (const [n, path] of asked.entries()) {
      const m = FLOW_PAGE.exec(path);
      let timer = null;
      try {
        const took = await Promise.race([takePage(path, m), new Promise((_, fail) => (timer = setTimeout(() => fail(new Error("it took over 90 s")), 90000)))]);
        fs.writeFileSync(`${out}.${n}.png`, took.png);
        said.push(took.report);
      } catch (e) {
        // This page broke: said, its flow failed there (its later checkpoints taken where it
        // stopped), a blank picture, and the run goes on in a page of its own.
        const why = `the page broke while it was taken: ${String(e?.message || e).replace(/[\x00-\x1f]/g, " ").slice(0, 150)}`;
        const report = { path, errors: 0, step: why };
        if (elsewhere.size) report.sent_elsewhere = [...elsewhere];
        if (live?.name === m[1]) {
          if (!live.failed?.at) live.failed = { why, at: Math.max(live.i, 1) };
          report.step = live.failed.why;
          report.step_at = live.failed.at;
        } else report.step_at = 1;
        fs.writeFileSync(`${out}.${n}.png`, Buffer.from(BLANK_PNG, "base64"));
        said.push(report);
        const old = page;
        await Promise.race([old.close({ runBeforeUnload: false }).catch(() => null), sleep(5000)]);
        await open();
      } finally {
        clearTimeout(timer);
      }
    }
  } catch (e) {
    console.error(`${name}: ${e.message}`);
  } finally {
    fs.writeFileSync(`${out}.pages.json`, JSON.stringify(said));
    await Promise.race([Promise.all(reading), sleep(5000)]);
    fs.writeFileSync(`${out}.bodies.json`, JSON.stringify(served));
    if (browser) await browser.close().catch(() => null);
  }
};
(async () => {
  let browsers = [];
  try {
    browsers = JSON.parse(process.env.BROWSERS || "[]").filter((b) => b === "firefox" || b === "webkit" || b === "webkit-phone");
  } catch {}
  if (process.env.FLOWS) return flowsIn(browsers[0]);
  if (process.env.STORY_IDS) return stories(browsers);
  for (const name of browsers) {
    let browser = null;
    try {
      // `webkit-phone`: mobile Safari's engine at a phone's size and density, touch on.
      const phone = name === "webkit-phone";
      browser = await pw[phone ? "webkit" : name].launch();
      // Twice the density, as Chromium's phone screenshot: three times would pass roll's 2 MiB a picture on a page of photos.
      const page = await browser.newPage(phone ? { viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true } : { viewport: { width: 1280, height: 800 } });
      // Signed in first; what the sign-in page went through counts for no page.
      await signIn(page);
      let errors = 0;
      page.on("pageerror", () => errors++);
      page.on("console", (m) => m.type() === "error" && errors++);
      page.on("requestfailed", () => errors++);
      await page.goto(process.env.URL, { waitUntil: "load", timeout: 30000 });
      await sleep(300);
      await page.addStyleTag({ content: STILL }).catch(() => null);
      await page.evaluate(() => document.querySelectorAll("video").forEach((v) => { try { v.pause(); v.currentTime = 0; } catch {} })).catch(() => null);
      await sleep(100);
      const png = await page.screenshot();
      // Past roll's limit a picture is dropped anyway: left out here, so the others still fit.
      if (png.length > 2 * 1024 * 1024) throw new Error("its screenshot is over 2 MiB");
      process.stdout.write(JSON.stringify({ browser: name, errors: Math.min(errors, 10000), png: png.toString("base64") }) + "\n");
    } catch (e) {
      console.error(`${name}: ${e.message}`);
    } finally {
      if (browser) await browser.close().catch(() => null);
    }
  }
  for (const c of CROPS) await crop(c);
})();
