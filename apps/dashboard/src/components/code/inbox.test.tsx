import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { InboxItem } from "@/lib/code-api";
import { api, resetApi } from "@/test/api";
import { CodeInbox } from "./inbox";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));
vi.mock("@/lib/home-waiting", async (orig) => ({
  ...(await orig()),
  useReviewAsks: () => [{ repo: "acme/web", change: "chg_1", number: 7, title: "Retry the upload", required: true, requested_at: 1 }],
}));
vi.mock("@/lib/inbox-count", () => ({ refreshInboxCount: vi.fn(), useInboxCount: () => 0 }));

const row = (id: string, over: Partial<InboxItem>): InboxItem => ({
  id,
  reason: "mention",
  read: false,
  done: false,
  updated_at: 100,
  cursor: 100_000,
  repo: "acme/web",
  subject: { kind: "change", id: "chg_2", number: 12, title: "Fix the login", state: "open" },
  actor: { kind: "person", user: "ana", name: "Ana" },
  comment: "cmt_1",
  ...over,
});

beforeEach(() => {
  resetApi();
  api.inboxRead.mockResolvedValue(null);
  api.inboxDone.mockResolvedValue(null);
});

/** The inbox lists the reviews asked of you first, then each pull request and issue with why it's
 *  there; Done takes one away and Mark all read reads the rest (GitHub's Notifications). */
it("lists what needs you and marks it done or read", async () => {
  api.inbox.mockResolvedValue([row("ibx_1", {}), row("ibx_2", { reason: "assigned", comment: null, subject: { kind: "work", id: "wrk_1", number: 3, title: "Flaky test", state: "open" }, actor: { kind: "person", user: "bo", name: "Bo" } })]);
  render(<CodeInbox />);

  expect(screen.getByRole("region", { name: "Waiting on your review" }).textContent).toContain("acme/web#7 Retry the upload");
  expect(await screen.findByText("Ana mentioned you")).toBeTruthy();
  expect(screen.getByText("Bo assigned it to you").closest("a")?.getAttribute("href")).toBe("/acme/web/work/3");
  expect(screen.getByText("Ana mentioned you").closest("a")?.getAttribute("href")).toBe("/acme/web/changes/12#cmt_1");

  fireEvent.click(screen.getByRole("button", { name: "Done: acme/web#12" }));
  expect(api.inboxDone).toHaveBeenCalledWith({ ids: ["ibx_1"] });
  expect(screen.queryByText("Ana mentioned you")).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "Mark all read" }));
  expect(api.inboxRead).toHaveBeenCalledWith({ upto: 100_000 });
  expect(screen.queryByRole("button", { name: "Mark all read" })).toBeNull();
});

/** Your own open pull requests across repos, a view of the inbox (GitHub's Pull requests page). */
it("lists your open pull requests across repos", async () => {
  api.inbox.mockResolvedValue([]);
  api.myChanges.mockResolvedValue([{ id: "chg_9", repo: "acme/api", number: 9, title: "Paginate", state: "open", draft: true, updated_at: 100 } as never]);
  render(<CodeInbox />);
  fireEvent.click(screen.getByRole("button", { name: "Pull requests" }));
  const row = await screen.findByText("Paginate");
  expect(row.closest("a")?.getAttribute("href")).toBe("/acme/api/changes/9");
  expect(row.closest("a")?.textContent).toContain("draft");
});
