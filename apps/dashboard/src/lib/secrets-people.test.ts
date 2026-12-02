import { describe, expect, it } from "vitest";
import { actorLabel, directory } from "./secrets-people";

describe("naming actors", () => {
  it("names people and tokens, keeps the id in the title, and leaves unknown ids as they are", () => {
    const dir = directory([{ user: "usr_bob", handle: "bob", email: "bob@example.test" }, { user: "usr_al", handle: "al" }], [{ id: "usr_al", name: "Alice", email: "alice@example.test" }], [{ id: "tok_ci", name: "ci" }], { id: "usr_al", handle: "al" });
    expect(actorLabel("usr_al", dir, "usr_al")).toEqual({ text: "Alice (you)", title: "alice@example.test · usr_al" });
    expect(actorLabel("usr_bob", dir)).toEqual({ text: "bob", title: "bob@example.test · usr_bob" });
    expect(actorLabel("token:tok_ci", dir)).toEqual({ text: "token ci", title: "token:tok_ci" });
    expect(actorLabel("usr_gone", dir).text).toBe("usr_gone");
    expect(actorLabel("operator", null).text).toBe("operator");
  });
});
