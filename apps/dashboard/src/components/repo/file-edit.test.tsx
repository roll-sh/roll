import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { expect, it, vi } from "vitest";

const navigate = vi.fn();
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<typeof import("@tanstack/react-router")>()), useNavigate: () => navigate, useBlocker: () => {} }));
vi.mock("@/components/link", () => ({ Link: ({ href, children }: { href: string; children: ReactNode }) => <a href={href}>{children}</a> }));
// The editor's colours load the highlighter on mount (`import()`), which would outlive a test and
// fail the run at teardown: these tests are about editing, so no colours.
vi.mock("./editor-paint", async (orig) => ({ ...(await orig<typeof import("./editor-paint")>()), useEditorTokens: () => null }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig<typeof import("@/lib/viewer")>()), useViewer: () => ({ status: "signed_in" }), canChange: () => true }));

const { codeApi } = await import("@/lib/code-api");
const { repo } = await import("@/test/fixtures");
const { FileEdit } = await import("./file-edit");

it("edits a file in the browser and lands it on its branch, keeping its mode and line endings", async () => {
  vi.spyOn(codeApi, "tree").mockResolvedValue({ rev: "main", changeset: "cs_base", path: "bin", entries: [{ name: "run.sh", path: "bin/run.sh", kind: "file", mode: "100755", size: 8, last_change: null }] });
  const blob = vi.spyOn(codeApi, "blob").mockResolvedValue({ bytes: new TextEncoder().encode("\ufeffecho a\r\n"), changeset: "cs_base" });
  vi.spyOn(codeApi, "refs").mockResolvedValue([{ name: "main", changeset: "cs_base", git: null }, { name: "refs/tags/main2", changeset: "cs_base", git: null }]);
  const land = vi.spyOn(codeApi, "land").mockResolvedValue({ status: "landed", changeset: "cs_new", git_commit: null, ref: "main", generation: 2 });
  render(<FileEdit repo={repo({ name: "web", full_name: "acme/web" })} rev="main" path="bin/run.sh" mode="edit" />);
  const box = await screen.findByRole("textbox", { name: "The text of run.sh" });
  // Read at the changeset its folder was listed at: the write's base.
  expect(blob).toHaveBeenCalledWith("acme/web", "cs_base", "bin/run.sh");
  await userEvent.type(box, "echo b{Enter}");
  const commit = screen.getByRole("button", { name: "Commit changes" });
  await waitFor(() => expect(commit).toBeEnabled());
  await userEvent.click(commit);
  expect(land).toHaveBeenCalledWith("acme/web", {
    base: "cs_base",
    message: "Update run.sh",
    files: { "bin/run.sh": { content: "\ufeffecho a\r\necho b\r\n", mode: "100755" } },
    ref: "main",
  }, expect.any(String));
  expect(navigate).toHaveBeenCalledWith({ href: "/acme/web/blob/main/bin/run.sh" });
});

it("renames a file in the editor: written at its new name and taken from the old in one commit", async () => {
  vi.spyOn(codeApi, "tree").mockResolvedValue({ rev: "main", changeset: "cs_base", path: "bin", entries: [{ name: "run.sh", path: "bin/run.sh", kind: "file", mode: "100755", size: 8, last_change: null }] });
  vi.spyOn(codeApi, "blob").mockResolvedValue({ bytes: new TextEncoder().encode("echo a\n"), changeset: "cs_base" });
  vi.spyOn(codeApi, "refs").mockResolvedValue([{ name: "main", changeset: "cs_base", git: null }]);
  const head = vi.spyOn(codeApi, "blobHead").mockResolvedValue(null);
  const land = vi.spyOn(codeApi, "land").mockResolvedValue({ status: "landed", changeset: "cs_new", git_commit: null, ref: "main", generation: 2 });
  render(<FileEdit repo={repo({ name: "web", full_name: "acme/web" })} rev="main" path="bin/run.sh" mode="edit" />);
  const name = await screen.findByRole("textbox", { name: "File name (a new one renames it)" });
  await userEvent.clear(name);
  await userEvent.type(name, "start.sh");
  await userEvent.click(screen.getByRole("button", { name: "Commit changes" }));
  // Never over a file that's there.
  expect(head).toHaveBeenCalledWith("acme/web", "cs_base", "bin/start.sh");
  expect(land).toHaveBeenCalledWith("acme/web", {
    base: "cs_base",
    message: "Rename run.sh to start.sh",
    files: { "bin/start.sh": { content: "echo a\n", mode: "100755" }, "bin/run.sh": { delete: true } },
    ref: "main",
  }, expect.any(String));
  expect(navigate).toHaveBeenCalledWith({ href: "/acme/web/blob/main/bin/start.sh" });
});

