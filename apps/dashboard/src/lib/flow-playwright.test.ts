import { describe, expect, it } from "vitest";
import { flowSpec, type FlowToExport } from "./flow-playwright";
import type { FlowStep } from "./previews-api";

const EMAIL = 'input[name="email"]';
const checkout: FlowToExport = {
  name: "checkout",
  page: "/checkout",
  service: "web",
  steps: [{ click: "#add" }, { type: [EMAIL, "ada@example.com"] }, { press: [EMAIL, "Enter"] }, "shot", { scroll: 600 }, { wait: 500 }, "shot"],
};
const base = { baseUrl: "https://web-pv-1.previews.roll.sh", signIn: null };
/** The lines of the spec's test body, without their step comments. */
const body = (spec: string) =>
  spec
    .slice(spec.indexOf("test(\"checkout\""))
    .split("\n")
    .slice(1, -2)
    .map((l) => l.trim().replace(/ \/\/ step \d+.*$/, ""));

describe("flowSpec", () => {
  /** A person runs the file and gets the flow's steps in roll's order, from BASE_URL, each
   * checkpoint a screenshot named after the flow. */
  it("replays the steps in order, checkpoints as screenshots", () => {
    const spec = flowSpec(checkout, base);
    expect(spec).toContain('const BASE_URL = process.env.BASE_URL ?? "https://web-pv-1.previews.roll.sh";');
    expect(spec).toContain('import { expect, test } from "@playwright/test";');
    expect(body(spec)).toEqual([
      'await page.goto(new URL("/checkout", BASE_URL).href);',
      'await page.locator("#add").first().click();',
      `await page.locator("input[name=\\"email\\"]").first().fill(process.env.CHECKOUT_EMAIL ?? "");`,
      `await page.locator("input[name=\\"email\\"]").first().press("Enter");`,
      'await expect(page).toHaveScreenshot("checkout-1.png");',
      "await page.evaluate((y) => window.scrollTo(0, y), 600);",
      "await page.waitForTimeout(500);",
      'await expect(page).toHaveScreenshot("checkout-2.png");',
    ]);
  });

  /** The checks a team added in the editor hold in the exported test as they do in roll. */
  it("turns assertions into expect calls", () => {
    const steps: FlowStep[] = [{ click: "#pay" }, { text: "Order placed" }, { present: "#receipt" }, { absent: '[data-testid="error"]' }, { path: "/orders" }, "shot"];
    expect(body(flowSpec({ ...checkout, steps }, base)).slice(2, 6)).toEqual([
      'await expect(page.locator("body")).toContainText("Order placed", { useInnerText: true });',
      'await expect(page.locator("#receipt").filter({ visible: true }).first()).toBeVisible();',
      `await expect(page.locator("[data-testid=\\"error\\"]").filter({ visible: true })).toHaveCount(0);`,
      'await expect.poll(() => new URL(page.url()).pathname).toBe("/orders");',
    ]);
  });

  /** A given value is sealed in roll: the file names the variable it reads and never holds the
   * value, even for an editor who read it. */
  it("never writes a given value, only process.env", () => {
    const spec = flowSpec(checkout, base);
    expect(spec).not.toContain("ada@example.com");
    expect(spec).toContain("fill(process.env.CHECKOUT_EMAIL");
    expect(spec).toMatch(/\/\/ {3}CHECKOUT_EMAIL: typed into "input\[name=\\"email\\"\]" at step 2: the value given in roll's flow editor/);
    // As the project's list gives it (only said to be set), and not given yet: the same.
    for (const value of [{ set: true as const }, null]) expect(flowSpec({ ...checkout, steps: [{ type: [EMAIL, value] }, "shot"] }, base)).toContain("fill(process.env.CHECKOUT_EMAIL");
    // A typed step after the last checkpoint is named in a comment, never with its value.
    const after = flowSpec({ ...checkout, steps: ["shot", { type: ["#password", "hunter2-secret"] }] }, base);
    expect(after).not.toContain("hunter2-secret");
    expect(after).toMatch(/\/\/ step 2, .*#password.*after the last checkpoint/);
  });

  /** The service's sign-in runs before the test, its `$NAME` from the environment and its value
   * of its own as a variable too, never as written. */
  it("signs in first in a beforeEach", () => {
    const signIn = {
      from: "github.logins.web",
      page: "/login",
      steps: [{ type: ["#email", "$ADMIN_EMAIL"] }, { type: ["#password", "hunter2-secret"] }, { choose: ["#team", 2] }, { click: "#go" }, { press: "Enter" }] as const,
    };
    const spec = flowSpec(checkout, { ...base, signIn: { ...signIn, steps: [...signIn.steps] as never } });
    const each = spec.slice(spec.indexOf("test.beforeEach"), spec.indexOf('test("checkout"'));
    expect(each.split("\n").map((l) => l.trim())).toEqual([
      "test.beforeEach(async ({ page }) => {",
      'await page.goto(new URL("/login", BASE_URL).href);',
      'await page.locator("#email").first().fill(process.env.ADMIN_EMAIL ?? "");',
      'await page.locator("#password").first().fill(process.env.SIGN_IN_PASSWORD ?? "");',
      'await page.locator("#team").first().selectOption({ index: 1 });',
      'await page.locator("#go").first().click();',
      'await page.keyboard.press("Enter");',
      "});",
      "",
      "",
    ]);
    expect(spec).not.toContain("hunter2-secret");
    expect(spec).toContain("//   ADMIN_EMAIL: the preview's variable $ADMIN_EMAIL");
    expect(flowSpec(checkout, base)).not.toContain("beforeEach");
  });

  /** A step this export can't say in Playwright stays in the file as a comment, so it still runs. */
  it("leaves a step it can't express as a comment", () => {
    const steps = [{ click: "#menu" }, { hover: "#menu" }, "shot", { click: "#late" }] as unknown as FlowStep[];
    const spec = flowSpec({ ...checkout, steps }, base);
    expect(spec).toContain('// step 2, "{\\"hover\\":\\"#menu\\"}": no Playwright equivalent in this export, left out.');
    expect(spec).toContain("// step 4, ");
    expect(spec).not.toContain('locator("#late")');
    expect(spec).not.toMatch(/^[^/\n]*hover/m);
  });
});
