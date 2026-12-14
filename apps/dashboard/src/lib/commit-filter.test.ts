import { describe, expect, it } from "vitest";
import { commitsUrl, filterQuery, readFilter } from "./commit-filter";

describe("the commits page's filters", () => {
  it("read from the address, go to the API as whole days, and stay in the page's links", () => {
    const f = readFilter({ author: " ada ", q: "", since: "2026-12-01", until: "2026-12-01", junk: 1, path: "x" });
    expect(f).toEqual({ author: "ada", since: "2026-12-01", until: "2026-12-01" });
    expect(readFilter({ since: "yesterday", until: "2026-13-45" })).toEqual({});
    const at = Date.UTC(2026, 11, 1) / 1000;
    expect(filterQuery(f)).toEqual({ author: "ada", q: undefined, since: at, until: at + 86_400 });
    expect(commitsUrl("acme/web", "main", { ...f, path: "src/a b.ts", cursor: "cs_1" })).toBe(
      "/acme/web/commits/main?path=src%2Fa+b.ts&author=ada&since=2026-12-01&until=2026-12-01&cursor=cs_1",
    );
    // Past a followed rename: the older name the next page goes on with.
    expect(commitsUrl("acme/web", "main", { path: "new.rs", cursor: "cs_2", at: "old.rs" })).toBe("/acme/web/commits/main?path=new.rs&cursor=cs_2&at=old.rs");
  });
});
