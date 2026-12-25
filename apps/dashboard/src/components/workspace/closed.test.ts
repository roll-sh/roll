import { expect, it, vi } from "vitest";
import { meanwhile } from "./closed";

vi.mock("../resource/page", () => ({ opensPage: (kind: string) => kind === "bucket" }));

it("an address of a page that isn't open yet leads to today's, on the same part", () => {
  const to = (asked: Record<string, string>, href?: string) => meanwhile("prj_1", asked, href);
  expect(to({ card: "secrets" })).toBe("/dashboard/projects/prj_1/secrets");
  expect(to({ card: "secrets", place: "approvals", ask: "production:req_1" })).toBe("/dashboard/projects/prj_1/secrets?env=production&tab=requests&request=req_1");
  expect(to({ card: "secrets", place: "approvals", ask: "production:rvl_1" })).toBe("/dashboard/projects/prj_1/secrets?env=production&tab=requests");
  expect(to({ card: "secrets", place: "syncs", env: "production" })).toBe("/dashboard/projects/prj_1/secrets?view=syncs");
  expect(to({ card: "secrets", place: "activity", env: "production" })).toBe("/dashboard/projects/prj_1/secrets?env=production&tab=activity");
  expect(to({ card: "secrets", place: "compare", from: "staging", into: "production" })).toBe("/dashboard/projects/prj_1/secrets?view=compare&from=staging&to=production");
  expect(to({ card: "secrets", item: "/payments/STRIPE_KEY", env: "staging" })).toBe("/dashboard/projects/prj_1/secrets?env=staging&path=/payments&key=STRIPE_KEY");
  expect(to({ card: "secrets", folder: "payments", add: "one", env: "staging" })).toBe("/dashboard/projects/prj_1/secrets?env=staging&path=/payments&add=secret");
  expect(to({ card: "secrets", item: "/STRIPE_KEY" })).toBe("/dashboard/projects/prj_1/secrets?key=STRIPE_KEY");
  expect(to({ card: "service:svc_a", place: "variables", env: "staging" })).toBe("/dashboard/apps/svc_a?env=staging&tab=variables");
  expect(to({ card: "service:svc_a", place: "deployments", item: "dpl_1" })).toBe("/dashboard/apps/svc_a");
  expect(to({ card: "search:sc_1", place: "discover" }, "/dashboard/search/sc_1")).toBe("/dashboard/search/sc_1");
  // The panel beside the canvas shows it, or its page does.
  expect(to({ card: "service:svc_a" })).toBeUndefined();
  expect(to({ card: "bucket:shop-assets", place: "settings" })).toBeUndefined();
  expect(to({ place: "settings" })).toBeUndefined();
});
