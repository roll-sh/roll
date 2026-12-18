import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";

vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: { mentionable: vi.fn().mockResolvedValue([]) } }));
const upload = vi.fn();
vi.mock("@/lib/comment-pictures", async (orig) => ({ ...(await orig()), uploadPicture: (...a: unknown[]) => upload(...a) }));
const { Composer } = await import("./comments");

/** An unsent comment stays with its pull request for the tab's life (GitHub keeps it): away and
 *  back finds it, another pull request has its own, Preview shows it rendered, and a sent one is gone. */
it("keeps an unsent comment per subject, previews it, and forgets it once sent", async () => {
  const onPost = vi.fn().mockResolvedValue(true);
  const box = (id: string) => <Composer repo="acme/web" kind="change" id={id} onBots={() => {}} onPost={onPost} />;
  const first = render(box("chg_1"));
  await userEvent.type(screen.getByRole("combobox", { name: "Comment" }), "Looks **good**");
  first.unmount();

  const other = render(box("chg_12"));
  expect(screen.getByRole("combobox", { name: "Comment" })).toHaveValue("");
  other.unmount();

  render(box("chg_1"));
  expect(screen.getByRole("combobox", { name: "Comment" })).toHaveValue("Looks **good**");
  await userEvent.click(screen.getByRole("tab", { name: "Preview" }));
  expect(screen.getByRole("tabpanel", { name: "Preview" }).querySelector("strong")?.textContent).toBe("good");
  await userEvent.click(screen.getByRole("button", { name: "Comment" }));
  expect(onPost).toHaveBeenCalledWith("Looks **good**");
  expect(screen.getByRole("combobox", { name: "Comment" })).toHaveValue("");
});

/** A pasted picture goes up to the repo while the comment holds GitHub's "Uploading…" line at the
 *  caret (sending waits), then its markdown takes that line's place; one that fails leaves nothing
 *  but a note, and a file that isn't a picture never goes. */
it("puts a pasted picture in the comment once it's uploaded", async () => {
  let done!: (p: unknown) => void;
  upload.mockReturnValueOnce(new Promise((r) => (done = r))).mockRejectedValueOnce(new Error("413 too large"));
  render(<Composer repo="acme/web" kind="change" id="chg_pic" onBots={() => {}} onPost={vi.fn()} />);
  const box = screen.getByRole("combobox", { name: "Comment" });
  await userEvent.type(box, "See:");
  const paste = (file: File) => fireEvent.paste(box, { clipboardData: { items: [{ kind: "file", type: file.type, getAsFile: () => file }] } });
  const shot = new File(["png"], "shot.png", { type: "image/png" });
  paste(shot);
  expect(upload).toHaveBeenCalledWith("acme/web", shot);
  expect((box as HTMLTextAreaElement).value).toMatch(/^See:\n!\[Uploading shot\.png \(\d+\)…\]\(\)\n$/);
  expect(screen.getByRole("status")).toHaveTextContent("Uploading…");
  expect(screen.getByRole("button", { name: "Comment" })).toBeDisabled();
  // Its markdown as given: a `$` in a name is only a character.
  await act(async () => done({ markdown: "![shot $&.png](https://api/x/attachments/att_1)" }));
  expect(box).toHaveValue("See:\n![shot $&.png](https://api/x/attachments/att_1)\n");

  paste(new File(["gif"], "big.gif", { type: "image/gif" }));
  await screen.findByRole("alert");
  expect(screen.getByRole("alert")).toHaveTextContent("big.gif didn't upload: 413 too large");
  expect(box).toHaveValue("See:\n![shot $&.png](https://api/x/attachments/att_1)\n");
  fireEvent.drop(box, { dataTransfer: { files: [new File(["x"], "notes.pdf", { type: "application/pdf" })], types: ["Files"] } });
  expect(screen.getByRole("alert")).toHaveTextContent("notes.pdf isn't a PNG, JPEG, GIF or WebP picture.");
  expect(upload).toHaveBeenCalledTimes(2);
});
