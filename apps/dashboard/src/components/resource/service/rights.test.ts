import { describe, expect, it } from "vitest";
import { givesAway } from "./rights";

describe("giving a service to somebody else", () => {
  const maya = { id: "usr_maya" };
  const acme = (role: "owner" | "admin" | "member") => [{ id: "org_acme", role }];
  it("takes whoever owns the project, not whoever manages it", () => {
    expect(givesAway("org_acme", maya, acme("admin"))).toBe(true);
    expect(givesAway("org_acme", maya, acme("member"))).toBe(false);
    expect(givesAway("usr_maya", maya, [])).toBe(true);
    expect(givesAway("usr_lee", maya, acme("owner"))).toBe(false);
    expect(givesAway("", maya, [])).toBe(false);
    expect(givesAway(undefined, { ...maya, admin: true }, [])).toBe(true);
  });
  it("isn't offered until it's known", () => {
    expect(givesAway("org_acme", maya, [])).toBe(false);
    expect(givesAway("usr_maya", undefined, [])).toBe(false);
  });
});
