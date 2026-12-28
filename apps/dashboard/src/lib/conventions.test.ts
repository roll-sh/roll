import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { expect, it } from "vitest";

/**
 * What the dashboard polish passes settled (docs/dashboard-polish.md), checked so a new page can't
 * quietly bring it back. Each failure says what to use instead. The agents surface and the marketing
 * pages have design systems of their own and aren't checked here.
 */
const root = fileURLToPath(new URL("../components", import.meta.url));
const skip = (rel: string) => rel.startsWith("agents/") || rel.startsWith("marketing/");

function* tsx(dir: string): Generator<string> {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, e.name);
    if (e.isDirectory()) yield* tsx(p);
    else if (e.name.endsWith(".tsx") && !e.name.includes(".test.")) yield p;
  }
}

const files = [...tsx(root)].map((p) => ({ rel: relative(root, p), src: readFileSync(p, "utf8") })).filter((f) => !skip(f.rel));
const parsed = new Map<string, ts.SourceFile>();
const ast = (f: { rel: string; src: string }) => {
  let s = parsed.get(f.rel);
  if (!s) parsed.set(f.rel, (s = ts.createSourceFile(f.rel, f.src, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX)));
  return s;
};
const line = (s: ts.SourceFile, n: ts.Node) => s.getLineAndCharacterOfPosition(n.getStart()).line + 1;
function walk(n: ts.Node, visit: (n: ts.Node) => void) {
  visit(n);
  ts.forEachChild(n, (c) => walk(c, visit));
}

const srcRoot = fileURLToPath(new URL("..", import.meta.url));
function* sources(dir: string): Generator<string> {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const q = join(dir, e.name);
    if (e.isDirectory()) yield* sources(q);
    else if (/\.tsx?$/.test(e.name) && !/\.test\.tsx?$/.test(e.name)) yield q;
  }
}

it("copies go through lib/clipboard, so they work over plain http and a value is cleared after", () => {
  const direct = [...sources(srcRoot)]
    .map((p) => relative(srcRoot, p))
    .filter((rel) => rel !== join("lib", "clipboard.ts") && rel !== join("lib", "copy-plain.ts") && !rel.startsWith("test/"))
    .filter((rel) => /navigator\.clipboard\b/.test(readFileSync(join(srcRoot, rel), "utf8")));
  expect(direct, "copy with copyPlain (text) or copySecret (a value) from @/lib/clipboard (copyPlain alone: @/lib/copy-plain)").toEqual([]);
});

const isFn = (n: ts.Node): n is ts.FunctionLikeDeclaration => ts.isFunctionDeclaration(n) || ts.isFunctionExpression(n) || ts.isArrowFunction(n) || ts.isMethodDeclaration(n);
/** Whether `n` holds a `kind` node outside any function nested in it. */
function holds(n: ts.Node, test: (m: ts.Node) => boolean): ts.Node | null {
  if (test(n)) return n;
  let found: ts.Node | null = null;
  ts.forEachChild(n, (c) => {
    if (!found && !isFn(c)) found = holds(c, test);
  });
  return found;
}
const isHookCall = (m: ts.Node) =>
  ts.isCallExpression(m) && ((ts.isIdentifier(m.expression) && /^use[A-Z0-9]/.test(m.expression.text)) || (ts.isPropertyAccessExpression(m.expression) && /^use[A-Z0-9]/.test(m.expression.name.text)));

