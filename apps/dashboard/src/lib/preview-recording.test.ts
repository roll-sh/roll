// @vitest-environment jsdom
import { expect, it } from "vitest";
import { type Recording, Stage, policy, shell } from "./preview-recording";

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
