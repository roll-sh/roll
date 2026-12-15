import { expect, it } from "vitest";
import { newestVersionFirst } from "./versions";

it("orders tags newest version first, a release after its pre-releases, names after versions", () => {
  const tags = ["v1.0.0-rc1", "v1.0.0", "nightly", "v1.10.0", "v1.9.2", "1.2.0", "v1.0.0-rc10", "v1.0.0+build5", "v1.0.0-beta.2"];
  expect([...tags].sort(newestVersionFirst)).toEqual(["v1.10.0", "v1.9.2", "1.2.0", "v1.0.0", "v1.0.0+build5", "v1.0.0-rc10", "v1.0.0-rc1", "v1.0.0-beta.2", "nightly"]);
});