it("a component or hook calls its hooks before anything returns (React's order of hooks)", { timeout: 30_000 }, () => {
  const found: string[] = [];
  const all = [...sources(srcRoot)].filter((p) => !p.includes(`${join("src", "test")}`));
  for (const path of all) {
    const src = readFileSync(path, "utf8");
    // Only files that could (parsing all 400 timed out at load 50): a top-level function's return
    // (two spaces in) followed, before that function's closing brace, by a hook call two spaces in.
    // A component nested in another function isn't looked at.
    if (!/^  (?:if \(.*\) )?return\b.*(?:\n(?!\}).*)*?\n  (?:const |let |\[|use)[^\n]*\buse[A-Z0-9]\w*\(/m.test(src)) continue;
    const rel = relative(srcRoot, path);
    const s = ts.createSourceFile(rel, src, ts.ScriptTarget.Latest, true, path.endsWith("x") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
    walk(s, (n) => {
      if (!isFn(n) || !n.body || !ts.isBlock(n.body)) return;
      const name =
        n.name && ts.isIdentifier(n.name) ? n.name.text : ts.isVariableDeclaration(n.parent) && ts.isIdentifier(n.parent.name) ? n.parent.name.text : "";
      if (!/^[A-Z]|^use[A-Z0-9]/.test(name)) return;
      let returned = false;
      for (const st of n.body.statements) {
        const hook = returned && holds(st, isHookCall);
        if (hook) found.push(`${rel}:${line(s, hook)} ${name}`);
        if (holds(st, ts.isReturnStatement)) returned = true;
      }
    });
  }
  expect(found, "move the hook above the early return: React calls a component's hooks in the same order on every render").toEqual([]);
});

it("asks in roll's own dialog, never the browser's confirm(), alert() or prompt()", () => {
  const found: string[] = [];
  for (const f of files) {
    if (f.rel === "confirm-dialog.tsx" || !/\b(confirm|alert|prompt)\(/.test(f.src)) continue;
    const s = ast(f);
    walk(s, (n) => {
      if (!ts.isCallExpression(n)) return;
      const e = n.expression.getText();
      if (["confirm", "alert", "prompt", "window.confirm", "window.alert", "window.prompt"].includes(e)) found.push(`${f.rel}:${line(s, n)} ${e}()`);
    });
  }
  expect(found, "Ask with `await confirmAction(\"Delete …? What happens.\")` from components/confirm-dialog.tsx.").toEqual([]);
});

it("a value cut to its row shows whole on hover (a title), and a credential shown once wraps whole", () => {
  const found: string[] = [];
  for (const f of files) {
    // Parsed only where a cut <code> could be: the whole tree under load timed this test out.
    if (!/<code\b[^>]*\btruncate\b/.test(f.src)) continue;
    const s = ast(f);
    walk(s, (n) => {
      if (!ts.isJsxOpeningElement(n) || n.tagName.getText() !== "code") return;
      const attrs = n.attributes.properties.filter(ts.isJsxAttribute);
      const cls = attrs.find((a) => a.name.getText() === "className")?.initializer?.getText() ?? "";
      if (/\btruncate\b/.test(cls) && !attrs.some((a) => a.name.getText() === "title")) found.push(`${f.rel}:${line(s, n)}`);
    });
  }
  expect(found, "A `<code>` with `truncate` cuts what people need (a host, a port, an id): give it `title={…}` with what it shows, or, for a secret or token shown once, `break-all` so it shows whole (never in a tooltip).").toEqual([]);
  // It parses files: on a loaded machine that takes longer than the default 5 s.
}, 30_000);

it("a solid red button's label is on the fill that reads (AA)", () => {
  const found = files.flatMap((f) => f.src.split("\n").flatMap((l, i) => (/\bbg-danger\b(?![/-])/.test(l) && /\btext-white\b/.test(l) ? [`${f.rel}:${i + 1}`] : [])));
  expect(found, "White text on `bg-danger` is 3.5:1 in dark mode: use `bg-danger-fill` (globals.css).").toEqual([]);
});

it("a focus outline over `outline-none` names its style, so it shows", () => {
  const found = files.flatMap((f) => f.src.split("\n").flatMap((l, i) => (/\boutline-none\b/.test(l) && /\bfocus(-visible|-within)?:outline-\d/.test(l) && !/\bfocus(-visible|-within)?:outline-(solid|dashed|dotted|double)\b/.test(l) ? [`${f.rel}:${i + 1}`] : [])));
  expect(found, "Tailwind 4's `outline-none` sets the outline's style to none, so a focus `outline-2` alone draws nothing: add `focus-visible:outline-solid` (or use `outline-hidden`).").toEqual([]);
});

it("requests to roll's API check their path (apiUrl), so an id from an address can't walk it", () => {
  const raw = /\b(?:fetch|open)\(\s*(?:"[A-Z]+",\s*)?`\$\{ROLL_API\}/;
  const found = [...sources(srcRoot)].flatMap((p) => readFileSync(p, "utf8").split("\n").flatMap((l, i) => (raw.test(l) ? [`${relative(srcRoot, p)}:${i + 1}`] : [])));
  expect(found, "Build the URL with `apiUrl(path)` from lib/roll-api (it refuses a `.`/`..` segment), not `${ROLL_API}${…}`.").toEqual([]);
});

// A control whose only words hide on a phone (`max-sm:hidden`) has no name there: a screen reader
// says "button". It needs an `aria-label` (axe's button-name and link-name at 390 px).
it("a control whose words hide on a phone keeps a name there", () => {
  const found: string[] = [];
  for (const { rel, src } of files) {
    const s = ts.createSourceFile(rel, src, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
    walk(s, (n) => {
      if (!ts.isJsxElement(n)) return;
      const tag = n.openingElement.tagName.getText(s);
      if (!["button", "a", "Link"].includes(tag)) return;
      if (n.openingElement.attributes.properties.some((p) => ts.isJsxAttribute(p) && ["aria-label", "aria-labelledby"].includes(p.name.getText(s)))) return;
      let hidden = 0;
      let named = false;
      for (const c of n.children) {
        if (ts.isJsxText(c)) named ||= c.text.trim() !== "";
        else if (ts.isJsxSelfClosingElement(c)) continue; // an icon
        else if (ts.isJsxElement(c) && c.openingElement.tagName.getText(s) === "span" && /max-sm:hidden/.test(c.openingElement.getText(s)) && !/sr-only/.test(c.openingElement.getText(s))) hidden++;
        else named = true;
      }
      if (hidden && !named) found.push(`${rel}:${line(s, n)}`);
    });
  }
  expect(found, "Give it an aria-label: its words are hidden under 640 px, and an icon alone names nothing.").toEqual([]);
}, 30_000);

// A control sized only by a small padding is under 24 px (WCAG 2.2's 2.5.8): an icon in `p-1` is
// 22, a chip in `py-0.5` with 11–12 px text 22–23. #2197–#2229 fixed some 150 of them, one page at
// a time; this keeps new ones out. Text links inside sentences are exempt and aren't matched.
it("a control sized by a small padding is at least 24 px", () => {
  const small = /(^|\s)(p-(1|0\.5|px)|py-(0\.5|0|px))(\s|$)/;
  const sized = /(^|\s)(size-|min-h-|h-\d|h-\[|leading-[67]\b|py-(1|1\.5|2|3)\b|p-(1\.5|2|3)\b)/;
  const found: string[] = [];
  for (const f of files) {
    const s = ast(f);
    walk(s, (n) => {
      if (!ts.isJsxOpeningElement(n) && !ts.isJsxSelfClosingElement(n)) return;
      if (!["button", "a", "Link", "SureButton"].includes(n.tagName.getText(s))) return;
      const cls = n.attributes.properties.find((a): a is ts.JsxAttribute => ts.isJsxAttribute(a) && a.name.getText(s) === "className");
      const init = cls?.initializer;
      const e = init && ts.isJsxExpression(init) ? init.expression : undefined;
      // The class's fixed part: a string, or a template's text before its first `${…}`.
      const v = init && ts.isStringLiteral(init) ? init.text : e && ts.isNoSubstitutionTemplateLiteral(e) ? e.text : e && ts.isTemplateExpression(e) ? e.head.text : null;
      if (v && small.test(v) && !sized.test(v) && !/(^|\s)(hidden|sr-only|absolute)(\s|$)/.test(v)) found.push(`${f.rel}:${line(s, n)}`);
    });
  }
  expect(found, "Give it a 24 px minimum: `min-h-6` (and `min-w-6` for an icon). A link is inline, so it needs `inline-flex items-center` too; a button centres its content itself.").toEqual([]);
}, 30_000);

// A label around labels names every control inside it after the whole field: previews' Firefox
// and WebKit boxes were both "Flows in other browsers" to a screen reader (#2210). Several
// controls are a group (a settings `Field`'s `group`: a div named by its heading).
it("a label holds one control; several are a group, not a label around labels", () => {
  const found: string[] = [];
  for (const f of files) {
    const s = ast(f);
    const isLabel = (c: ts.Node) => (ts.isJsxElement(c) && c.openingElement.tagName.getText(s) === "label") || (ts.isJsxSelfClosingElement(c) && c.tagName.getText(s) === "label");
    const holdsLabel = (n: ts.JsxElement) => {
      let yes = false;
      const visit = (c: ts.Node) => {
        if (yes) return;
        if (isLabel(c)) yes = true;
        else ts.forEachChild(c, visit);
      };
      n.children.forEach(visit);
      return yes;
    };
    walk(s, (n) => {
      if (!ts.isJsxElement(n)) return;
      const tag = n.openingElement.tagName.getText(s);
      const group = n.openingElement.attributes.properties.some((a) => ts.isJsxAttribute(a) && a.name.getText(s) === "group");
      if ((tag === "label" || (tag === "Field" && !group)) && holdsLabel(n)) found.push(`${f.rel}:${line(s, n)}`);
    });
  }
  expect(found, "Make it a group: `<Field group …>` (a div with role=group named by its heading), or a `<fieldset>` with a `<legend>`, so each control keeps its own label's name.").toEqual([]);
});

// "Invalid" alone tells a screen reader nothing to fix: the field names the element that says why,
// so the reason is read with it (GitHub's and Linear's forms). Checked in the element's own
// attributes, or in the object literal a spread hands them from (template-input.tsx).
it("a field marked invalid names what says why (aria-describedby)", () => {
  const found: string[] = [];
  for (const path of sources(srcRoot)) {
    if (!path.endsWith(".tsx")) continue;
    const src = readFileSync(path, "utf8");
    if (!src.includes("aria-invalid")) continue;
    const rel = relative(srcRoot, path);
    const s = ts.createSourceFile(rel, src, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
    const name = (p: ts.Node) => (ts.isJsxAttribute(p) ? p.name.getText(s) : ts.isPropertyAssignment(p) || ts.isShorthandPropertyAssignment(p) ? (ts.isStringLiteral(p.name) ? p.name.text : p.name.getText(s)) : "");
    walk(s, (n) => {
      if (name(n) !== "aria-invalid") return;
      const props = (n.parent as ts.JsxAttributes | ts.ObjectLiteralExpression).properties;
      if (props.some((p) => ["aria-describedby", "aria-errormessage"].includes(name(p)))) return;
      found.push(`${rel}:${line(s, n)}`);
    });
  }
  expect(found, "Say why with the field: give the element that shows its error an id from `useId()` and add `aria-describedby={bad ? id : undefined}` beside `aria-invalid` (if nothing says why, add one sentence in `text-[11.5px] text-danger`).").toEqual([]);
}, 20_000);

// ⌘K is how people jump (Linear's): billing, invites and a new org weren't in it until #2279.
// Every app route without a parameter is one of its pages, or says here why not.
const NOT_IN_PALETTE: Record<string, string> = {
  "/dashboard/apps/alerts": "an alert message's Acknowledge link: it needs ?project=&alert=",
  "/dashboard/agents/visit": "a person's visit to a sandbox's preview, opened from its address",
  "/dashboard/apps/visit": "a gated environment's sign-in, opened from its URL",
  "/dashboard/queues/queues": "a queue host's old address, which only leads on",
  "/dashboard/previews/note": "a note's popup, opened from a preview",
  "/dashboard/previews/visit": "a team member's visit to a preview, opened from its link",
  "/dashboard/streams": "a stream's old address, which only leads on",
  "/dashboard/databases": "a Postgres database's old address, which only leads on",
  "/dashboard/sqlite": "where roll's mails lead, which only leads on",
  "/dashboard/mysql": "where roll's mails lead, which only leads on",
  "/dashboard/search": "a list's old address, which only leads on",
  "/dashboard/nosql": "a list's old address, which only leads on",
  "/dashboard/redis": "a list's old address, which only leads on",
  "/dashboard/queues": "a list's old address, which only leads on",
  "/dashboard/apps": "a list's old address, which only leads on",
  "/dashboard/tasks": "Tasks' old address, which only leads on",
  "/dashboard/deploy": "a Deploy to roll button's landing: it needs the repository it deploys",
  "/dashboard/storage": "an IAM user's buckets, after their sign-in: everybody else is led on",
  "/dashboard/storage/-/signin": "an IAM user's sign-in form, from Storage",
  "/dashboard/bots/inbox": "the bots' own places (`botJumps`)",
  "/dashboard/bots/new": "the bots' own action (`botJumps`)",
  "/dashboard/bots/settings": "the bots' own places (`botJumps`)",
};
it("every app page is in ⌘K, or says why not", async () => {
  const { PAGES } = await import("./jump");
  const hrefs = new Set(PAGES.map((p) => p.href));
  const routes = fileURLToPath(new URL("../routes/dashboard", import.meta.url));
  const paths = [...sources(routes)]
    .map((f) => relative(routes, f))
    .filter((f) => f.endsWith(".tsx") && !f.includes("$"))
    .map((f) => ("/dashboard/" + f.replace(/\.tsx$/, "").replace(/(^|\/)index$/, "").replace(/\[(.)\]/g, "$1")).replace(/\/$/, ""));
  const missing = paths.filter((p) => !hrefs.has(p) && !NOT_IN_PALETTE[p]);
  expect(missing, "Add it to `PAGES` in lib/jump.ts (with `also` words people would type for it), or to NOT_IN_PALETTE here with why.").toEqual([]);
});

it("hovers and selections use the foreground colour, which shows in light mode too", () => {
  const found = files.flatMap((f) => (f.src.match(/\bbg-white\/\[[^\]]+\]/g) ?? []).map((m) => `${f.rel}: ${m}`));
  expect(found, "`bg-white/[…]` is white on white in light mode: use `bg-fg/[…]` (the same alpha reads the same in dark).").toEqual([]);
});

/** Scrollers that stay plain: a sticky first column (the fade would dim it) and code, whose lines run off on purpose. */
const UNFADED = new Set(["secrets/grid.tsx", "code/diff.tsx", "code/markdown.tsx", "repo/code-lines.tsx"]);

it("a file that takes only the loading lines from components/ui takes them from components/loading", () => {
  // `ui.tsx` re-exports `Connecting`, but importing it there loads all of `ui` (its icons, the dot
  // field, the clipboard): the repo page carried 15 KiB for it.
  const found = files.filter((f) => /^import \{ Connecting \} from "[^"]*\bui";$/m.test(f.src)).map((f) => f.rel);
  expect(found, 'Import it as `import { Connecting } from "@/components/loading"`.').toEqual([]);
});

it("a strip or table that scrolls sideways fades where it runs off", () => {
  const found = files.flatMap((f) =>
    UNFADED.has(f.rel) ? [] : f.src.split("\n").flatMap((l, i) => (/<div\b[^>]*\boverflow-x-auto\b/.test(l) && !l.includes("scroll-fade-x") ? [`${f.rel}:${i + 1}`] : [])),
  );
  expect(found, "Add `scroll-fade-x` beside `overflow-x-auto` (globals.css). A bordered scroller keeps its border on a wrapper: `<div className=\"overflow-hidden rounded-lg border\"><div className=\"scroll-fade-x overflow-x-auto\">`.").toEqual([]);
});

// Dialogs every page can open, whose code only the opening needs: the shell holds a small host
// that loads them on first open or when the page is idle (components/on-demand.ts).
const ON_DEMAND = [
  { module: "workspace/new-project", host: "workspace/new-project-open.tsx" },
  { module: "bots/new-bot", host: "bots/new-bot-open.tsx" },
];

it("a dialog every page can open loads when it opens, not with the page", () => {
  // Each static import, resolved to a path under components/ (`@/components/x`, `./x`, `../x`).
  const imports = (f: { rel: string; src: string }) =>
    [...f.src.matchAll(/^import[^;]*?from "([^"]+)";/gm)].map(([, spec]) =>
      spec.startsWith("@/components/") ? spec.slice("@/components/".length) : spec.startsWith(".") ? join(dirname(f.rel), spec) : spec,
    );
  const found = files.flatMap((f) =>
    ON_DEMAND.filter(({ module, host }) => f.rel !== host && imports(f).includes(module)).map(({ module, host }) => `${f.rel} imports ${module} (open it through ${host})`),
  );
  expect(found, "Importing the dialog's module puts its code (a repository picker, roll code's names) in every page's first load.").toEqual([]);
});

// The first test to parse every component (about 2 s alone) passed 5 s when the whole suite ran.
it("lucide icons are 14-16 px, never 12", () => {
  const found: string[] = [];
  for (const f of files) {
    if (!f.src.includes("lucide-react")) continue;
    const s = ast(f);
    const icons = new Set<string>();
    for (const st of s.statements)
      if (ts.isImportDeclaration(st) && (st.moduleSpecifier as ts.StringLiteral).text === "lucide-react" && st.importClause?.namedBindings && ts.isNamedImports(st.importClause.namedBindings))
        for (const el of st.importClause.namedBindings.elements) icons.add(el.name.text);
    walk(s, (n) => {
      if (!(ts.isJsxSelfClosingElement(n) || ts.isJsxOpeningElement(n)) || !icons.has(n.tagName.getText())) return;
      const cls = n.attributes.properties.find((a) => ts.isJsxAttribute(a) && a.name.getText() === "className");
      const text = cls && ts.isJsxAttribute(cls) ? (cls.initializer?.getText() ?? "") : "";
      if (/(^|[\s"`{])size-3(?=[\s"`}]|$)/.test(text)) found.push(`${f.rel}:${line(s, n)} <${n.tagName.getText()}>`);
    });
  }
  expect(found, "AGENTS.md: icons are 14-16 px. Use `size-3.5` (or `size-4`).").toEqual([]);
}, 20_000);

/**
 * Elements a click does something on but a keyboard can't reach. These are on purpose: the
 * canvas's cards (keys of their own), the drawer's backdrop, wrappers that stop a click reaching
 * the row they sit in, and tasks' error line, which a click dismisses.
 */
const CLICK_ONLY_ALLOWED = new Set([
  "app-shell.tsx <div>",
  "apps/deployments.tsx <div>",
  "tasks/messages.tsx <span>",
  "tasks/schedules.tsx <div>",
  "tasks/tasks.tsx <p>",
  // A README's body catches its own links' clicks (an Enter on a link is a click too).
  "repo/sections.tsx <div>",
]);

it("rows and cells that open something on a click take the keyboard too", () => {
  const tags = new Set(["li", "tr", "td", "div", "span", "p", "section", "article", "img", "header", "footer", "label", "h2", "h3"]);
  const found: string[] = [];
  for (const f of files) {
    if (!f.src.includes("onClick")) continue;
    const s = ast(f);
    walk(s, (n) => {
      if (!(ts.isJsxOpeningElement(n) || ts.isJsxSelfClosingElement(n)) || !tags.has(n.tagName.getText())) return;
      const names = n.attributes.properties.filter(ts.isJsxAttribute).map((a) => a.name.getText());
      if (names.includes("onClick") && !names.some((x) => ["role", "tabIndex", "onKeyDown", "onKeyUp", "aria-hidden"].includes(x))) {
        const key = `${f.rel} <${n.tagName.getText()}>`;
        if (!CLICK_ONLY_ALLOWED.has(key)) found.push(`${f.rel}:${line(s, n)} <${n.tagName.getText()}>`);
      }
    });
  }
  expect(found, "Spread `{...pressable(() => open())}` from components/ui.tsx in place of `onClick`: it takes Tab, Enter and Space.").toEqual([]);
}, 20_000);

/** What a route's `loader`, `beforeLoad`, `head` or `pendingComponent` may import: those parts
 *  aren't code-split, so whatever they import goes in the entry every page downloads first. */
const ENTRY_ALLOWED = new Set([
  "@/lib/head",
  "@/lib/prefetch",
  "@/lib/public-pages",
  "@/lib/repo-in-project",
  "@/lib/roll-api",
  "@/lib/search",
  // roll code's early GETs and short ids, not its client (code-api.ts loads with the code pages).
  "@/lib/code-shell",
  "@/lib/code-names",
  "@/lib/code-meta",
  // Which paths an opened card reads first, not the clients that read them.
  "@/lib/first-asks",
  // Skeletons small enough to show before the page's chunk.
  "@/components/repo/table-skeleton",
  "@/components/repo/public-header",
  // Whose frame a public page has: loads the signed-in one, holds nothing of it.
  "@/components/sheet/frame",
  "@roll/brand",
]);
const OUTSIDE_COMPONENT = new Set(["loader", "beforeLoad", "head", "pendingComponent", "validateSearch", "context", "loaderDeps"]);

const routes = fileURLToPath(new URL("../routes", import.meta.url));
function* routeTs(dir: string): Generator<string> {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const q = join(dir, e.name);
    if (e.isDirectory()) yield* routeTs(q);
    else if (/\.tsx?$/.test(e.name) && !e.name.includes(".test.")) yield q;
  }
}
const routeFiles = [...routeTs(routes)].map((p) => ({ rel: relative(routes, p), src: readFileSync(p, "utf8") }));

it("a route's loader, head and skeleton import nothing a single page needs", () => {
  const found: string[] = [];
  for (const { rel, src } of routeFiles) {
    const s = ts.createSourceFile(rel, src, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
    const from = new Map<string, string>();
    for (const st of s.statements) {
      if (!ts.isImportDeclaration(st) || !st.importClause || st.importClause.isTypeOnly) continue;
      const mod = (st.moduleSpecifier as ts.StringLiteral).text;
      if (st.importClause.name) from.set(st.importClause.name.text, mod);
      const b = st.importClause.namedBindings;
      if (b && ts.isNamedImports(b)) for (const e of b.elements) if (!e.isTypeOnly) from.set(e.name.text, mod);
    }
    walk(s, (n) => {
      if (!ts.isPropertyAssignment(n) || !ts.isIdentifier(n.name) || !OUTSIDE_COMPONENT.has(n.name.text)) return;
      if (!ts.isObjectLiteralExpression(n.parent) || !ts.isCallExpression(n.parent.parent)) return;
      const part = n.name.text;
      walk(n.initializer, (m) => {
        if (!ts.isIdentifier(m) || (ts.isPropertyAccessExpression(m.parent) && m.parent.name === m)) return;
        const mod = from.get(m.text);
        if (mod && mod.startsWith("@/") && !ENTRY_ALLOWED.has(mod)) found.push(`${rel}:${line(s, m)} ${part} → ${mod}`);
      });
    });
  }
  expect(
    [...new Set(found)],
    "Only a route's component is code-split: import a page's client with `prefetchVia(() => import(…), …)` or `await import()`, and give a skeleton a small module (apps/dashboard/AGENTS.md).",
  ).toEqual([]);
});

it("server functions live in src/lib, and loaders import them on demand", () => {
  const found = routeFiles.filter((f) => /\bcreateServerFn\b/.test(f.src)).map((f) => f.rel);
  expect(
    found,
    "A server function in a route module puts the server-function runtime in every page's first load: define it in `src/lib/*-server.ts` and call it from the loader through `await import()` (apps/dashboard/AGENTS.md).",
  ).toEqual([]);
});

/**
 * The app shell is on every page, and so is everything it imports without `import()`. The motion
 * library is as big again as React's DOM half: it comes with the agents surface and the first
 * dialog that opens (components/agents/agents-page.tsx, ui/dialog.tsx's crossfade), never in a
 * page's first load. Static imports only; `import type` and `import()` don't count.
 */
/** Modules the shell and Home use only a part of, that part kept in a file of its own. */
const SHELL_PARTS_ONLY = [
  ...["access-api", "accounts-api", "apps-api", "storage-api", "nosql-api", "redis-api", "sqlite-api", "mysql-api", "serverless-api", "mcp-gateway-api", "search-api", "code-api", "secrets-api"].map((c) => `lib/${c}.ts`),
  "components/workspace/elevation.tsx", // the sidebar's part: elevation-notes.tsx
  "lib/queue.ts", // the merge queue's view logic; who may do what is lib/code-perms.ts
  "lib/orgs-seam.ts", // the public header's account menu loads it when it opens
];

// Every page loads the app shell's static imports first, and Home is the page most visits start
// on; a bundle keeps a module whole, so what they import is all of it. These stay out: the motion
// library, Base UI (the shell's dialogs and Home's Connect an agent load it when they first open,
// components/lazy-dialogs.tsx), and the product clients whose few calls the shell makes are in a file of their own
// (`SHELL_PARTS_ONLY`: access, accounts, apps, storage, NoSQL, Redis, search, code, secrets, the MCP gateway, a project's elevation
// panel).
/** The static import chains from `roots` that reach a module `bad` names (a package name, or a file). */
function reaching(roots: string[], bad: (spec: string, file: string | null) => boolean): string[] {
  const src = fileURLToPath(new URL("..", import.meta.url));
  const resolve = (from: string, spec: string): string | null => {
    const base = spec.startsWith("@/") ? join(src, spec.slice(2)) : spec.startsWith(".") ? join(dirname(from), spec) : null;
    if (!base) return null;
    for (const p of [base, `${base}.ts`, `${base}.tsx`, join(base, "index.ts"), join(base, "index.tsx")]) {
      try {
        if (readFileSync(p, "utf8") !== undefined) return p;
      } catch {
        // not this one
      }
    }
    return null;
  };
  const from = new Map<string, string>(); // file -> the file that imported it
  const queue = roots.map((r) => join(src, r));
  for (const root of queue) from.set(root, "");
  const found: string[] = [];
  while (queue.length) {
    const file = queue.shift()!;
    const text = readFileSync(file, "utf8");
    for (const [, spec] of text.matchAll(/^import(?!\s+type\b)[^;]*?from\s+"([^"]+)";/gm)) {
      const next = resolve(file, spec);
      if (bad(spec, next && relative(src, next))) {
        const chain = [];
        for (let f = file; f; f = from.get(f)!) chain.unshift(relative(src, f));
        found.push(`${chain.join(" → ")} → ${spec}`);
        continue;
      }
      if (next && !from.has(next)) {
        from.set(next, file);
        queue.push(next);
      }
    }
  }
  return found;
}

it("nothing every page or Home loads imports the motion library, Base UI or a whole product client", () => {
  const found = reaching(
    // The public header is in the entry too: route skeletons show it (`ENTRY_ALLOWED`); the root
    // route is on every page, public ones too (the teammate panel's host loads on demand from it).
    ["components/app-shell.tsx", "routes/dashboard/index.tsx", "components/repo/public-header.tsx", "routes/__root.tsx"],
    (spec, file) => spec === "motion/react" || spec === "motion" || spec === "framer-motion" || spec.startsWith("@base-ui/") || (file !== null && SHELL_PARTS_ONLY.includes(file)),
  );
  expect(found, "Load it with the code that needs it (`onDemand`, `lazy`, `import()`), or import the shell's part (`access-approvals.ts`, `apps-services.ts`, `storage-buckets.ts`…), not where the shell can reach it statically.").toEqual([]);
});

// Every page's first load (the entry) holds the root route, the route skeletons' modules and the
// public header. What only a dashboard page or an opened panel needs comes with that page's chunk:
// components/ui.tsx (its icons, `DotField`, the clipboard; #2161), the workspace's every-product
// client and the bots' team state (the teammate panel's host, on every page from the root: #2198).
const ENTRY_KEEPS_OUT = ["components/ui.tsx", "lib/workspace-resources.ts", "lib/workspace-store.ts", "lib/bots-team.ts", "lib/bot-state.ts", "lib/bots-api.ts"];
it("nothing in every page's first load imports what only a dashboard page needs", () => {
  const found = reaching(["routes/__root.tsx", "components/repo/public-header.tsx", "components/loading.tsx", "components/error-page.tsx", "components/not-found.tsx"], (_spec, file) => file !== null && ENTRY_KEEPS_OUT.includes(file));
  expect(found, "Load it with the code that needs it (`lazy`, `onDemand`, `import()`), or import the small module the part lives in (menu-keys.ts, loading.tsx, resource-key.ts).").toEqual([]);
});

// The project canvas shows no menu or dialog before a click: its sheets, the deploy review and a
// card's More menu load with its other on-demand parts (project-page.tsx's `ON_DEMAND`).
it("the project canvas's first load has no Base UI", () => {
  const found = reaching(["routes/dashboard/projects/$id.tsx"], (spec) => spec.startsWith("@base-ui/"));
  expect(found, "Load the menu or dialog when it's first opened (`onDemand`, components/lazy-dialogs.tsx).").toEqual([]);
});

it("an effect never returns a scroll: browsers answer it with a promise, and React takes the page down", () => {
  const found: string[] = [];
  for (const f of files) {
    if (!f.src.includes("scroll")) continue;
    const s = ast(f);
    walk(s, (n) => {
      if (!ts.isCallExpression(n) || !/^use(Layout)?Effect$/.test(n.expression.getText())) return;
      const run = n.arguments[0];
      const back = run && ts.isArrowFunction(run) && ts.isCallExpression(run.body) ? run.body.expression : undefined;
      if (back && ts.isPropertyAccessExpression(back) && /^scroll(IntoView|To|By)?$/.test(back.name.text)) found.push(`${f.rel}:${line(s, n)}`);
    });
  }
  expect(found, "Put `void` before the call, or braces round it: an effect returns its end or nothing.").toEqual([]);
}, 30_000);

it("a native select says what it picks (a label, or aria-label where none shows)", () => {
  const found: string[] = [];
  for (const f of files) {
    if (!f.src.includes("<select")) continue;
    const s = ast(f);
    walk(s, (n) => {
      if (!(ts.isJsxOpeningElement(n) || ts.isJsxSelfClosingElement(n)) || n.tagName.getText() !== "select") return;
      const props = n.attributes.properties;
      if (props.some((a) => ts.isJsxSpreadAttribute(a) || ["aria-label", "aria-labelledby", "id"].includes(a.name?.getText() ?? ""))) return;
      // Inside a <label>, or a `Field` that renders one (redis', queues'; tasks' `Field` is a div).
      for (let p: ts.Node | undefined = n.parent; p; p = p.parent) {
        if (!ts.isJsxElement(p)) continue;
        const tag = p.openingElement.tagName.getText();
        if (tag === "label" || (tag === "Field" && !f.rel.startsWith("tasks/"))) return;
      }
      found.push(`${f.rel}:${line(s, n)}`);
    });
  }
  expect(found, "A `<select>` with no name reads as \"combo box\" to a screen reader (axe `select-name`, critical): wrap it in a `<label>` with its words, or give it `aria-label` when its row says it already.").toEqual([]);
}, 30_000);

it("a button in a form that does something else doesn't send the form too", () => {
  type Parts = { s: ts.SourceFile; made: Map<string, ts.Node>; from: Map<string, [string, string]> };
  const read = new Map<string, Parts>();
  /** What a file makes, and what it takes from where. */
  const parts = (path: string): Parts => {
    const known = read.get(path);
    if (known) return known;
    const s = ts.createSourceFile(path, readFileSync(path, "utf8"), ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
    const it: Parts = { s, made: new Map(), from: new Map() };
    read.set(path, it);
    for (const st of s.statements) {
      if (ts.isFunctionDeclaration(st) && st.name) it.made.set(st.name.text, st);
      if (ts.isVariableStatement(st)) for (const d of st.declarationList.declarations) it.made.set(d.name.getText(s), d);
      const named = ts.isImportDeclaration(st) && st.importClause?.namedBindings;
      if (!named || !ts.isNamedImports(named)) continue;
      const at = (st.moduleSpecifier as ts.StringLiteral).text;
      const base = at.startsWith("@/") ? join(srcRoot, at.slice(2)) : at.startsWith(".") ? join(dirname(path), at) : null;
      const to = base && [`${base}.tsx`, join(base, "index.tsx")].find((p) => existsSync(p));
      if (to) for (const e of named.elements) it.from.set(e.name.text, [to, (e.propertyName ?? e.name).text]);
    }
    return it;
  };
  const found = new Set<string>();
  const been = new Set<string>();
  /** The buttons in `n`, and in the parts it's made of. */
  const look = (path: string, n: ts.Node) => {
    const { s, made, from } = parts(path);
    walk(n, (n) => {
      if (!ts.isJsxOpeningElement(n) && !ts.isJsxSelfClosingElement(n)) return;
      const tag = n.tagName.getText(s);
      const has = (name: string) => n.attributes.properties.some((a) => ts.isJsxAttribute(a) && a.name.getText(s) === name);
      if (tag === "button" && has("onClick") && !has("type")) found.add(`${relative(root, path)}:${line(s, n)}`);
      const [where, name] = made.has(tag) ? [path, tag] : (from.get(tag) ?? []);
      const part = where && name && !been.has(where + name) && parts(where).made.get(name);
      if (!part) return;
      been.add(where + name);
      look(where, part);
    });
  };
  for (const f of files) {
    if (!f.src.includes("<form")) continue;
    const path = join(root, f.rel);
    const { s } = parts(path);
    walk(s, (n) => void (ts.isJsxElement(n) && n.openingElement.tagName.getText(s) === "form" && n.children.forEach((c) => look(path, c))));
  }
  expect([...found], "A `<button>` in a form sends it unless it says otherwise: add `type=\"button\"` to one with an `onClick` of its own.").toEqual([]);
}, 30_000);

it("an address on this install says this install's name, not roll.sh", () => {
  // `files` leaves out marketing, whose pages are roll.sh's own. A link to roll's site stays.
  const found = files.flatMap((f) => [...f.src.matchAll(/(?<!https:\/\/(?:docs\.)?)\broll\.sh\//g)].map((m) => `${f.rel}:${f.src.slice(0, m.index).split("\n").length}`));
  expect(found, "Self-hosted, a page lives on the server's own name: `const site = useSiteHost()` (lib/site.ts), then `${site}/${name}`.").toEqual([]);
});
