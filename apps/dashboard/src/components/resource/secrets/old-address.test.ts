import { expect, test } from "vitest";
import { cardHref } from "../address";
import { fromOld } from "./old-address";

// The CLI prints these, and they stand in mails and chats that were sent before.
test("the old page's addresses lead to the same thing here", () => {
  const to = (old: string) => cardHref("prj_1", "secrets", fromOld(Object.fromEntries(new URLSearchParams(old))));
  const at = "/dashboard/projects/prj_1?card=secrets";
  expect(to("")).toBe(at);
  expect(to("view=health")).toBe(at);
  expect(to("view=audit")).toBe(`${at}&place=activity`);
  expect(to("env=production&tab=requests")).toBe(`${at}&place=approvals&env=production`);
  expect(to("env=production&tab=requests&request=req_1")).toBe(`${at}&place=approvals&env=production&ask=production:req_1`);
  expect(to("env=production&tab=requests&reveal=rr_1")).toBe(`${at}&place=approvals&env=production&ask=production:rr_1`);
  expect(to("env=production&tab=activity")).toBe(`${at}&place=activity&env=production`);
  expect(to("tab=credentials")).toBe(`${at}&place=keys`);
  expect(to("view=events")).toBe(`${at}&place=activity`);
  expect(to("env=production&tab=requests&path=/payments&keys=STRIPE_KEY")).toBe(`${at}&env=production&item=/payments/STRIPE_KEY`);
  // One yes for all that was refused: a deploy that reads two needs both.
  expect(to("env=production&tab=requests&path=/payments&keys=STRIPE_KEY,OTHER")).toBe(`${at}&place=approvals&env=production&see=production:/payments:STRIPE_KEY%2COTHER`);
  expect(to("env=production&tab=requests&path=/payments")).toBe(`${at}&place=approvals&env=production&see=production:/payments`);
  expect(to("env=staging&path=/payments&key=STRIPE_KEY")).toBe(`${at}&env=staging&item=/payments/STRIPE_KEY`);
  expect(to("view=compare&from=staging&to=production&keys=A,B")).toBe(`${at}&place=compare&from=staging&into=production&only=/A%2C/B`);
});
