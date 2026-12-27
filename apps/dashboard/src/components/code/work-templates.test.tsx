import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { api, resetApi } from "@/test/api";
import { repo } from "@/test/fixtures";
import { WorkTab } from "./work";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));

const FILES: Record<string, string> = {
  ".github/ISSUE_TEMPLATE/bug.md": "---\nname: Bug report\nabout: Something isn't working\ntitle: '[Bug]: '\nlabels: bug\n---\n### Steps\n",
  ".github/ISSUE_TEMPLATE/idea.md": "---\nname: Idea\n---\n",
};

beforeEach(() => {
  resetApi();
  api.work.mockResolvedValue([]);
  api.createWork.mockResolvedValue({} as never);
  api.tree.mockImplementation(async (_r, rev, path = "") => {
    const prefix = path ? `${path}/` : "";
    const names = [...new Set(Object.keys(FILES).filter((f) => f.startsWith(prefix)).map((f) => f.slice(prefix.length).split("/")[0]))];
    if (!names.length) throw new Error("404");
    return {
      rev,
      changeset: "cs",
      path,
      entries: names.map((n) => ({ name: n, path: prefix + n, kind: (prefix + n) in FILES ? "file" : "dir", mode: "100644", size: 10, last_change: null })),
    } as never;
  });
  api.blob.mockImplementation(async (_r, _rev, path) => (path in FILES ? { bytes: new TextEncoder().encode(FILES[path]), changeset: "cs" } : null));
});

/** A repo with several issue templates offers them first (GitHub's chooser); the one picked fills the
 *  title, description and labels, and the issue is made with what the person typed on top. */
it("starts a new issue from the template picked", async () => {
  render(<WorkTab repo={repo({ full_name: "ana/shop", default_branch: "main" })} tick={0} busy={null} run={async (_k, fn) => fn()} />);
  await screen.findByText("Nothing to do yet");
  fireEvent.click(screen.getByRole("button", { name: /New issue/ }));

  fireEvent.click(await screen.findByRole("button", { name: /Bug report/ }));
  const title = screen.getByPlaceholderText("What needs doing?") as HTMLInputElement;
  expect(title.value).toBe("[Bug]: ");
  expect((screen.getByLabelText("Description") as HTMLTextAreaElement).value).toBe("### Steps\n");
  expect(screen.getByRole("button", { name: "Choose another" })).toBeTruthy();

  fireEvent.change(title, { target: { value: "[Bug]: checkout fails" } });
  expect(screen.queryByRole("button", { name: "Choose another" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Create issue" }));
  expect(api.createWork).toHaveBeenCalledWith("ana/shop", { title: "[Bug]: checkout fails", body: "### Steps\n", labels: ["bug"], priority: 2 });
});
