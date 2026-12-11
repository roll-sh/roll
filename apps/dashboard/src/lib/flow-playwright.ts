/**
 * A flow as a `@playwright/test` spec (docs/previews.md, "Flows: recorded sessions as regression
 * tests", "Exported as a Playwright test"): its page loaded from `BASE_URL`, its steps in order
 * with the selectors it recorded, its assertions as `expect`, its checkpoints as
 * `toHaveScreenshot`, and the sign-in roll takes first on its service as a `test.beforeEach`.
 *
 * A typed value is never written: a flow's given value, and a sign-in's value of its own, become a
 * variable the test reads (`process.env.CHECKOUT_EMAIL`), named in the header; a sign-in's `$NAME`
 * becomes `process.env.NAME`. A step with no Playwright equivalent becomes a comment saying what it
 * was, so the file always runs. Pure: no React, no fetch.
 */
import type { FlowStep, PageState } from "./previews-api";

/** A sign-in's steps (`github.login`, `github.logins.<service>`), as roll's settings answer them. */
export interface FlowSignIn {
  /** Where roll keeps it: `github.login` or `github.logins.<service>`. */
  from: string;
  page: string;
  steps: PageState["steps"];
}

export interface FlowToExport {
  name: string;
  page: string;
  steps: FlowStep[];
  /** The service it replays on (none: the preview's first). */
  service?: string;
}

/**
 * The sign-in roll takes first on a flow's service ("Signed in on every service"): its own in
 * `github.logins`, else the screenshots' `github.login` when it's the preview's first service (a
 * flow with no service is on the first; `first` unknown, as when its preview is gone: only then).
 */
export function flowSignIn(
  service: string | undefined,
  first: string | undefined,
  github: { login?: { page: string; steps: PageState["steps"] } | null; logins?: Record<string, { page: string; steps: PageState["steps"] }> },
): FlowSignIn | null {
  const own = service ? github.logins?.[service] : undefined;
  if (own) return { from: `github.logins.${service}`, ...own };
  if (github.login && (!service || service === first)) return { from: "github.login", ...github.login };
  return null;
}

/** The file a flow exports to: `checkout.spec.ts`. */
export const specFileName = (flow: string) => `${flow}.spec.ts`;

/** A JS string literal, safe in code and in a line comment (JSON leaves U+2028 and U+2029 raw,
 * which end a line in JavaScript). */
function lit(s: string): string {
  return JSON.stringify(s).replace(/\u2028/g, "\\u2028").replace(/\u2029/g, "\\u2029");
}

/** A `$NAME` the preview's environment gives (roll's `settings::var_ref`), or null. */
function varRef(t: string): string | null {
  return /^\$([A-Z_][A-Z0-9_]{0,63})$/.test(t) ? t.slice(1) : null;
}

/** A step as a comment names it: what it does, never a value typed (the file is shared; a typed
 *  value can be a password the flow holds in the clear). */
function told(s: unknown): string {
  const step = s as Record<string, unknown>;
  if (step && typeof step === "object" && Array.isArray(step.type)) return JSON.stringify({ ...step, type: [step.type[0], "…"] });
  return JSON.stringify(s);
}

