import { expect, it } from "vitest";
import { ApiError, type CodeApi } from "./code-api";
import { runSearch } from "./repo-read";

it("a search whose index is still being built, or that found no place, is an answer for the page, any other failure isn't", async () => {
  const search = (status: number, body: unknown) => runSearch({ search: () => Promise.reject(new ApiError("no", status, body)) } as unknown as CodeApi, "acme/web", { q: "x", regex: false, case: false, path: "", rev: "" });
  expect(await search(503, { error: "no", indexing: true })).toEqual({ indexing: true });
  expect(await search(429, { error: "no", code: "busy" })).toEqual({ busy: "no" });
  await expect(search(503, { error: "no" })).rejects.toThrow("no");
  await expect(search(500, { error: "no" })).rejects.toThrow("no");
});
