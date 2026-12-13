import { describe, expect, it } from "vitest";
import { flowSpec } from "./flow-playwright";
import { importBody, importSpec } from "./flow-playwright-import";
import type { FlowStep } from "./previews-api";

const EMAIL = 'input[name="email"]';

describe("importSpec", () => {
  /** A flow exported as a Playwright test and imported back is the same flow: its page, every
   * kind of step in order, and its typed step without the value the export never wrote. */
  it("reads back what the export wrote", () => {
    const steps: FlowStep[] = [
      { click: "#add" },
      { type: [EMAIL, "ada@example.com"] },
      { press: [EMAIL, "Enter"] },
      { text: "Added to cart" },
      { present: '[data-testid="cart"]' },
      "shot",
      { scroll: 600 },
      { wait: 500 },
      { absent: "div > span:nth-of-type(2)" },
      { path: "/orders" },
      "shot",
    ];
    const signIn = { from: "github.logins.web", page: "/login", steps: [{ type: ["#email", "$ADMIN_EMAIL"] }, { click: "#go" }] as never };
    const spec = flowSpec({ name: "checkout", page: "/checkout", steps, service: "web" }, { baseUrl: "https://web-pv-1.previews.roll.sh", signIn });
    const [flow, ...more] = importSpec(spec);
    expect(more).toEqual([]);
    expect(flow.name).toBe("checkout");
    expect(flow.page).toBe("/checkout");
    expect(flow.steps).toEqual(steps.map((s) => (typeof s === "object" && "type" in s ? { type: [s.type[0], null] } : s)));
    expect(flow.given).toEqual([{ step: 2, selector: EMAIL, variable: "CHECKOUT_EMAIL", value: null, fallback: null }]);
    expect(flow.said).toEqual([]);
    // The export's sign-in is roll's to take, not the flow's.
    expect(flow.skipped.map((s) => s.source)).toEqual(["test.beforeEach(…)"]);
  });

  /** What roll can't replay is listed, line by line, never guessed into a step: a selector outside
   * the recorder's grammar, an action flows don't have, a second page, a value that isn't a string
   * or process.env. */
  it("lists what it can't import", () => {
    const spec = `
import { test, expect } from "@playwright/test";
test("Pay with a card", async ({ page }) => {
  await page.goto("https://shop.example/pay?plan=pro");
  await page.getByRole("button", { name: "Pay" }).click();
  await page.locator(".btn-primary").click();
  await page.locator("#plan").selectOption("pro");
  await page.getByTestId("card-no").fill(CARD);
  await page.getByTestId("card-no")
    .fill("4242 4242 4242 4242");
  await page.keyboard.press("Enter");
  await page.waitForTimeout(9000);
  await page.goto("/elsewhere");
  await expect(page).toHaveURL(/thanks/);
  await expect(page.getByText("Thank you")).toBeVisible();
});`;
    const [flow] = importSpec(spec);
    expect(flow.name).toBe("pay-with-a-card");
    expect(flow.page).toBe("/pay");
    expect(flow.steps).toEqual([{ type: ['[data-testid="card-no"]', null] }, { press: ['[data-testid="card-no"]', "Enter"] }, { text: "Thank you" }, "shot"]);
    expect(flow.given).toEqual([{ step: 1, selector: '[data-testid="card-no"]', variable: null, value: "4242 4242 4242 4242", fallback: null }]);
    expect(flow.skipped.map((s) => [s.line, s.why.split(":")[0]])).toEqual([
      [5, "roll doesn't replay this"],
      [6, 'its selector ".btn-primary" isn\'t a selector roll replays'],
      [7, "a flow has no step that chooses an option"],
      [8, "its value isn't a string or process.env.X"],
      [12, "a wait is 5 s at most"],
      [13, "a flow starts on one page and goes on by its steps"],
      [14, "roll checks one page path (a string), not a pattern"],
    ]);
    expect(flow.said.some((s) => s.includes("?plan=pro"))).toBe(true);
    expect(flow.said.some((s) => s.includes("checkpoint"))).toBe(true);
  });

  /** A value the test reads from its environment becomes a given value: `$X`, the preview's
   * variable, unless the person types one (its fallback in the test offered); one they empty is
   * given later, in the flow's editor. */
  it("turns process.env into given values", () => {
    const spec = `test("sign up", async ({ page }) => {
  await page.goto(\`\${BASE_URL}/signup\`);
  await page.fill("#email", process.env.SIGNUP_EMAIL!);
  await page.locator('input[name="name"]').fill(process.env["SIGNUP_NAME"] || "Ada");
  await page.locator("#code").first().fill(process.env.PROMO ?? "");
  await expect(page).toHaveScreenshot();
});`;
    const [flow] = importSpec(spec);
    expect(flow.page).toBe("/signup");
    expect(flow.given.map((g) => [g.step, g.variable, g.fallback])).toEqual([[1, "SIGNUP_EMAIL", null], [2, "SIGNUP_NAME", "Ada"], [3, "PROMO", null]]);
    const body = importBody(flow, "sign-up", { repo: "shop", service: "web" }, "signup.spec.ts", { 2: "Ada Lovelace", 3: "" });
    expect(body).toEqual({
      name: "sign-up",
      repo: "shop",
      service: "web",
      page: "/signup",
      steps: [{ type: ["#email", null] }, { type: ['input[name="name"]', null] }, { type: ["#code", null] }, "shot"],
      given: { "1": "$SIGNUP_EMAIL", "2": "Ada Lovelace" },
      spec: "signup.spec.ts",
    });
  });
});
