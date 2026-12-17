import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { EditorPaint } from "./editor-paint";

describe("EditorPaint", () => {
  it("draws the text as it is now, colouring only the lines its tokens are of", () => {
    const tokens = [[{ t: "const", c: "sh-keyword" }, { t: " a = 1;" }], [{ t: "old line" }]];
    const { container } = render(<EditorPaint text={"const a = 1;\nnew line typed"} tokens={tokens} />);
    expect(container.textContent).toBe("const a = 1;\nnew line typed\n");
    expect(container.querySelector(".sh-keyword")?.textContent).toBe("const");
    // The second line's tokens are of what it was: drawn plain, as it is.
    expect(container.querySelectorAll("pre > span")[1].querySelector("span")).toBeNull();
  });
});
