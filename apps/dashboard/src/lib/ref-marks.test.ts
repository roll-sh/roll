import { expect, it } from "vitest";
import { refMarks } from "./repo-read";

it("marks a page's changesets with the branches and tags at them, branches first", () => {
  const marks = refMarks(
    [{ id: "cs_a" }, { id: "cs_b" }],
    [
      { name: "refs/tags/v1", changeset: "cs_a" },
      { name: "main", changeset: "cs_a" },
      { name: "feature/x", changeset: "cs_b" },
      { name: "refs/notes/commits", changeset: "cs_b" },
      { name: "elsewhere", changeset: "cs_z" },
    ],
  );
  expect(marks).toEqual({
    cs_a: [{ name: "main", tag: false }, { name: "v1", tag: true }],
    cs_b: [{ name: "feature/x", tag: false }],
  });
});
