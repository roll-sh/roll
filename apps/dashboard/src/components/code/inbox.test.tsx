import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import type { InboxItem } from "@/lib/code-api";
import { showNotice } from "@/lib/notice";
import { enter, resetDesks } from "@/lib/desks";
import { resetOrgs } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";
import { api, resetApi } from "@/test/api";
import { CodeInbox } from "./inbox";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));
vi.mock("@/lib/home-waiting", async (orig) => ({
  ...(await orig()),
  useReviewAsks: () => [{ repo: "acme/web", change: "chg_1", number: 7, title: "Retry the upload", required: true, requested_at: 1 }],
}));
// When the newest row moved, as the test sets it.
let latestNow = 0;
vi.mock("@/lib/inbox-count", () => ({ refreshInboxCount: vi.fn(), useInboxCount: () => 0, useInboxLatest: () => latestNow, useUnread: () => null }));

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
  muted: false,
  ...over,
});

beforeEach(() => {
  resetApi();
  localStorage.clear();
  resetOrgs();
  resetDesks();
  showNotice(null);
  api.inboxRead.mockResolvedValue(null);
  api.inboxDone.mockResolvedValue(null);
});

/** The inbox lists the reviews asked of you first, then each pull request and issue with why it's
 *  there; Done takes one away and Mark all read reads the rest (GitHub's Notifications). */
it("lists what needs you and marks it done or read", async () => {
  api.inbox.mockResolvedValue([row("ibx_1", {}), row("ibx_2", { reason: "assigned", comment: null, subject: { kind: "work", id: "wrk_1", number: 3, title: "Flaky test", state: "open" }, actor: { kind: "person", user: "bo", name: "Bo" } })]);
  render(<CodeInbox />);

  const review = within(screen.getByRole("region", { name: "Waiting on your review" })).getByRole("link", { name: /Retry the upload/ });
  expect(review).toHaveTextContent("acme/web#7");
  expect(review).toHaveAttribute("href", "/acme/web/changes/7");
  expect(await screen.findByText("Ana mentioned you")).toBeTruthy();
  expect(screen.getByText("Bo assigned it to you").closest("a")?.getAttribute("href")).toBe("/acme/web/work/3");
  expect(screen.getByText("Ana mentioned you").closest("a")?.getAttribute("href")).toBe("/acme/web/changes/12#cmt_1");

  // Muted (GitHub's Unsubscribe): said at once, and to the server.
  api.setMuted.mockResolvedValue(null);
  fireEvent.click(screen.getByRole("button", { name: "Mute: acme/web#12" }));
  expect(api.setMuted).toHaveBeenCalledWith("change", "chg_2", true);
  expect(screen.getByRole("button", { name: "Unmute: acme/web#12" })).toHaveAttribute("aria-pressed", "true");

  fireEvent.click(screen.getByRole("button", { name: "Done: acme/web#12" }));
  expect(api.inboxDone).toHaveBeenCalledWith({ ids: ["ibx_1"] });
  expect(screen.queryByText("Ana mentioned you")).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "Mark all read" }));
  expect(api.inboxRead).toHaveBeenCalledWith({ upto: 100_000 });
  expect(screen.queryByRole("button", { name: "Mark all read" })).toBeNull();
});

it("keeps a review and its notification together, including the comment link and triage actions", async () => {
  api.inbox.mockResolvedValue([
    row("ibx_1", {}),
    row("ibx_2", { reason: "reply", cursor: 80_000, subject: { kind: "change", id: "chg_1", number: 7, title: "Retry the upload", state: "open" } }),
  ]);
  render(<CodeInbox />);
  await screen.findByText("Ana replied");
  const review = screen.getByRole("link", { name: /Retry the upload/ });
  expect(review).toHaveAttribute("href", "/acme/web/changes/7#cmt_1");
  expect(review).toHaveTextContent("Ana replied");
  expect(screen.getByRole("region", { name: "Waiting on your review" })).toContainElement(review);
  fireEvent.keyDown(window, { key: "j" });
  fireEvent.keyDown(window, { key: "u" });
  expect(api.inboxRead).toHaveBeenCalledWith({ ids: ["ibx_2"] });
  fireEvent.click(screen.getByRole("button", { name: "Mark all read" }));
  expect(api.inboxRead).toHaveBeenLastCalledWith({ upto: 100_000 });
  fireEvent.keyDown(window, { key: "j" });
  fireEvent.keyDown(window, { key: "e" });
  expect(api.inboxDone).toHaveBeenCalledWith({ ids: ["ibx_1"] });
});

