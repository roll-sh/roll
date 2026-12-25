import { describe, expect, it } from "vitest";
import type { Cell, Environment, PromoteRow } from "@/lib/secrets-api";
import { across, starts, two } from "./compare";
import type { Secret } from "./data";

const cell = (fp: string, more: object = {}) => ({ fp, version: 1, source: "own", ...more }) as unknown as Cell;
const secret = (key: string, staging: Cell | null | undefined, production: Cell | null | undefined): Secret => ({ id: `/${key}`, key, path: "/", cells: { staging, production }, required: false });
const row = (key: string, more: object = {}) => ({ key, what: ["added"], source_stamp: "s", ...more }) as unknown as PromoteRow;

describe("comparing two environments", () => {
  const plan = new Map([["/NEW", row("NEW")], ["/LINKED", row("LINKED", { per_environment: "linked to a resource of staging's" })], ["/URL", row("URL", { what: ["changed"] })], ["/HIDDEN", row("HIDDEN", { what: ["changed"] })]]);
  const all = across([secret("NEW", cell("a"), null), secret("LINKED", cell("l"), null), secret("URL", cell("a"), cell("b")), secret("SAME", cell("a"), cell("a")), secret("OLD", null, cell("x")), secret("HIDDEN", cell("a"), cell("")), secret("CLOSED", cell("a"), undefined), secret("NEITHER", null, null)], "staging", "production", plan);
  const of = (key: string) => all.find((p) => p.s.key === key)!;

  it("says how each stands, and never that a value nobody may see differs", () => {
    expect(all.map((p) => [p.s.key, p.how])).toEqual([["CLOSED", "unseen"], ["HIDDEN", "unseen"], ["LINKED", "missing"], ["NEW", "missing"], ["OLD", "only"], ["SAME", "same"], ["URL", "differs"]]);
  });
  it("takes one source with a login for each as the same, and never offers to copy it", () => {
    const link = { kind: "postgres", ref: "prj_x", mode: "managed" };
    const [p] = across([secret("DATABASE_URL", cell("a", { link }), cell("b", { link }))], "staging", "production", new Map([["/DATABASE_URL", row("DATABASE_URL", { what: ["changed"] })]]));
    expect([p.how, p.row]).toEqual(["same", undefined]);
  });
  it("starts with what's missing, never with what it would replace or what's meant to differ", () => {
    expect(all.filter((p) => starts(p, false)).map((p) => p.s.key)).toEqual(["NEW"]);
    expect(starts(of("URL"), true)).toBe(true);
    expect(starts(of("OLD"), true)).toBe(false);
  });
  it("compares into the protected one unless it's told which", () => {
    const env = (slug: string, isProtected = false) => ({ slug, protected: isProtected }) as Environment;
    const envs = [env("development"), env("staging"), env("production", true)];
    const slugs = (from?: string, to?: string) => two(envs, from, to)?.map((e) => e.slug);
    expect(slugs()).toEqual(["staging", "production"]);
    expect(slugs("production")).toEqual(["production", "development"]);
    expect(slugs("staging", "staging")).toEqual(["development", "staging"]);
    expect(two(envs.slice(0, 1))).toBeUndefined();
  });
});
