import { describe, expect, it } from "vitest";
import { mentionAt, mentionParts, pickMention, suggest } from "./preview-mentions";
import type { Member } from "./workspace-api";

describe("@mentions in a preview's notes", () => {
  const member = (handle: string, role: Member["role"], environments: string[] | null = null, inactive = false): Member => ({ project: "prj_a", user: `usr_${handle}`, handle, role, environments, added_by: "usr_o", added_at: 0, inactive });

  it("suggests the members who can open previews as `@` is typed, and writes the pick in", () => {
    const members = [member("ada", "owner"), member("adam", "viewer"), member("bada", "developer"), member("adele", "developer", ["staging"]), member("adrian", "admin", null, true), member("al", "developer", ["preview"])];
    const text = "Looks off, @ad what do you think?";
    const at = mentionAt(text, "Looks off, @ad".length)!;
    expect(at).toEqual({ start: 11, query: "ad" });
    expect(suggest(members, at.query).map((m) => m.handle), "starts-with first; never a viewer, an inactive account or a developer without preview").toEqual(["ada", "bada"]);
    expect(suggest(members, "").map((m) => m.handle), "a developer who names preview").toContain("al");
    expect(mentionAt("mail ada@example.com", 12), "an address is no mention").toBeUndefined();
    expect(pickMention(text, at.start, at.start + 3, "bada")).toEqual({ text: "Looks off, @bada what do you think?", caret: 17 });
  });

  it("shows only members' handles as mentions, and the rest as the text it is", () => {
    const parts = mentionParts("@Ada and @nobody, see ada@example.com and @ada-.", new Set(["ada"]));
    expect(parts).toEqual([
      { text: "@Ada", mention: true },
      { text: " and @nobody, see ada@example.com and ", mention: false },
      { text: "@ada", mention: true },
      { text: "-.", mention: false },
    ]);
    expect(mentionParts("<b>@ada</b>", new Set(["ada"])).map((p) => p.text).join(""), "markup stays text").toBe("<b>@ada</b>");
  });
});
