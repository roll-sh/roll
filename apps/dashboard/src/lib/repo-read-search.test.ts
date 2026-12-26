import { expect, it } from "vitest";
import { ApiError, type CodeApi } from "./code-api";
import { runSearch } from "./repo-read";

it("a search whose index is still being built is an answer for the page, any other failure isn't", async () => {
  const search = (status: number, body: unknown) => runSearch({ search: () => Promise.reject(new ApiError("no", status, body)) } as unknown as CodeApi, "acme/web", { q: "x", regex: false, case: false, path: "", rev: "" });
  expect(await search(503, { error: "no", indexing: true })).toEqual({ indexing: true });
  await expect(search(503, { error: "no" })).rejects.toThrow("no");
});
