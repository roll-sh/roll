import { expect, it } from "vitest";
import { budgetProblem } from "./bot-settings";

/** A bot's budget saves only what reads as typed: a mistyped amount never drops the cap ("12.5.3"
 *  had saved as no limit), and a minute count out of range says so (500 had saved as 240). */
it("refuses a budget it can't read instead of dropping the cap or clamping it", () => {
  expect(budgetProblem("50", "", "60", "30", false)).toBeNull();
  expect(budgetProblem("", "2.50", "240", "200", true)).toBeNull();
  expect(budgetProblem("12.5.3", "", "60", "30", false)).toMatch(/A month is dollars/);
  expect(budgetProblem("", ".", "60", "30", false)).toMatch(/A session is dollars/);
  expect(budgetProblem("", "", "500", "30", false)).toMatch(/1 to 240/);
  expect(budgetProblem("", "", "0", "30", false)).toMatch(/1 to 240/);
  expect(budgetProblem("", "", "60", "300", true)).toMatch(/1 to 200/);
  // Not a manager: its goal size isn't asked.
  expect(budgetProblem("", "", "60", "300", false)).toBeNull();
});
