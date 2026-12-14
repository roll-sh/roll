import { describe, expect, it } from "vitest";
import { messageParts } from "./message-links";

describe("a changeset's message", () => {
  it("links web addresses and #N, and leaves the rest as text", () => {
    expect(messageParts("Fix the login (#12), see https://x.dev/a_(b). Thanks")).toEqual([
      { text: "Fix the login (" },
      { ref: 12 },
      { text: "), see " },
      { url: "https://x.dev/a_(b)" },
      { text: ". Thanks" },
    ]);
    expect(messageParts("C#1 a#2 &#3 x/#4 https://x.dev/#5")).toEqual([{ text: "C#1 a#2 &#3 x/#4 " }, { url: "https://x.dev/#5" }]);
    expect(messageParts("javascript:alert(1) https:// (https://y.dev)")).toEqual([{ text: "javascript:alert(1) https:// (" }, { url: "https://y.dev" }, { text: ")" }]);
    expect(messageParts("plain")).toEqual([{ text: "plain" }]);
  });
});