/** Keyboard triage (GitHub's, Linear's): j moves to a row, u reads it, u again makes it unread, e is Done. */
it("triages from the keyboard", async () => {
  api.inbox.mockResolvedValue([row("ibx_1", {}), row("ibx_2", { subject: { kind: "change", id: "chg_3", number: 13, title: "Second", state: "open" } })]);
  api.inboxUnread.mockResolvedValue(null);
  render(<CodeInbox />);
  await screen.findByText("Fix the login");
  fireEvent.keyDown(window, { key: "j" });
  expect(document.querySelector('[data-inbox-row="0"]')).toHaveAttribute("aria-current", "true");
  await userEvent.click(screen.getByRole("button", { name: "Inbox shortcuts" }));
  fireEvent.keyDown(window, { key: "e" });
  expect(api.inboxDone).not.toHaveBeenCalled();
  await userEvent.keyboard("{Escape}");
  fireEvent.keyDown(window, { key: "u" });
  expect(api.inboxRead).toHaveBeenCalledWith({ ids: ["ibx_1"] });
  fireEvent.keyDown(window, { key: "u" });
  expect(api.inboxUnread).toHaveBeenCalledWith(["ibx_1"]);
  fireEvent.keyDown(window, { key: "e" });
  expect(api.inboxDone).toHaveBeenCalledWith({ ids: ["ibx_1"] });
});

/** Filters (GitHub's): only unread rows, and one kind of cause, asked of the server. */
it("filters by unread and reason", async () => {
  api.inbox.mockResolvedValue([row("ibx_1", {})]);
  api.inboxUndone.mockResolvedValue(null);
  api.inboxUnread.mockResolvedValue(null);
  render(<CodeInbox />);
  await screen.findByText("Ana mentioned you");
  fireEvent.click(screen.getByRole("button", { name: /^Unread/ }));
  fireEvent.click(await screen.findByRole("button", { name: "Done: acme/web#12" }));
  expect(screen.queryByText("Ana mentioned you")).toBeNull();
  fireEvent.click(await screen.findByRole("button", { name: "Undo" }));
  await screen.findByText("Ana mentioned you");
  expect(api.inboxUndone).toHaveBeenCalledWith(["ibx_1"]);
  expect(api.inboxUnread).toHaveBeenCalledWith(["ibx_1"]);
  fireEvent.click(await screen.findByRole("button", { name: "Mark read: acme/web#12" }));
  expect(screen.queryByText("Ana mentioned you")).toBeNull();
  api.inbox.mockResolvedValue([]);
  await userEvent.click(screen.getByRole("combobox", { name: "Reason" }));
  await userEvent.click(await screen.findByRole("option", { name: "Your pull requests" }));
  await vi.waitFor(() => expect(api.inbox).toHaveBeenLastCalledWith({ done: false, unread: true, reason: "reviewed,landed,closed,failed", limit: 50 }));
  expect(screen.queryByRole("region", { name: "Waiting on your review" })).toBeNull();
  fireEvent.click(await screen.findByRole("button", { name: "Clear filters" }));
  expect(api.inbox).toHaveBeenLastCalledWith({ done: false, limit: 50 });
  expect(screen.getByRole("link", { name: /Retry the upload/ })).toBeInTheDocument();
});

/** Your own open pull requests across repos, a view of the inbox (GitHub's Pull requests page). */
it("lists your open pull requests across repos", async () => {
  api.inbox.mockResolvedValue([]);
  api.myChanges.mockResolvedValue([{ id: "chg_9", repo: "acme/api", number: 9, title: "Paginate", state: "open", draft: true, updated_at: 100 } as never]);
  render(<CodeInbox />);
  await userEvent.click(screen.getByRole("button", { name: /Switch view/ }));
  await userEvent.click(await screen.findByRole("menuitemradio", { name: "Pull requests" }));
  const row = await screen.findByText("Paginate");
  expect(row.closest("a")?.getAttribute("href")).toBe("/acme/api/changes/9");
  expect(row.closest("a")?.textContent).toContain("draft");
});

