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

const withFile: Release = { ...release, assets: [{ id: "ras_old", name: "a.zip", size: 4, content_type: "application/zip", downloads: 2, created_at: 1, digest: null }] };

/** A file of a name the release has: asked first, then the new one goes up under a name of its
 *  own, the old one goes and the new one takes its name (no moment without the file). */
it("replaces a file of the same name once asked", async () => {
  vi.stubGlobal("XMLHttpRequest", FakeXhr);
  const fetched = vi.spyOn(globalThis, "fetch").mockImplementation(async (_url, init) => (init?.method === "PATCH" ? Response.json({ id: "ras_new", name: "a.zip" }) : new Response(null, { status: 204 })));
  const changed = vi.fn();
  const { container } = render(<ReleaseCard repo="acme/x" open release={withFile} now={1_700_000_100_000} writer linked={false} onChanged={changed} />);
  fireEvent.change(container.querySelector<HTMLInputElement>('input[type="file"]')!, { target: { files: [new File(["new!"], "a.zip")] } });
  expect(await screen.findByText("a.zip is on this release already.")).toBeInTheDocument();
  expect(FakeXhr.sent).toHaveLength(0);
  fireEvent.click(screen.getByRole("button", { name: "Replace it" }));
  const up = await vi.waitFor(() => FakeXhr.sent[0] ?? Promise.reject(new Error("not sent")));
  expect(up.url).toMatch(/assets\?name=\.a\.zip\.[0-9a-f]+$/);
  up.answer(201, { id: "ras_new", name: ".a.zip.1", size: 4, content_type: "application/zip", downloads: 0, created_at: 2, digest: null });
  await vi.waitFor(() => expect(changed).toHaveBeenCalledTimes(1));
  const calls = fetched.mock.calls.map(([url, init]) => `${init?.method} ${String(url).split("/assets/")[1]}`);
  expect(calls).toEqual(["DELETE ras_old", "PATCH ras_new"]);
  expect(JSON.parse(String(fetched.mock.calls[1][1]?.body))).toEqual({ name: "a.zip" });
  fetched.mockRestore();
});

/** A file renamed in place: its bytes stay, its link follows. */
it("renames a file", async () => {
  const fetched = vi.spyOn(globalThis, "fetch").mockResolvedValue(Response.json({ id: "ras_old", name: "tool.zip" }));
  render(<ReleaseCard repo="acme/x" open release={withFile} now={1_700_000_100_000} writer linked={false} onChanged={() => {}} />);
  fireEvent.click(screen.getByRole("button", { name: "Rename a.zip" }));
  fireEvent.change(screen.getByLabelText("New name for a.zip"), { target: { value: "tool.zip" } });
  fireEvent.click(screen.getByRole("button", { name: "Rename" }));
  await vi.waitFor(() => expect(fetched).toHaveBeenCalled());
  const [url, init] = fetched.mock.calls[0];
  expect(String(url).endsWith("/releases/rel_1/assets/ras_old")).toBe(true);
  expect(init?.method).toBe("PATCH");
  expect(JSON.parse(String(init?.body))).toEqual({ name: "tool.zip" });
  fetched.mockRestore();
});

/** A release of a tag there is already (GitHub's tag picker): offered as you type, and no branch
 *  to make it at, since it stays where it is. */
it("offers the tags there are, and asks where only for a new one", () => {
  render(<ReleaseForm repo="acme/x" defaultBranch="main" branches={["main", "dev"]} tags={["v1.0.0", "v1.1.0"]} onCancel={() => {}} onSaved={() => {}} />);
  const tag = screen.getByRole("combobox", { name: "Tag" });
  const options = [...document.querySelectorAll(`#${CSS.escape(tag.getAttribute("list") ?? "")} option`)].map((o) => o.getAttribute("value"));
  expect(options).toEqual(["v1.0.0", "v1.1.0"]);
  fireEvent.change(tag, { target: { value: "v1.1.0" } });
  expect(screen.queryByRole("combobox", { name: "Made at, when new" })).toBeNull();
  fireEvent.change(tag, { target: { value: "v2.0.0" } });
  expect(screen.getByRole("combobox", { name: "Made at, when new" })).toBeInTheDocument();
});

/** A release of a tag there is already asks no branch of the server (one behind main would be refused). */
it("sends no target for a tag there is already", async () => {
  const fetched = vi.spyOn(globalThis, "fetch").mockResolvedValue(Response.json({ ...release, tag: "v1.1.0" }, { status: 201 }));
  render(<ReleaseForm repo="acme/x" defaultBranch="main" branches={["main"]} tags={["v1.1.0"]} onCancel={() => {}} onSaved={() => {}} />);
  fireEvent.change(screen.getByRole("combobox", { name: "Tag" }), { target: { value: "v1.1.0" } });
  fireEvent.click(screen.getByRole("button", { name: "Publish release" }));
  await vi.waitFor(() => expect(fetched).toHaveBeenCalled());
  expect(JSON.parse(String(fetched.mock.calls[0][1]?.body)).target).toBeUndefined();
  fetched.mockRestore();
});
