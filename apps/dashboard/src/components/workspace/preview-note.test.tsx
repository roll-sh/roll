import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { codeApi } from "@/lib/code-api";
import { noteDraft, previewsApi, type NoteDraft, type Preview } from "@/lib/previews-api";
import { NotePopup } from "./preview-feedback";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, noteDraft: vi.fn(), previewsApi: { ...real.previewsApi, get: vi.fn(), claimDraft: vi.fn(), attachRecording: vi.fn() } };
});

vi.mock("@/lib/code-api", async (orig) => {
  const real = await orig<typeof import("@/lib/code-api")>();
  return { ...real, codeApi: { ...real.codeApi, submitReview: vi.fn() } };
});

const DRAFT = `rdr_${"a".repeat(24)}`;
const REPLAY = `rrc_${"b".repeat(24)}`;
const preview = { id: "pv_1", change: "chg_1", slug: "pr7-shop", title: "", url: "https://web-pr7-shop.preview.roll.site/" } as Preview;

it("reads the note from roll by its draft's token, posts it whole, and claims the draft so the page lets go; a draft that no longer waits says so", async () => {
  // As long as the page's form lets a note be, in a script that takes three bytes a character:
  // more than an address through the dashboard's server could carry.
  const note = "記".repeat(4000);
  const kept: NoteDraft = { draft: DRAFT, path: "/結帳", selector: "button.pay`\n**hi**", box: "1,2,3,4", viewport: "1280x800", note, errors: ["TypeError: x is `undefined`\n**hi**"], steps: [], requests: ["/api/cart 500"], ua: "" };
  vi.mocked(previewsApi.get).mockResolvedValue(preview);
  vi.mocked(noteDraft).mockResolvedValue(kept);
  vi.mocked(codeApi.submitReview).mockResolvedValue({ id: "rev_9" } as Awaited<ReturnType<typeof codeApi.submitReview>>);
  vi.mocked(previewsApi.claimDraft).mockResolvedValue({ note: "rev_9", draft: true });
  vi.mocked(previewsApi.attachRecording).mockResolvedValue({ note: "rev_9", recording: true });
  const close = vi.fn();
  const view = render(<NotePopup preview="pv_1" query={`?preview=pv_1&fb_draft=${DRAFT}&fb_recording=${REPLAY}`} close={close} />);

  expect(await screen.findByRole("textbox", { name: "Feedback" })).toHaveValue(note);
  expect(noteDraft).toHaveBeenCalledWith("pv_1", DRAFT);
  await userEvent.click(screen.getByRole("button", { name: "Post on the pull request" }));
  await screen.findByText(/Posted on the pull request/);
  const body = vi.mocked(codeApi.submitReview).mock.calls[0][1].body ?? "";
  expect(body).toContain(`\n\n${note}\n\n<sub>`);
  // The page's own names stay one inert line each, as they did from the address.
  expect(body).toContain("· `button.pay**hi**`");
  expect(body).toContain("- error: `TypeError: x is undefined**hi**`");
  // roll has the note: its draft is claimed (the page then clears its form), then what else
  // waited on the preview for it.
  expect(previewsApi.claimDraft).toHaveBeenCalledWith("pv_1", "rev_9", DRAFT);
  expect(previewsApi.attachRecording).toHaveBeenCalledWith("pv_1", "rev_9", REPLAY);

  // The same link again (its note posted, or its half hour over): nothing waits, and it says so.
  view.unmount();
  vi.mocked(noteDraft).mockResolvedValue(null);
  render(<NotePopup preview="pv_1" query={`?preview=pv_1&fb_draft=${DRAFT}`} />);
  expect(await screen.findByText(/isn't waiting any more/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Post on the pull request" })).toBeNull();
  expect(codeApi.submitReview).toHaveBeenCalledTimes(1);
});
