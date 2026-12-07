import { expect, it } from "vitest";
import { apiPath } from "./api-path";

/** An id from an address can't walk the API path to another route (`?of=..`). */
it("refuses a dot segment in an API path, in any spelling", () => {
  for (const id of ["..", ".", "%2e%2e", ".%2E", "%2E"]) expect(() => apiPath(`/v1/previews/${id}/sessions`)).toThrow();
  expect(apiPath("/v1/previews/pv_1/sessions?q=../x")).toBe("/v1/previews/pv_1/sessions?q=../x");
  expect(apiPath("/v1/storage/buckets/a.b/objects/..a")).toBe("/v1/storage/buckets/a.b/objects/..a");
});
