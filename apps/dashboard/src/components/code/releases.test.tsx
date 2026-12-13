import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Release } from "@/lib/code-api";
import { ReleaseCard, ReleaseForm } from "./releases";

/** The requests the card sends, held open until the test answers them. */
class FakeXhr {
  static sent: FakeXhr[] = [];
  upload: { onprogress: ((e: { loaded: number; total: number; lengthComputable: boolean }) => void) | null } = { onprogress: null };
  onload: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onabort: (() => void) | null = null;
  status = 0;
  statusText = "";
  responseText = "";
  withCredentials = false;
  url = "";
  open(_method: string, url: string) {
    this.url = url;
  }
  setRequestHeader() {}
  send() {
    FakeXhr.sent.push(this);
  }
  abort() {
    this.onabort?.();
  }
  answer(status: number, body: unknown) {
    this.status = status;
    this.responseText = JSON.stringify(body);
    this.onload?.();
  }
}

afterEach(() => {
  vi.unstubAllGlobals();
  FakeXhr.sent = [];
});

const release: Release = {
  id: "rel_1",
  tag: "v1.0.0",
  name: "v1.0.0",
  body: "",
  draft: false,
  prerelease: false,
  latest: true,
  author: null,
  changeset: null,
  git: null,
  target: null,
  assets: [],
  created_at: 1_700_000_000,
  published_at: 1_700_000_000,
};

/** Uploading files to a release (GitHub's): each one's progress shows, and Cancel stops the rest
 *  while the files already up stay. */
it("shows an upload's progress and cancels what's left", async () => {
  vi.stubGlobal("XMLHttpRequest", FakeXhr);
  const changed = vi.fn();
  const { container } = render(<ReleaseCard repo="acme/x" open release={release} now={1_700_000_100_000} writer linked={false} onChanged={changed} />);
  const input = container.querySelector<HTMLInputElement>('input[type="file"]')!;
  fireEvent.change(input, { target: { files: [new File(["aaaa"], "a.zip"), new File(["bbbb"], "b.zip")] } });

  const first = await vi.waitFor(() => FakeXhr.sent[0] ?? Promise.reject(new Error("not sent")));
  expect(first.url).toContain("/releases/rel_1/assets?name=a.zip");
  first.upload.onprogress?.({ loaded: 2, total: 4, lengthComputable: true });
  expect(await screen.findByRole("progressbar", { name: "Uploading a.zip" })).toHaveAttribute("aria-valuenow", "50");
  expect(screen.getByText("1 of 2 ·")).toBeInTheDocument();
  // Not while files go up: editing would hide their progress, deleting would drop them.
  expect(screen.getByRole("button", { name: "Edit" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Delete" })).toBeDisabled();

  first.answer(201, { id: "ras_a", name: "a.zip", size: 4, content_type: "application/zip", downloads: 0, created_at: 1, digest: null });
  await screen.findByRole("progressbar", { name: "Uploading b.zip" });
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

  // Back to the button, no error, and the card reads again for the file that made it.
  expect(await screen.findByText("Upload files")).toBeInTheDocument();
  expect(screen.queryByRole("progressbar")).toBeNull();
  expect(container.textContent).not.toMatch(/cancelled/i);
  expect(changed).toHaveBeenCalledTimes(1);
});

/** One file refused doesn't stop the rest, and the error names it. */
it("goes on past a refused file and names it", async () => {
  vi.stubGlobal("XMLHttpRequest", FakeXhr);
  const changed = vi.fn();
  const { container } = render(<ReleaseCard repo="acme/x" open release={release} now={1_700_000_100_000} writer linked={false} onChanged={changed} />);
  const input = container.querySelector<HTMLInputElement>('input[type="file"]')!;
  fireEvent.change(input, { target: { files: [new File(["aaaa"], "a.zip"), new File(["bbbb"], "b.zip")] } });
  const first = await vi.waitFor(() => FakeXhr.sent[0] ?? Promise.reject(new Error("not sent")));
  first.answer(409, { error: "v1.0.0 has a file named a.zip" });
  const second = await vi.waitFor(() => FakeXhr.sent[1] ?? Promise.reject(new Error("not sent")));
  expect(second.url).toContain("name=b.zip");
  second.answer(201, { id: "ras_b", name: "b.zip", size: 4, content_type: "application/zip", downloads: 0, created_at: 1, digest: null });
  expect(await screen.findByRole("alert")).toHaveTextContent("a.zip: v1.0.0 has a file named a.zip");
  expect(changed).toHaveBeenCalledTimes(1);
});

/** Generate notes (GitHub's): what landed since the last release, after what's written. */
it("generates notes after what's written", async () => {
  const fetched = vi.spyOn(globalThis, "fetch").mockResolvedValue(Response.json({ name: "v2", body: "## What's changed\n\n- Add b by @ana in #1\n" }));
  render(<ReleaseForm repo="acme/x" initialTag="v2" defaultBranch="main" branches={["main"]} onCancel={() => {}} onSaved={() => {}} />);
  fireEvent.change(screen.getByLabelText("Release notes"), { target: { value: "Intro" } });
  fireEvent.click(screen.getByRole("button", { name: "Generate notes" }));
  await vi.waitFor(() => expect((screen.getByLabelText("Release notes") as HTMLTextAreaElement).value).toBe("Intro\n\n## What's changed\n\n- Add b by @ana in #1\n"));
  const [url, init] = fetched.mock.calls[0];
  expect(String(url)).toContain("/v1/code/repos/acme/x/releases/notes");
  expect(JSON.parse(String(init?.body))).toEqual({ tag: "v2", target: "main" });
  fetched.mockRestore();
});
