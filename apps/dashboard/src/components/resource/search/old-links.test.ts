import { expect, it } from "vitest";
import { aloneNow, homeOf, hrefNow, named } from "./old-links";

const clusters = [
  { id: "sc_1", name: "catalog", parent_id: null, flavor: "elasticsearch" },
  { id: "sc_2", name: "try-it", parent_id: "sc_1", flavor: "elasticsearch" },
  { id: "sc_9", name: "alone", parent_id: null, flavor: "elasticsearch" },
];
const projects = [{ id: "prj_shop", resources: [{ kind: "service", ref: "sc_1" }, { kind: "search", ref: "sc_1" }] }];

it("leads an old link to the same thing on the project's page, a branch to its cluster's card", () => {
  const home = homeOf("sc_1", clusters, projects)!;
  expect(hrefNow("", home)).toBe("/dashboard/projects/prj_shop?card=search:sc_1");
  expect(hrefNow("#snapshots", home)).toBe("/dashboard/projects/prj_shop?card=search:sc_1&place=tools&item=snapshots");
  expect(hrefNow("#indices", homeOf("sc_2", clusters, projects)!)).toBe("/dashboard/projects/prj_shop?card=search:sc_1&branch=try-it&place=indexes");
  expect(hrefNow("#discover?view=logs-*", home)).toBe("/dashboard/projects/prj_shop?card=search:sc_1&place=discover#discover?view=logs-*");
  expect(homeOf("sc_9", clusters, projects)).toBe(undefined);
  expect(aloneNow("#alerts", named("alone", clusters)!.id)).toBe("/dashboard/open/search/sc_9?place=tools&item=watches");
});
