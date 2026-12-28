import { beforeEach, describe, expect, it } from "vitest";
import { isSheet, sheetMove } from "./public-sheet";

describe("a public page over the dashboard", () => {
  beforeEach(() => {
    document.body.innerHTML = "<div data-shell></div>";
    window.matchMedia = ((q: string) => ({ matches: false, media: q })) as unknown as typeof window.matchMedia;
  });

  it("is an owner's, a repository's or a package's, never one of the app's own", () => {
    expect(["/maya", "/acme/shop/blob/main/a.ts", "/packages/acme/api"].map(isSheet)).toEqual([true, true, true]);
    expect(["/", "/dashboard", "/dashboard/inbox", "/signin", "/explore"].map(isSheet)).toEqual([false, false, false, false, false]);
  });

  it("slides up from the dashboard, down back to it, and stays put from one public page to another", () => {
    expect(sheetMove("/dashboard/inbox", "/maya")).toEqual(["sheet-up"]);
    expect(sheetMove("/maya", "/dashboard")).toEqual(["sheet-down"]);
    expect(sheetMove("/maya", "/acme/shop")).toBe(false);
    expect(sheetMove("/dashboard", "/dashboard/inbox")).toBe(false);
  });
});
