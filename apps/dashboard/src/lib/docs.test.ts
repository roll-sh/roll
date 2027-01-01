import { existsSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "vitest";
import { DOC_PAGES } from "./docs";
import { findDocs } from "./docs-search";
import { anchors, docHtml, findable } from "./docs-render";
import { docBody, docsList } from "./docs-text";
import { inlineText, parseMarkdown, type Block, type Inline } from "./markdown";
import { SITE_PAGES } from "./site-pages";
import { textAnswer } from "./site-text";

const PUBLIC = join(__dirname, "..", "..", "public");
const PAGES = DOC_PAGES.map((p) => ({ path: p.path, blocks: parseMarkdown(docBody(p.path)) }));
const ids = new Map(PAGES.map((p) => [p.path, new Set([...anchors(p.blocks).values()].map((h) => h.id))]));

/** Every line of text in a page's blocks. */
const lines = (b: Block): Inline[][] =>
  b.t === "p" || b.t === "h" ? [b.c] : b.t === "list" ? b.items : b.t === "table" ? [...b.head, ...b.rows.flat()] : b.t === "quote" ? b.c.flatMap(lines) : b.t === "details" ? [b.summary, ...b.c.flatMap(lines)] : [];
const inlines = (c: Inline[]): Inline[] => c.flatMap((i) => ("c" in i ? [i, ...inlines(i.c)] : [i]));

test("every link in the docs goes somewhere, to a heading that's there", () => {
  const broken: string[] = [];
  for (const { path, blocks } of PAGES) {
    for (const i of blocks.flatMap(lines).flatMap(inlines)) {
      if (i.t !== "link" || /^(https?|mailto):/.test(i.href)) continue;
      const url = new URL(i.href, `https://roll.sh${path}`);
      const to = url.pathname;
      const there = ids.has(to)
        ? !url.hash || ids.get(to)!.has(url.hash.slice(1))
        : to in SITE_PAGES || /^\/(dashboard|signin)\b/.test(to) || existsSync(join(PUBLIC, to)) || !!textAnswer(to, null);
      if (!there) broken.push(`${path}: ${inlineText(i.c)} (${i.href})`);
    }
  }
  expect(broken).toEqual([]);
});

/** The commands the reference has, each with its options. */
const COMMANDS = new Map<string, Set<string>>();
for (const { path, blocks } of PAGES) {
  if (!path.startsWith("/docs/cli/")) continue;
  let options = new Set<string>();
  for (const b of blocks) {
    if (b.t === "h") COMMANDS.set(inlineText(b.c), (options = new Set()));
    else if (b.t === "list") for (const i of b.items) for (const o of (i[0]?.t === "code" ? i[0].v : "").match(/--?[a-z][\w-]*/g) ?? []) options.add(o);
  }
}
const EVERY = COMMANDS.get("Options of every command")!;

/** What's wrong with `roll …` as a guide has it: no such command, or an option it doesn't take. */
function wrong(said: string): string | undefined {
  const words = said.replace(/"[^"]*"|'[^']*'/g, "_").split(/\s+/);
  const length = [4, 3, 2, 1].map((n) => n + 1).find((n) => COMMANDS.has(words.slice(0, n).join(" ")));
  if (!length) return said;
  const end = words.findIndex((w) => w === "--" || /^[|&;<>]/.test(w) || w === "#");
  const takes = COMMANDS.get(words.slice(0, length).join(" "))!;
  const other = words.slice(length, end < 0 ? undefined : end).find((w) => /^--?[a-z]/.test(w) && !takes.has(w.split("=")[0]!) && !EVERY.has(w.split("=")[0]!));
  return other && `${said} (${other})`;
}

test("every roll command in the guides is one the command line has, with options it takes", () => {
  const gone: string[] = [];
  let checked = 0;
  for (const { path, blocks } of PAGES) {
    if (path.startsWith("/docs/cli/")) continue;
    const code = [
      ...blocks.flatMap((b) => (b.t === "code" && b.lang !== "text" ? b.v.split("\n") : [])),
      ...blocks.flatMap(lines).flatMap(inlines).flatMap((i) => (i.t === "code" ? [i.v] : [])),
    ];
    for (const line of code) {
      for (const [said] of line.matchAll(/(?<![\w/.-])roll [a-z].*?(?=\)"|$)/g)) {
        checked++;
        const no = wrong(said);
        if (no) gone.push(`${path}: ${no}`);
      }
    }
  }
  expect(gone).toEqual([]);
  expect(checked).toBeGreaterThan(200);
});

test("a page has one title, its code lit up, and everything it says is found", async () => {
  for (const { path, blocks } of PAGES) {
    expect(blocks.filter((b) => b.t === "h" && b.level === 1), path).toEqual([]);
    expect(blocks[0]?.t, `${path} starts with what it's about`).not.toBe("h");
    if (!path.startsWith("/docs/cli/")) expect(docBody(path), path).not.toMatch(/\{\{|—/);
  }
  const { html, contents } = await docHtml("/docs/apps/deploy");
  expect(contents[0]).toEqual({ id: "1-make-sure-your-app-listens-on-the-right-port", text: "1. Make sure your app listens on the right port", level: 2 });
  expect(html).toContain(`<h2 id="${contents[0]!.id}">`);
  expect(html).toContain("md-copy");
  const all = findable();
  const first = (q: string) => findDocs(all, q)[0]?.path;
  expect(first("load a .env file")).toBe("/docs/apps/variables");
  expect(first("heroku")).toBe("/docs/apps/moving");
  expect(first("roll redis branch")).toBe("/docs/cli/redis");
  expect(first("doppler")).toBe("/docs/secrets/moving");
  expect(findDocs(all, "zebra crossing")).toEqual([]);
});

test("what agents ask for: the list, the OpenAPI file and the catalog that names both", async () => {
  const list = await textAnswer("/docs/llms.txt", null)!.text();
  expect(list).toBe(docsList());
  for (const p of DOC_PAGES) expect(list).toContain(`(https://roll.sh${p.path}.md)`);
  const api = (await textAnswer("/docs/apps-openapi.json", null)!.json()) as { servers: { url: string }[]; paths: Record<string, unknown> };
  expect(api.servers).toEqual([{ url: "https://api.roll.sh", description: "roll.sh" }]);
  expect(api.paths).toHaveProperty(["/v1/apps/services"]);
  const catalog = textAnswer("/.well-known/api-catalog", null)!;
  expect(catalog.headers.get("content-type")).toContain("application/linkset+json");
  expect(await catalog.text()).toContain("https://roll.sh/docs/apps-openapi.json");
});
