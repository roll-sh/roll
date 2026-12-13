// @vitest-environment jsdom
import { expect, it } from "vitest";
import { type RecordedNode, type Recording, Stage, fontsNotShown, phaseBars, policy, shell, timeline } from "./preview-recording";

const ORIGIN = "https://web-pr7-shop.preview.roll.site";
const FONT = "data:font/woff2;base64,d09GMgABAAAAAA";

/** A replay's styles come from the recording alone (the dashboard's policy, which the frame
 * inherits, lets no preview's host serve it a stylesheet or a font): the inlined `<style>` with
 * its `data:` font is played, and a `<link>` an older recording names is never made. */
it("plays the recording's inlined styles and asks no host for a stylesheet or a font", () => {
  const doc = new DOMParser().parseFromString(shell(ORIGIN), "text/html");
  const sheet = `@font-face { font-family: Own; src: url("${FONT}") format("woff2"); }\nbody { font-family: Own; background: url("${ORIGIN}/bg.png"); }`;
  const recording: Recording = {
    v: 1,
    path: "/",
    at: 0,
    events: [
      {
        k: "snap",
        t: 0,
        w: 1280,
        h: 800,
        x: 0,
        y: 0,
        nodes: [
          { i: 1, p: 0, n: "html" },
          { i: 2, p: 1, n: "head" },
          { i: 3, p: 2, n: "style" },
          { i: 4, p: 3, x: sheet },
          { i: 5, p: 2, n: "link", a: { rel: "stylesheet", href: "/app.css" } },
          { i: 6, p: 1, n: "body" },
          { i: 7, p: 6, x: "Hello" },
        ],
      },
    ],
  };
  new Stage(doc, recording, ORIGIN).seek(0);
  expect(doc.body.textContent).toBe("Hello");
  expect(doc.querySelector("link")).toBeNull();
  expect([...doc.querySelectorAll("style")].some((s) => s.textContent === sheet)).toBe(true);
  // Styles only inline, fonts only as data: (images still from the preview's own origin).
  expect(policy(ORIGIN)).toContain(`img-src ${ORIGIN} data:; style-src 'unsafe-inline'; font-src data:;`);
  expect(doc.documentElement.outerHTML).not.toMatch(/url\(\s*["']?https?:[^)]*\.(woff2?|ttf|otf|css)/i);
});

/** A sheet the page changed through the CSSOM after the snapshot (styled-components' `insertRule`)
 * comes again whole, as its `<style>`'s text: the replay shows the rules of each moment, going
 * back too, and the page's adopted sheets are `<style>`s after the body. */
it("plays a stylesheet sent again from its moment on", () => {
  const doc = new DOMParser().parseFromString(shell(ORIGIN), "text/html");
  const before = ".a { color: red; }";
  const after = ".a { color: red; }\n.route { color: blue; }";
  const recording: Recording = {
    v: 1,
    path: "/",
    at: 2000,
    events: [
      {
        k: "snap",
        t: 0,
        w: 1280,
        h: 800,
        x: 0,
        y: 0,
        nodes: [
          { i: 1, p: 0, n: "html" },
          { i: 2, p: 1, n: "head" },
          { i: 3, p: 2, n: "style" },
          { i: 4, p: 3, x: before },
          { i: 5, p: 1, n: "body" },
          { i: 6, p: 1, n: "style", a: { "data-roll-adopted": "" } },
          { i: 7, p: 6, x: ".lit { margin: 0; }" },
        ],
      },
      { k: "mut", t: 1000, attr: [[3, "data-roll-skipped", null]], text: [[4, after]] },
    ],
  };
  const stage = new Stage(doc, recording, ORIGIN);
  const sheets = () => [...doc.querySelectorAll("style:not(:first-child)")].map((s) => s.textContent);
  stage.seek(500);
  expect(sheets()).toEqual([before, ".lit { margin: 0; }"]);
  expect(doc.documentElement.lastElementChild?.getAttribute("data-roll-adopted")).toBe("");
  stage.seek(1500);
  expect(sheets()).toEqual([after, ".lit { margin: 0; }"]);
  stage.seek(200);
  expect(sheets()).toEqual([before, ".lit { margin: 0; }"]);
});

/** A web component's shadow root plays as an open shadow root of the frame's, its `<style>`s and
 * adopted sheets inside it (inline: the frame's policy allows nothing else), a `<style>` added
 * later going before the adopted ones, and a shadow root attached after the snapshot from its
 * moment on. */
it("plays a shadow root with its styles inside it", () => {
  const doc = new DOMParser().parseFromString(shell(ORIGIN), "text/html");
  const recording: Recording = {
    v: 1,
    path: "/",
    at: 2000,
    events: [
      {
        k: "snap",
        t: 0,
        w: 1280,
        h: 800,
        x: 0,
        y: 0,
        nodes: [
          { i: 1, p: 0, n: "html" },
          { i: 2, p: 1, n: "body" },
          { i: 3, p: 2, n: "x-card" },
          { i: 4, p: 3, r: 1 },
          { i: 5, p: 4, n: "style" },
          { i: 6, p: 5, x: ".card { padding: 4px; }" },
          { i: 7, p: 4, n: "div", a: { class: "card" } },
          { i: 8, p: 7, x: "Inside" },
          { i: 9, p: 4, n: "style", a: { "data-roll-adopted": "" } },
          { i: 10, p: 9, x: ".card { border: 1px solid; }" },
          { i: 11, p: 3, n: "span", a: { slot: "title" } },
          { i: 12, p: 11, x: "Light" },
          { i: 13, p: 2, n: "div" },
        ],
      },
      {
        k: "mut",
        t: 1000,
        add: [
          { i: 20, p: 4, n: "style" },
          { i: 21, p: 20, x: ".late { color: blue; }" },
          { i: 22, p: 13, r: 1 },
          { i: 23, p: 22, x: "Attached later" },
        ],
      },
    ],
  };
  const stage = new Stage(doc, recording, ORIGIN);
  const card = () => doc.querySelector("x-card")?.shadowRoot;
  const styles = () => [...(card()?.querySelectorAll("style") ?? [])].map((s) => s.textContent);
  stage.seek(500);
  expect(card()?.mode).toBe("open");
  expect(card()?.querySelector(".card")?.textContent).toBe("Inside");
  expect(styles()).toEqual([".card { padding: 4px; }", ".card { border: 1px solid; }"]);
  // Its styles are in it, not the document's; the host keeps its own children.
  expect([...doc.querySelectorAll("style")].some((s) => s.textContent?.includes(".card"))).toBe(false);
  expect(doc.querySelector("x-card")?.textContent).toBe("Light");
  expect(doc.querySelector("body > div")?.shadowRoot).toBeNull();
  stage.seek(1500);
  expect(styles()).toEqual([".card { padding: 4px; }", ".late { color: blue; }", ".card { border: 1px solid; }"]);
  expect(doc.querySelector("body > div")?.shadowRoot?.textContent).toBe("Attached later");
  stage.seek(200);
  expect(styles()).toEqual([".card { padding: 4px; }", ".card { border: 1px solid; }"]);
  expect(doc.querySelector("body > div")?.shadowRoot).toBeNull();
});

/** A sheet many shadow roots adopt (Lit's, Shoelace's: one a component class) comes once: one
 * root's `<style>` has its text and the others name it. Each root plays with the text, and a
 * change to the sheet, sent once, reaches every root from its moment on. */
it("plays a sheet shared by shadow roots from one copy, and its changes in each", () => {
  const doc = new DOMParser().parseFromString(shell(ORIGIN), "text/html");
  const before = "button { color: red; }";
  const after = "button { color: red; }\n.late { color: blue; }";
  const recording: Recording = {
    v: 1,
    path: "/",
    at: 2000,
    events: [
      {
        k: "snap",
        t: 0,
        w: 1280,
        h: 800,
        x: 0,
        y: 0,
        nodes: [
          { i: 1, p: 0, n: "html" },
          { i: 2, p: 1, n: "body" },
          { i: 3, p: 2, n: "sl-button" },
          { i: 4, p: 3, r: 1 },
          { i: 5, p: 4, n: "button" },
          { i: 6, p: 4, n: "style", a: { "data-roll-adopted": "" } },
          { i: 7, p: 6, x: before },
          // Text under an element in a `<style>` isn't its sheet, and never reaches a copy.
          { i: 12, p: 6, n: "b" },
          { i: 13, p: 12, x: "@import url(https://evil.example/x.css);" },
          { i: 8, p: 2, n: "sl-button" },
          { i: 9, p: 8, r: 1 },
          { i: 10, p: 9, n: "button" },
          { i: 11, p: 9, n: "style", a: { "data-roll-adopted": "", "data-roll-same": "6" } },
        ],
      },
      { k: "mut", t: 1000, text: [[7, after]] },
    ],
  };
  const stage = new Stage(doc, recording, ORIGIN);
  const sheets = () => [...doc.querySelectorAll("sl-button")].map((b) => b.shadowRoot?.querySelector("style")?.firstChild?.textContent);
  stage.seek(500);
  expect(sheets()).toEqual([before, before]);
  stage.seek(1500);
  expect(sheets()).toEqual([after, after]);
  stage.seek(200);
  expect(sheets()).toEqual([before, before]);
});

/** A private preview's host answers the player's frame nothing, so roll serves the pictures the
 * recording lists and the player plays each as a `data:` image in its place: an `<img>`'s `src`,
 * the one `srcset` candidate roll served (the others would be asked of the host), and a CSS
 * `url()`. The frame's policy stays as it is; anything that isn't a picture of a type it shows
 * is never played as one. */
it("plays the pictures roll served in their place, once they're here", () => {
  const doc = new DOMParser().parseFromString(shell(ORIGIN), "text/html");
  const png = "data:image/png;base64,iVBORw0KGgo=";
  const webp = "data:image/webp;base64,UklGRg==";
  const bg = "data:image/jpeg;base64,/9j/4AAQ";
  const recording: Recording = {
    v: 1,
    path: "/shop/item",
    at: 0,
    pictures: [`${ORIGIN}/hero.png`, `${ORIGIN}/photo-640.webp`, `${ORIGIN}/bg.jpg`, `${ORIGIN}/page`],
    events: [
      {
        k: "snap",
        t: 0,
        w: 1280,
        h: 800,
        x: 0,
        y: 0,
        nodes: [
          { i: 1, p: 0, n: "html" },
          { i: 2, p: 1, n: "head" },
          { i: 3, p: 2, n: "style" },
          { i: 4, p: 3, x: `.hero { background: url("${ORIGIN}/bg.jpg"); }` },
          { i: 5, p: 1, n: "body" },
          { i: 6, p: 5, n: "img", a: { src: "../hero.png#top" } },
          { i: 7, p: 5, n: "img", a: { src: "/photo-3840.webp", srcset: "/photo-320.webp 320w, /photo-640.webp 640w" } },
          { i: 8, p: 5, n: "img", a: { src: "/page" } },
          { i: 9, p: 5, n: "div", a: { style: `background: url("${ORIGIN}/bg.jpg")` } },
        ],
      },
    ],
  };
  const stage = new Stage(doc, recording, ORIGIN);
  stage.seek(0);
  const imgs = () => [...doc.querySelectorAll("img")];
  // Before they're here: the page as it was recorded (a public preview's host serves these).
  expect(imgs()[0].getAttribute("src")).toBe(`${ORIGIN}/hero.png#top`);
  stage.show(new Map([
    [`${ORIGIN}/hero.png`, png],
    [`${ORIGIN}/photo-640.webp`, webp],
    [`${ORIGIN}/bg.jpg`, bg],
    [`${ORIGIN}/page`, "data:text/html;base64,PHNjcmlwdD4="],
  ]));
  stage.seek(0);
  expect(imgs()[0].getAttribute("src")).toBe(png);
  expect(imgs()[1].getAttribute("srcset")).toBe(`${webp} 640w`);
  expect(imgs()[2].getAttribute("src")).toBe(`${ORIGIN}/page`);
  expect(doc.querySelector("div")?.getAttribute("style")).toContain(bg);
  expect([...doc.querySelectorAll("style")].some((s) => s.textContent?.includes(`url("${bg}")`))).toBe(true);
  expect(doc.documentElement.outerHTML).not.toContain("text/html");
  expect(policy(ORIGIN)).toBe(`default-src 'none'; script-src 'none'; img-src ${ORIGIN} data:; style-src 'unsafe-inline'; font-src data:; base-uri ${ORIGIN}; form-action 'none'`);
});

/** A font from the preview's own hosts is a URL in the recording that roll lists, keeps and serves:
 * the player plays it as a `data:` font in its `@font-face`, so the frame still loads no font. One
 * it isn't served, one another host's the cleaner left out (`none`) and those the recorder said it
 * left out are counted as fonts the replay can't show (its text in a fallback font); one played
 * as `data:` isn't, nor a served font that isn't a font. */
it("plays the fonts roll served in their faces, and counts those it can't show", () => {
  const doc = new DOMParser().parseFromString(shell(ORIGIN), "text/html");
  const api = "https://api-pr7-shop.preview.roll.site";
  const served = "data:font/woff2;base64,d09GMgABAAAAAA";
  const sheet = [
    `@font-face { font-family: Own; src: url("${ORIGIN}/own.woff2") format("woff2"); }`,
    `@font-face { font-family: Api; src: url("${api}/api.woff2") format("woff2"); }`,
    `@font-face { font-family: Far; src: none  format("woff2"); }`,
    `@font-face { font-family: Inline; src: url("${FONT}") format("woff2"); }`,
  ].join("\n");
  const recording: Recording = {
    v: 1,
    path: "/",
    at: 0,
    fonts: [`${ORIGIN}/own.woff2`, `${api}/api.woff2`],
    events: [
      {
        k: "snap",
        t: 0,
        w: 1280,
        h: 800,
        x: 0,
        y: 0,
        nodes: [
          { i: 1, p: 0, n: "html" },
          { i: 2, p: 1, n: "head" },
          { i: 3, p: 2, n: "style", a: { "data-roll-dropped": "2 fonts" } },
          { i: 4, p: 3, x: sheet },
          { i: 5, p: 1, n: "body" },
        ],
      },
    ],
  };
  const stage = new Stage(doc, recording, ORIGIN);
  const got = new Map([[`${ORIGIN}/own.woff2`, served], [`${api}/api.woff2`, "data:image/png;base64,iVBORw0KGgo="]]);
  stage.show(got);
  stage.seek(0);
  const css = [...doc.querySelectorAll("style")].map((s) => s.textContent).join("\n");
  expect(css).toContain(`url("${served}")`);
  expect(css).not.toContain(`${ORIGIN}/own.woff2`);
  // Api's isn't a font (left as its URL, which the policy loads nothing from), Far's was left
  // out, and the recorder said it left out two: four the replay can't show.
  expect(fontsNotShown(recording, got)).toBe(4);
  expect(fontsNotShown(recording, new Map([...got, [`${api}/api.woff2`, served]]))).toBe(3);
});

/** The player's own document in a frame (a browsing context, as the sheet's is): a frame in it has
 * a document of its own. */
function playerDoc(): Document {
  const f = document.createElement("iframe");
  document.body.append(f);
  const doc = f.contentDocument!;
  doc.open();
  doc.write(shell(ORIGIN));
  doc.close();
  return doc;
}

/** A same-origin frame's document plays inside the frame's box, in a frame of the player's with no
 * `src` and the player's `sandbox` (nothing in it runs, nothing gives it another origin), as of
 * each moment: the document it loaded later from then on, and the first again going back. Another
 * origin's frame stays a box that says so. */
it("plays a same-origin frame's document inside its box, in a frame where nothing runs", () => {
  const doc = playerDoc();
  const page = (doc: number, at: number, words: string): RecordedNode[] => [
    { i: at, p: doc, n: "html" },
    { i: at + 1, p: at, n: "head" },
    { i: at + 2, p: at + 1, n: "style" },
    { i: at + 3, p: at + 2, x: "p { color: teal; }" },
    { i: at + 4, p: at, n: "body", a: { onload: "steal()" } },
    { i: at + 5, p: at + 4, n: "script" },
    { i: at + 6, p: at + 5, x: "steal()" },
    { i: at + 7, p: at + 4, n: "p" },
    { i: at + 8, p: at + 7, x: words },
  ];
  const recording: Recording = {
    v: 1,
    path: "/",
    at: 2000,
    events: [
      {
        k: "snap",
        t: 0,
        w: 1280,
        h: 800,
        x: 0,
        y: 0,
        nodes: [
          { i: 1, p: 0, n: "html" },
          { i: 2, p: 1, n: "body" },
          { i: 3, p: 2, n: "iframe", a: { src: "/chart", srcdoc: "<script>steal()</script>", "data-roll-box": "400x300" } },
          { i: 4, p: 3, d: 1 },
          ...page(4, 10, "First page"),
          { i: 5, p: 2, n: "iframe", a: { src: "https://maps.example/embed", "data-roll-frame": "other" } },
        ],
      },
      { k: "mut", t: 1000, rm: [4], add: [{ i: 30, p: 3, d: 1 }, ...page(30, 31, "Second page")] },
    ],
  };
  const stage = new Stage(doc, recording, ORIGIN);
  const box = () => doc.body.querySelector('[data-roll-gone="iframe"]:not([data-roll-frame])')!;
  const inner = () => box().querySelector("iframe")!;
  stage.seek(500);
  expect(inner().getAttribute("sandbox")).toBe("allow-same-origin");
  expect(inner().hasAttribute("src") || inner().hasAttribute("srcdoc")).toBe(false);
  expect(inner().contentDocument?.URL).toBe("about:blank");
  expect(inner().contentDocument?.body.textContent).toBe("First page");
  expect(inner().contentDocument?.querySelector("head style")?.textContent).toBe("p { color: teal; }");
  const markup = doc.documentElement.outerHTML + inner().contentDocument!.documentElement.outerHTML;
  for (const gone of ["<script", "steal()", "onload", "srcdoc", "maps.example"]) expect(markup, gone).not.toContain(gone);
  const other = doc.body.querySelector('[data-roll-frame="other"]')!;
  expect(other.getAttribute("data-roll-gone")).toBe("iframe");
  expect(other.querySelector("iframe")).toBeNull();
  stage.seek(1500);
  expect(inner().contentDocument?.body.textContent).toBe("Second page");
  stage.seek(200);
  expect(inner().contentDocument?.body.textContent).toBe("First page");
});

/** A canvas plays as a box showing the last picture of it the recording has at each moment, going
 * back too; anything that isn't a small PNG, JPEG or WebP is never drawn. */
it("draws each canvas's latest picture at each moment, and nothing else", () => {
  const doc = new DOMParser().parseFromString(shell(ORIGIN), "text/html");
  const first = "data:image/png;base64,iVBORw0KGgo=";
  const second = "data:image/webp;base64,UklGRg==";
  const recording: Recording = {
    v: 1,
    path: "/",
    at: 3000,
    events: [
      {
        k: "snap",
        t: 0,
        w: 1280,
        h: 800,
        x: 0,
        y: 0,
        nodes: [
          { i: 1, p: 0, n: "html" },
          { i: 2, p: 1, n: "body" },
          { i: 3, p: 2, n: "canvas", a: { "data-roll-box": "600x300" } },
          { i: 4, p: 2, n: "div" },
        ],
      },
      { k: "canvas", t: 100, id: 3, d: first },
      { k: "canvas", t: 1000, id: 3, d: second },
      { k: "canvas", t: 1100, id: 4, d: first },
      { k: "canvas", t: 1200, id: 3, d: "data:image/svg+xml;base64,PHN2Zz4=" },
      { k: "canvas", t: 1300, id: 3, d: 'data:image/png;base64,AA=="),url("https://evil.example/x.png' },
      { k: "canvas", t: 1400, id: 3, d: `data:image/png;base64,${"A".repeat(64 << 10)}` },
    ],
  };
  const stage = new Stage(doc, recording, ORIGIN);
  const drawn = () => doc.querySelector('[data-roll-gone="canvas"] img')?.getAttribute("src") ?? null;
  stage.seek(50);
  expect(drawn()).toBeNull();
  stage.seek(500);
  expect(drawn()).toBe(first);
  stage.seek(2000);
  expect(drawn()).toBe(second);
  expect(doc.querySelector("body > div:not([data-roll-gone]) img")).toBeNull();
  stage.seek(200);
  expect(drawn()).toBe(first);
});

/** The network tab's waterfall: a request the browser timed is split into its phases where they
 * were (its DNS, connect, TLS, wait and download, each at its own offset), roll's line of one keeps
 * the browser's phases, and another host's that gave none (no `Timing-Allow-Origin`) is one plain
 * bar over the whole of it, with its host apart from its path. */
it("lays a request's bar out in its phases, and one with none as one plain bar", () => {
  const recording: Recording = {
    v: 1,
    path: "/",
    at: 2000,
    events: [
      { k: "snap", t: 1000, w: 1280, h: 800, x: 0, y: 0, nodes: [] },
      { k: "res", t: 0, ms: 400, u: "/", i: "navigation", s: 200, p: [[0, 0], [10, 20], [30, 20], [50, 20], [100, 200], [300, 100]] },
      { k: "req", t: 1100, method: "POST", path: "/api/pay", status: 502, ms: 200, i: "fetch", p: [[0, 0], [0, 0], [0, 0], [0, 0], [0, 150], [150, 50]] },
      { k: "res", t: 1500, ms: 500, u: "https://cdn.example.com/app.js", i: "script" },
      { k: "req", t: 1600, method: "GET", path: "/v1/me", status: 200, ms: 40, sv: "api" },
    ],
  };
  const rows = timeline(recording, 1000).filter((l) => l.kind === "request");
  expect(rows.map((r) => [r.t, r.host, r.service, r.path])).toEqual([
    [0, null, null, "/"],
    [1100, null, null, "/api/pay"],
    [1500, "https://cdn.example.com", null, "/app.js"],
    [1600, null, "api", "/v1/me"],
  ]);
  const [load, pay, cdn] = rows.map((r) => phaseBars(r, 0, 2000));
  // 2,000 ms of waterfall: each phase at its start's offset, its width its own ms; none for a
  // phase that took no time (no redirect here).
  expect(load).toEqual([
    { phase: "dns", left: 0.5, width: 1 },
    { phase: "connect", left: 1.5, width: 1 },
    { phase: "tls", left: 2.5, width: 1 },
    { phase: "wait", left: 5, width: 10 },
    { phase: "download", left: 15, width: 5 },
  ]);
  expect(pay).toEqual([
    { phase: "wait", left: 55, width: 7.5 },
    { phase: "download", left: 62.5, width: 2.5 },
  ]);
  expect(cdn).toEqual([{ phase: null, left: 75, width: 25 }]);
});
