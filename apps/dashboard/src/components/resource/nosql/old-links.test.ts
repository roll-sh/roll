import { expect, it } from "vitest";
import { hrefNow } from "./old-links";

it("leads an old link to the same thing on the page there is now, and one that's gone to the overview", () => {
  expect(hrefNow("#schema", "db_1")).toBe("/dashboard/open/nosql/db_1?place=tables");
  expect(["", "#usage"].map((hash) => hrefNow(hash, "db_1"))).toEqual(["/dashboard/open/nosql/db_1", "/dashboard/open/nosql/db_1"]);
});
