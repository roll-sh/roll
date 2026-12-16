import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { fileDiff } from "@/test/fixtures";
import { DiffTree } from "./diff-tree";

describe("DiffTree", () => {
  it("folds folders, filters, says viewed and open threads, and goes to a file", async () => {
    const files = ["src/a.ts", "src/b.ts", "README.md"].map((path) => ({ ...fileDiff(), path }));
    const onJump = vi.fn();
    render(<DiffTree files={files} viewed={(f) => (f.path === "src/a.ts" ? "viewed" : null)} threads={{ "src/b.ts": 2 }} onJump={onJump} />);
    expect(screen.getByLabelText("Viewed")).toBeTruthy();
    expect(screen.getByLabelText("2 open threads")).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: /b\.ts/ }));
    expect(onJump).toHaveBeenCalledWith("src/b.ts");
    // A folder folds.
    await userEvent.click(screen.getByRole("button", { name: "src" }));
    expect(screen.queryByRole("button", { name: /a\.ts/ })).toBeNull();
    // The filter opens what it finds.
    await userEvent.type(screen.getByLabelText("Filter files"), "a.ts");
    expect(screen.getByRole("button", { name: /a\.ts/ })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /README/ })).toBeNull();
  });
});
