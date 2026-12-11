import { describe, expect, it } from "vitest";
import { safeReturn } from "./return-to";

describe("safeReturn", () => {
  it("keeps a path on this site and sends anything else to the dashboard", () => {
    expect(safeReturn("/dashboard/access?tab=tokens#new")).toBe("/dashboard/access?tab=tokens#new");
    for (const away of [undefined, "", "dashboard", "https://evil.example/", "//evil.example/x", "/\\evil.example", "/\t/evil.example", "/\n/evil.example"]) {
      expect(safeReturn(away)).toBe("/dashboard");
    }
  });
});
