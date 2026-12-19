import { describe, expect, it } from "vitest";
import { initialProject } from "./project-select";

describe("initialProject", () => {
  it("starts in the current project, else the only one, else asks", () => {
    const two = [{ id: "prj_a" }, { id: "prj_b" }];
    expect(initialProject(two, "prj_b")).toBe("prj_b");
    expect(initialProject(two, "prj_gone")).toBe("");
    expect(initialProject([{ id: "prj_a" }])).toBe("prj_a");
    expect(initialProject([])).toBe("");
  });
});