/** A release you watch: it opens the release's page, named by its tag, with no mute. */
it("shows a release you watch", async () => {
  api.inbox.mockResolvedValue([row("ibx_r", { reason: "released", comment: null, subject: { kind: "release", id: "rel_1", number: 0, title: "First", state: "published", tag: "v1.0.0" } })]);
  render(<CodeInbox />);
  const link = await screen.findByRole("link", { name: /First/ });
  expect(link).toHaveTextContent("acme/web v1.0.0");
  expect(link).toHaveAttribute("href", "/acme/web/releases/tag/v1.0.0");
  expect(screen.getByText("Ana published a release you watch")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /^Mute/ })).toBeNull();
});

/** Live while it's open: a newer row (a new one, or a reply on one unread already) reads the list again. */
it("reads the list again when something new comes in", async () => {
  latestNow = 1_000;
  api.inbox.mockResolvedValue([row("ibx_1", {})]);
  const { rerender } = render(<CodeInbox />);
  await screen.findByText("Fix the login");
  api.inbox.mockResolvedValue([row("ibx_2", { subject: { kind: "change", id: "chg_3", number: 13, title: "Speed up the build", state: "open" } }), row("ibx_1", {})]);
  latestNow = 2_000;
  rerender(<CodeInbox />);
  expect(await screen.findByText("Speed up the build")).toBeInTheDocument();
  latestNow = 0;
});

/** What reaches email is chosen beside the filter (GitHub's notification emails): said at once
 *  and to the server, and not offered where mail doesn't go out. */
it("chooses what of the inbox reaches email", async () => {
  api.inbox.mockResolvedValue([row("ibx_1", {})]);
  api.myEmail.mockResolvedValue({ level: "participating", available: true });
  api.setMyEmail.mockResolvedValue({ level: "off", available: true });
  const view = render(<CodeInbox />);
  await userEvent.click(await screen.findByRole("button", { name: "Email" }));
  expect(await screen.findByRole("menuitemradio", { name: /What I take part in/ })).toHaveAttribute("aria-checked", "true");
  await userEvent.click(screen.getByRole("menuitemradio", { name: /Nothing/ }));
  expect(api.setMyEmail).toHaveBeenCalledWith("off");
  view.unmount();

  api.myEmail.mockResolvedValue({ level: "off", available: false });
  render(<CodeInbox />);
  await screen.findByText("Ana mentioned you");
  expect(screen.queryByRole("button", { name: "Email" })).toBeNull();
});

/** In an organisation's space the inbox is that organisation's (docs/desks.md): the rest is a press away,
 *  and Mark all read never touches what isn't shown. */
it("shows the space's own, says how much waits elsewhere, and marks only what it shows", async () => {
  const northwind = { id: "org_1", name: "northwind", display_name: "Northwind", role: "owner", members: 2 } as Org;
  vi.stubGlobal("fetch", async (url: string | URL | Request) => {
    const at = String(url instanceof Request ? url.url : url);
    return Response.json(/\/v1\/orgs$/.test(at) ? [northwind] : /spend/.test(at) ? { rows: [] } : []);
  });
  resetOrgs({ status: "ready", orgs: [northwind] });
  resetDesks("usr_1");
  enter("org_1");
  api.inbox.mockResolvedValue([row("ibx_1", {}), row("ibx_2", { repo: "northwind/atlas", subject: { kind: "change", id: "chg_9", number: 31, title: "Tiles load twice", state: "open" } })]);
  render(<CodeInbox />);
  expect(await screen.findByRole("link", { name: /Tiles load twice/ })).toBeTruthy();
  expect(screen.getByText("Only what’s in Northwind")).toBeTruthy();
  expect(screen.queryByText("Fix the login")).toBeNull();
  // The review of acme/web isn't here either: it's the one that's said to be elsewhere.
  expect(screen.queryByText("Retry the upload")).toBeNull();
  const everything = screen.getByRole("button", { name: "1 more in your other spaces" });

  fireEvent.click(screen.getByRole("button", { name: "Mark all read" }));
  expect(api.inboxRead).toHaveBeenCalledTimes(1);
  expect(api.inboxRead).toHaveBeenCalledWith({ ids: ["ibx_2"] });

  fireEvent.click(everything);
  expect(await screen.findByText("Fix the login")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Only Northwind" }));
  expect(screen.queryByText("Fix the login")).toBeNull();
});