it("deletes a file, and uploads files to a folder keeping a replaced file's mode", async () => {
  vi.spyOn(codeApi, "refs").mockResolvedValue([{ name: "main", changeset: "cs_base", git: null }]);
  const land = vi.spyOn(codeApi, "land").mockResolvedValue({ status: "landed", changeset: "cs_new", git_commit: null, ref: "main", generation: 2 });
  vi.spyOn(codeApi, "tree").mockResolvedValue({ rev: "main", changeset: "cs_base", path: "bin", entries: [{ name: "run.sh", path: "bin/run.sh", kind: "file", mode: "100755", size: 8, last_change: null }] });
  const { unmount } = render(<FileEdit repo={repo({ name: "web", full_name: "acme/web" })} rev="main" path="bin/run.sh" mode="delete" />);
  const del = await screen.findByRole("button", { name: "Delete it" });
  await waitFor(() => expect(del).toBeEnabled());
  await userEvent.click(del);
  expect(land).toHaveBeenLastCalledWith("acme/web", { base: "cs_base", message: "Delete run.sh", files: { "bin/run.sh": { delete: true } }, ref: "main" }, expect.any(String));
  expect(navigate).toHaveBeenLastCalledWith({ href: "/acme/web/tree/main/bin" });
  unmount();

  render(<FileEdit repo={repo({ name: "web", full_name: "acme/web" })} rev="main" path="bin" mode="upload" />);
  await userEvent.upload(await screen.findByLabelText("Files to upload", { selector: "input" }), [new File(["hi"], "run.sh"), new File(["x"], "new.txt")]);
  expect(screen.getByText("replaces the file here")).toBeInTheDocument();
  const commit = screen.getByRole("button", { name: "Commit changes" });
  await waitFor(() => expect(commit).toBeEnabled());
  await userEvent.click(commit);
  expect(land).toHaveBeenLastCalledWith("acme/web", {
    base: "cs_base",
    message: "Add files via upload",
    files: { "bin/run.sh": { content_b64: "aGk=", mode: "100755" }, "bin/new.txt": { content_b64: "eA==" } },
    ref: "main",
  }, expect.any(String));
});

it("previews an empty file's first lines as added, nothing removed, and switches views with the arrows", async () => {
  vi.spyOn(codeApi, "tree").mockResolvedValue({ rev: "main", changeset: "cs_base", path: "", entries: [{ name: "notes.txt", path: "notes.txt", kind: "file", mode: "100644", size: 0, last_change: null }] });
  vi.spyOn(codeApi, "blob").mockResolvedValue({ bytes: new Uint8Array(), changeset: "cs_base" });
  vi.spyOn(codeApi, "refs").mockResolvedValue([{ name: "main", changeset: "cs_base", git: null }]);
  render(<FileEdit repo={repo({ name: "web", full_name: "acme/web" })} rev="main" path="notes.txt" mode="edit" />);
  await userEvent.type(await screen.findByRole("textbox", { name: "The text of notes.txt" }), "hello");
  screen.getByRole("radio", { name: "Edit" }).focus();
  await userEvent.keyboard("{ArrowRight}");
  expect(screen.getByRole("radio", { name: "Preview changes" })).toHaveFocus();
  expect(await screen.findByText("+1")).toBeTruthy();
  expect(screen.getByText("−0")).toBeTruthy();
});

it("previews a new Markdown file's lines as added, and as it reads", async () => {
  vi.spyOn(codeApi, "tree").mockResolvedValue({ rev: "main", changeset: "cs_base", path: "docs", entries: [] });
  vi.spyOn(codeApi, "refs").mockResolvedValue([{ name: "main", changeset: "cs_base", git: null }]);
  render(<FileEdit repo={repo({ name: "web", full_name: "acme/web" })} rev="main" path="docs" mode="new" />);
  await userEvent.type(await screen.findByPlaceholderText("Name your file…"), "guide.md");
  await userEvent.type(screen.getByRole("textbox", { name: "The new file's text" }), "# Guide{Enter}Read me.");
  await userEvent.click(screen.getByRole("radio", { name: "Preview changes" }));
  expect(await screen.findByText("+2")).toBeTruthy();
  await userEvent.click(screen.getByRole("radio", { name: "Preview" }));
  expect(screen.getByRole("heading", { name: "Guide" })).toBeTruthy();
});