/** A variable name's part from a selector: `#email`, `input[name="email"]`, `[data-testid="card-no"]` → `EMAIL`, `CARD_NO`. */
function fieldName(selector: string): string {
  const named = selector.match(/^#([\w-]+)$/) ?? selector.match(/\[(?:name|data-testid|data-test)="([^"]+)"\]$/);
  const part = (named?.[1] ?? "").toUpperCase().replace(/[^A-Z0-9]+/g, "_").replace(/^_+|_+$/g, "");
  return part || "VALUE";
}

/**
 * The spec for `flow`. `baseUrl`: the preview's address for its service, the default when
 * `BASE_URL` isn't set (never one carrying the preview's access token). `signIn`: what roll signs
 * its service in with first, if anything.
 */
export function flowSpec(flow: FlowToExport, opts: { baseUrl: string | null; signIn: FlowSignIn | null }): string {
  const vars: { name: string; why: string }[] = [];
  /** A variable of its own for a value this file never holds, unique in the file. */
  const own = (prefix: string, selector: string, why: string) => {
    const base = `${/^[0-9]/.test(prefix) ? "FLOW_" : ""}${prefix}_${fieldName(selector)}`;
    let name = base;
    for (let n = 2; vars.some((v) => v.name === name); n++) name = `${base}_${n}`;
    vars.push({ name, why });
    return name;
  };
  const env = (name: string) => `process.env.${name} ?? ""`;
  const at = (selector: string) => `page.locator(${lit(selector)}).first()`;
  const goto = (path: string) => `await page.goto(new URL(${lit(path)}, BASE_URL).href);`;

  const signInLines: string[] = [];
  if (opts.signIn) {
    signInLines.push(goto(opts.signIn.page));
    opts.signIn.steps.forEach((s, i) => {
      const step = s as Record<string, unknown>;
      if (typeof step.click === "string") signInLines.push(`await ${at(step.click)}.click();`);
      else if (Array.isArray(step.type) && typeof step.type[0] === "string") {
        const [selector, text] = step.type as [string, string];
        const named = typeof text === "string" ? varRef(text) : null;
        if (named && !vars.some((v) => v.name === named)) vars.push({ name: named, why: `the preview's variable $${named}, as roll's sign-in (${opts.signIn?.from}) types into ${lit(selector)}` });
        const name = named ?? own("SIGN_IN", selector, `typed into ${lit(selector)} by roll's sign-in (${opts.signIn?.from}): its value is kept sealed in roll and isn't exported`);
        signInLines.push(`await ${at(selector)}.fill(${env(name)});`);
      } else if (Array.isArray(step.choose) && typeof step.choose[0] === "string" && typeof step.choose[1] === "number") signInLines.push(`await ${at(step.choose[0])}.selectOption({ index: ${step.choose[1] - 1} });`);
      else if (typeof step.press === "string") signInLines.push(`await page.keyboard.press(${lit(step.press)});`);
      else if (typeof step.wait === "number") signInLines.push(`await page.waitForTimeout(${step.wait});`);
      else signInLines.push(`// sign-in step ${i + 1}, ${lit(told(s))}: no Playwright equivalent in this export, left out.`);
    });
  }

  const prefix = flow.name.toUpperCase().replace(/[^A-Z0-9]+/g, "_");
  const body: string[] = [goto(flow.page)];
  const lastShot = flow.steps.lastIndexOf("shot");
  let shots = 0;
  flow.steps.forEach((s, i) => {
    const n = i + 1;
    if (i > lastShot) {
      body.push(`// step ${n}, ${lit(told(s))}: after the last checkpoint, where roll's replay ends; left out.`);
      return;
    }
    body.push(flowStep(s, n));
  });

  function flowStep(s: FlowStep, n: number): string {
    if (s === "shot") return `await expect(page).toHaveScreenshot(${lit(`${flow.name}-${++shots}.png`)}); // step ${n}: checkpoint ${shots}`;
    const step = s as Record<string, unknown>;
    if (typeof step.click === "string") return `await ${at(step.click)}.click(); // step ${n}`;
    if (Array.isArray(step.type) && typeof step.type[0] === "string") {
      const [selector, value] = step.type as [string, unknown];
      const name = own(
        prefix,
        selector,
        value === null
          ? `typed into ${lit(selector)} at step ${n}: roll has no value for it yet (its replay stops before this step until one is given in the flow's editor)`
          : `typed into ${lit(selector)} at step ${n}: the value given in roll's flow editor, kept sealed there and not exported`,
      );
      return `await ${at(selector)}.fill(${env(name)}); // step ${n}`;
    }
    if (Array.isArray(step.press) && typeof step.press[0] === "string" && typeof step.press[1] === "string") return `await ${at(step.press[0])}.press(${lit(step.press[1])}); // step ${n}`;
    if (typeof step.scroll === "number") return `await page.evaluate((y) => window.scrollTo(0, y), ${step.scroll}); // step ${n}`;
    if (typeof step.wait === "number") return `await page.waitForTimeout(${step.wait}); // step ${n}`;
    // roll waits up to 5 s for each, as `expect` does by default.
    if (typeof step.text === "string") return `await expect(page.locator("body")).toContainText(${lit(step.text)}, { useInnerText: true }); // step ${n}`;
    if (typeof step.present === "string") return `await expect(page.locator(${lit(step.present)}).filter({ visible: true }).first()).toBeVisible(); // step ${n}`;
    if (typeof step.absent === "string") return `await expect(page.locator(${lit(step.absent)}).filter({ visible: true })).toHaveCount(0); // step ${n}`;
    if (typeof step.path === "string") return `await expect.poll(() => new URL(page.url()).pathname).toBe(${lit(step.path)}); // step ${n}`;
    return `// step ${n}, ${lit(JSON.stringify(s))}: no Playwright equivalent in this export, left out.`;
  }

  const head = [
    `// ${specFileName(flow.name)}: roll previews' flow ${lit(flow.name)}${flow.service ? ` on ${lit(flow.service)}` : ""}, exported from roll's dashboard`,
    "// (the previews settings' Flows). Its steps in roll's order, with the selectors it recorded; its",
    "// checkpoints are screenshots, compared with the ones this test saves on its first run.",
    "//",
    "// Run it with @playwright/test 1.51 or later:",
    `//   BASE_URL=<the app's address> ${vars.map((v) => `${v.name}=…`).join(" ")}${vars.length ? " " : ""}npx playwright test ${specFileName(flow.name)}`,
  ];
  if (vars.length) {
    head.push("//", "// Values it reads from its environment, never written here:");
    for (const v of vars) head.push(`//   ${v.name}: ${v.why}.`);
  }
  const indent = (lines: string[]) => lines.map((l) => `  ${l}`);
  return [
    ...head,
    "",
    'import { expect, test } from "@playwright/test";',
    "",
    `const BASE_URL = process.env.BASE_URL ?? ${lit(opts.baseUrl ?? "http://localhost:3000")};`,
    "",
    ...(opts.signIn
      ? [`// The sign-in roll takes first on this flow's service (${opts.signIn.from}).`, "test.beforeEach(async ({ page }) => {", ...indent(signInLines), "});", ""]
      : []),
    `test(${lit(flow.name)}, async ({ page }) => {`,
    ...indent(body),
    "});",
    "",
  ].join("\n");
}
