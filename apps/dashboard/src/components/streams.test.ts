import { expect, it } from "vitest";
import { missingStream } from "./streams";

/** A link to a stream that isn't there names it (the page shows another one and says so); a stream
 *  that is there, one picked on the page or a list still loading names nothing. */
it("names a linked stream that isn't there", () => {
  const list = [{ id: "st_a" }, { id: "st_b" }];
  expect(missingStream(list, "st_gone", "st_gone")).toBe("st_gone");
  expect(missingStream(list, "st_b", "st_b")).toBeNull();
  expect(missingStream(list, "st_gone", "st_a")).toBeNull();
  expect(missingStream(null, "st_gone", "st_gone")).toBeNull();
  expect(missingStream(list, undefined, null)).toBeNull();
});
