import { render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { FileData } from "@/lib/repo-read";
import { FileView } from "./file-view";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));

afterEach(() => {
  window.location.hash = "";
});

const file = (text: string): FileData => ({
  changeset: "cs_1",
  last: null,
  now: 1_700_000_000,
  size: text.length,
  view: { kind: "code", info: { lines: text.split("\n").length - 1, lang: null, label: null, highlighted: false }, text, tokens: null, outline: [] },
});

/** Lines selected in one file stay with it: the next file opened (the page kept, its path new)
 *  starts with none, as its own address says. */
it("doesn't carry a line selection to the next file", () => {
  window.location.hash = "#L2-L3";
  const { rerender } = render(<FileView repo="acme/web" rev="main" path="a.ts" data={file("a1\na2\na3\na4\n")} />);
  expect(document.querySelectorAll("tr[data-selected]")).toHaveLength(2);
  window.location.hash = "";
  rerender(<FileView repo="acme/web" rev="main" path="b.ts" data={file("b1\nb2\nb3\nb4\n")} />);
  expect(document.querySelectorAll("tr[data-selected]")).toHaveLength(0);
});
