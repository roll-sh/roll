import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Change, Compare } from "@/lib/code-api";
import { pendingKey } from "@/lib/review";
import { api, resetApi } from "@/test/api";
import { viewerBots } from "@/lib/bots-api";
import { change, fileDiff, info, repo, review, T0, thread, user } from "@/test/fixtures";
import { MarkStateProvider } from "../mark-state";
import { CodeChange } from "./changes";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));
// The page frame (sidebar, ⌘K palette, sign-in) isn't under test.
vi.mock("./shell", async (orig) => ({
  ...(await orig<typeof import("./shell")>()),
  CodeShell: ({ actions, children }: { crumb: ReactNode; actions?: ReactNode; children: ReactNode }) => (
    <div>
      <header>{actions}</header>
      {children}
    </div>
  ),
}));

/**
 * The change page's review flow end to end against a fake API: click a line, write, post it now
 * or batch it into a pending review, submit with a verdict.
 */

beforeEach(() => {
  resetApi();
  api.info.mockResolvedValue(info());
  api.repo.mockResolvedValue(repo());
  api.change.mockResolvedValue(change());
  api.compare.mockResolvedValue({ base: "cs_base000000", head: "cs_head000000", merge_base: "cs_base000000", merge_base_missing: null, behind: 0, changesets: [], changesets_truncated: false, files: [fileDiff()], files_total: 1, files_truncated: false });
  api.reviews.mockResolvedValue([]);
  api.threads.mockResolvedValue([]);
  api.reviewStatus.mockRejectedValue(new Error("no status"));
  api.reviewRequests.mockResolvedValue([]);
  api.aiJobs.mockResolvedValue([]);
  api.statuses.mockResolvedValue({ changeset: "cs_head000000", state: "success", statuses: [] } as never);
});

async function openChange() {
  const u = userEvent.setup();
  const view = render(
    <MarkStateProvider>
      <CodeChange fullName="acme/web" id="7" />
    </MarkStateProvider>,
  );
  await screen.findByRole("button", { name: "Comment on line 3" });
  return { u, ...view };
}

const composerBox = () => screen.getByPlaceholderText(/Leave a comment/);
const reviewComposer = () => document.getElementById("review-composer")!;

describe("CodeChange: commenting on a line", () => {
  it("posts a single-line comment on the new side right away", async () => {
    api.createThread.mockResolvedValue(thread({ id: "thr_new", line: 3, start_line: 3 }));
    const { u } = await openChange();
    expect(screen.getByText("Click a line number to comment; shift-click for a range.")).toBeInTheDocument();
    await u.click(screen.getByRole("button", { name: "Comment on line 3" }));
    expect(screen.getByText(/^Comment on/, { selector: "p" })).toHaveTextContent("Comment on src/app.ts · L3");
    await u.type(composerBox(), "Why four?");
    await u.click(screen.getByRole("button", { name: "Comment now" }));
    await waitFor(() => expect(api.createThread).toHaveBeenCalledTimes(1));
    expect(api.createThread).toHaveBeenCalledWith("chg_1", { path: "src/app.ts", side: "new", line: 3, body: "Why four?" });
    await waitFor(() => expect(screen.queryByPlaceholderText(/Leave a comment/)).toBeNull());
  });

});

describe("CodeChange: a pending review", () => {
  it("batches comments into a pending review and submits them with the verdict", async () => {
    api.submitReview.mockResolvedValue(review({ verdict: "approve" }));
    const { u } = await openChange();

    await u.click(screen.getByRole("button", { name: "Comment on line 3" }));
    await u.type(composerBox(), "First");
    await u.click(screen.getByRole("button", { name: "Start a review" }));
    expect(screen.queryByPlaceholderText(/Leave a comment/)).toBeNull();

    // The draft sits at its line, marked pending; nothing was sent.
    const draft = screen.getByText("First", { selector: ".markdown p" }).closest(".border-dashed")!;
    expect(within(draft as HTMLElement).getByText("pending")).toBeInTheDocument();
    expect(draft.closest("tr")!.previousElementSibling).toHaveTextContent("const c = 4;");
    expect(api.createThread).not.toHaveBeenCalled();
    expect(api.submitReview).not.toHaveBeenCalled();

    // The second one is added to it; a range on the old side.
    await u.click(screen.getByRole("button", { name: "Comment on old line 1" }));
    await u.keyboard("{Shift>}");
    await u.click(screen.getByRole("button", { name: "Comment on old line 2" }));
    await u.keyboard("{/Shift}");
    await u.type(composerBox(), "Second");
    await u.click(screen.getByRole("button", { name: "Add to review" }));

    const rc = reviewComposer();
    expect(within(rc).getByText("2 pending comments")).toBeInTheDocument();
    expect(within(rc).getByText("src/app.ts:L3")).toBeInTheDocument();
    expect(within(rc).getByText("src/app.ts:L1–L2")).toBeInTheDocument();
    // The header's Review button counts them.
    expect(screen.getByRole("button", { name: /Review\s*2/ })).toBeInTheDocument();
    // Kept in local storage until submitted.
    expect(JSON.parse(localStorage.getItem(pendingKey("chg_1"))!).comments).toHaveLength(2);

    await u.click(within(rc).getByRole("radio", { name: "Approve" }));
    await u.type(within(rc).getByPlaceholderText(/why it's good to land/), "Ship it");
    await u.click(within(rc).getByRole("button", { name: "Approve rev 2" }));

    await waitFor(() => expect(api.submitReview).toHaveBeenCalledTimes(1));
    expect(api.submitReview).toHaveBeenCalledWith("chg_1", {
      verdict: "approve",
      body: "Ship it",
      comments: [
        { path: "src/app.ts", side: "new", line: 3, body: "First" },
        { path: "src/app.ts", side: "old", line: 2, start_line: 1, body: "Second" },
      ],
    });
    // Submitted: the drafts and the stored review are gone, and the verdict resets.
    await waitFor(() => expect(within(rc).queryByText(/pending comment/)).toBeNull());
    expect(screen.queryByText("First")).toBeNull();
    expect(localStorage.getItem(pendingKey("chg_1"))).toBeNull();
    expect(within(rc).getByRole("radio", { name: "Comment" })).toHaveAttribute("aria-checked", "true");
  });

});

describe("CodeChange: auto-land", () => {
  it("turns on where Land lands at once, and says it's on", async () => {
    api.repo.mockResolvedValue(repo({ land_policy: "post_merge" }));
    api.autoLand.mockResolvedValue(change({ auto_land: { by: "ana" } }));
    const { u } = await openChange();
    await u.click(screen.getByRole("button", { name: "Auto-land when ready" }));
    expect(api.autoLand).toHaveBeenCalledWith("chg_1", true);
  });

  it("isn't offered where Land queues it (the queue waits already)", async () => {
    await openChange();
    expect(screen.queryByRole("button", { name: "Auto-land when ready" })).toBeNull();
  });
});

describe("CodeChange: a closed pull request", () => {
  it("says who closed it, and a writer reopens it (GitHub's Reopen)", async () => {
    const comments = vi.spyOn(viewerBots, "comments").mockResolvedValue([]);
    const sessions = vi.spyOn(viewerBots, "sessions").mockResolvedValue([]);
    api.change.mockResolvedValue(change({ state: "closed", ended_at: T0, ended_by: "grace" }));
    api.reopenChange.mockResolvedValue(change({ state: "open" }));
    render(
      <MarkStateProvider>
        <CodeChange fullName="acme/web" id="7" />
      </MarkStateProvider>,
    );
    expect(await screen.findByText(/closed this/)).toHaveTextContent("grace closed this");
    await userEvent.click(await screen.findByRole("button", { name: "Reopen pull request" }));
    expect(api.reopenChange).toHaveBeenCalledWith("chg_1");
    comments.mockRestore();
    sessions.mockRestore();
  });
});

describe("CodeChange: landing and the merge queue", () => {
  const queued = (over: Partial<NonNullable<Change["queue"]>> = {}): NonNullable<Change["queue"]> => ({
    id: "qe_1",
    position: 3,
    lane: "normal",
    state: "waiting",
    error: null,
    output: null,
    batch: null,
    enqueued_at: T0,
    enqueued_by: null,
    finished_at: null,
    ...over,
  });

  it("queue policy: Add to queue and Urgent enqueue in their lanes", async () => {
    api.enqueue.mockResolvedValue({ status: "queued", position: 3, queue_id: "qe_1", change: change({ state: "queued" }) });
    const { u } = await openChange();
    await u.click(screen.getByRole("button", { name: "Urgent" }));
    await waitFor(() => expect(api.enqueue).toHaveBeenLastCalledWith("chg_1", "urgent"));
    api.change.mockResolvedValue(change({ state: "queued", queue: queued() }));
    await u.click(screen.getByRole("button", { name: "Add to queue" }));
    await waitFor(() => expect(api.enqueue).toHaveBeenLastCalledWith("chg_1", undefined));
    expect(await screen.findByText(/Queued at position 3\. It lands once its batch passes the queue's checks\./)).toBeInTheDocument();
    expect(screen.getByText("queued", { selector: "span" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Remove from queue" })).toBeInTheDocument();
    expect(api.landChange).not.toHaveBeenCalled();
  });

  it("post_merge policy: Land lands, with no urgent lane", async () => {
    api.repo.mockResolvedValue(repo({ land_policy: "post_merge" }));
    api.landChange.mockResolvedValue({ status: "landed", changeset: "cs_landed0000", git_commit: null, ref: "main", generation: 4 });
    const { u } = await openChange();
    expect(screen.queryByRole("button", { name: "Urgent" })).toBeNull();
    await u.click(screen.getByRole("button", { name: "Land" }));
    await waitFor(() => expect(api.landChange).toHaveBeenCalledWith("chg_1"));
    expect(api.enqueue).not.toHaveBeenCalled();
  });

  it("reverts a landed pull request with a new one", async () => {
    api.change.mockResolvedValue(change({ state: "landed", landed_as: "cs_landed0000" }));
    api.revertChange.mockResolvedValue(change({ id: "chg_9", number: 9, title: 'Revert "Fix the login"' }));
    const u = userEvent.setup();
    render(
      <MarkStateProvider>
        <CodeChange fullName="acme/web" id="7" />
      </MarkStateProvider>,
    );
    await u.click(await screen.findByRole("button", { name: "Revert" }));
    await waitFor(() => expect(api.revertChange).toHaveBeenCalledWith("chg_1"));
  });

  it("assigns the pull request to its writer, and takes it off again", async () => {
    api.info.mockResolvedValue(info({ caller: { kind: "owner", owner: "grace" } }));
    api.updateChange.mockResolvedValue(change({ assignee: { kind: "person", id: "own_grace", name: "grace", display_name: "Grace" } }));
    const { u } = await openChange();
    await u.click(screen.getByRole("button", { name: "Assign to me" }));
    await waitFor(() => expect(api.updateChange).toHaveBeenCalledWith("chg_1", { assignee: "grace" }));
    api.change.mockResolvedValue(change({ assignee: { kind: "person", id: "own_grace", name: "grace", display_name: "Grace" } }));
    await u.click(await screen.findByRole("button", { name: "Unassign grace" }));
    await waitFor(() => expect(api.updateChange).toHaveBeenLastCalledWith("chg_1", { assignee: null }));
  });

  it("lists its commits one by one, each a link to its own diff", async () => {
    const cs = (id: string, message: string, time: number) => ({ id, git_commit: null, generation: 1, parents: [], author: { name: "ana", email: "a@x", time }, message, files_changed: 1 });
    api.compare.mockResolvedValue({
      base: "cs_base000000", head: "cs_head000000", merge_base: "cs_base000000", merge_base_missing: null, behind: 0,
      changesets: [cs("cs_two", "second step\n\nmore", 2), cs("cs_one", "first step", 1)], changesets_truncated: false, files: [fileDiff()], files_total: 1, files_truncated: false,
    });
    await openChange();
    const commits = screen.getByRole("button", { name: /2 commits/ });
    expect(commits).toHaveAttribute("aria-expanded", "true");
    const links = within(screen.getByRole("region", { name: "Commits" })).getAllByRole("link");
    expect(links.map((l) => l.getAttribute("href"))).toEqual(["/acme/web/changeset/cs_one", "/acme/web/changeset/cs_two"]);
    expect(links[1]).toHaveTextContent("second step");
  });

  it("squash and land: the toggle says so and the land request carries it", async () => {
    api.repo.mockResolvedValue(repo({ land_policy: "post_merge" }));
    api.landChange.mockResolvedValue({ status: "landed", changeset: "cs_landed0000", git_commit: null, ref: "main", generation: 4 });
    const { u } = await openChange();
    await u.click(screen.getByRole("button", { name: "Squash" }));
    expect(screen.getByRole("button", { name: "Squash" })).toHaveAttribute("aria-pressed", "true");
    await u.click(screen.getByRole("button", { name: "Squash and land" }));
    await waitFor(() => expect(api.landChange).toHaveBeenCalledWith("chg_1", { method: "squash" }));
  });

  it("a repo that only squashes: no toggle, and Land squashes", async () => {
    api.repo.mockResolvedValue(repo({ land_policy: "post_merge", land_methods: ["squash"], default_land_method: "squash" }));
    api.change.mockResolvedValue(change({ land_method: "squash" }));
    api.landChange.mockResolvedValue({ status: "landed", changeset: "cs_landed0000", git_commit: null, ref: "main", generation: 4 });
    const { u } = await openChange();
    expect(screen.queryByRole("button", { name: "Squash" })).not.toBeInTheDocument();
    await u.click(screen.getByRole("button", { name: "Squash and land" }));
    await waitFor(() => expect(api.landChange).toHaveBeenCalledWith("chg_1"));
  });

  it("blockers keep the queue buttons disabled", async () => {
    api.change.mockResolvedValue(change({ blockers: [{ kind: "checks", message: "test is failing" }] }));
    await openChange();
    expect(screen.getByRole("button", { name: "Add to queue" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Urgent" })).toBeDisabled();
    expect(screen.getByText("Before it can queue")).toBeInTheDocument();
    expect(screen.getByText("test is failing")).toBeInTheDocument();
  });

  it("a conflict lists the files and holds Land until it is rebased", async () => {
    api.change.mockResolvedValue(change({ state: "conflict", conflict: { paths: ["src/app.ts", "README.md"], head: "cs_main0000000" } }));
    await openChange();
    const note = screen.getByText(/Didn't land: 2 files changed on main/).closest("div")!;
    expect(within(note).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["src/app.ts", "README.md"]);
    // Landing again would conflict again: the note says how to rebase instead.
    expect(screen.getByRole("button", { name: /^(Land|Add to queue)$/ })).toBeDisabled();
  });

});

describe("CodeChange: since your review", () => {
  it("shows what changed since your last review, or in any revisions picked, tree to tree", async () => {
    api.info.mockResolvedValue(info({ caller: { kind: "owner", owner: "grace" } }));
    api.change.mockResolvedValue(change({ revision: 3 }));
    api.reviews.mockResolvedValue([review({ reviewer: user("grace"), head: "cs_old000000", revision: 1 }), review({ id: "rev_2", reviewer: user("ada"), head: "cs_head000000", revision: 2 })]);
    // Revision 2 rebased onto a newer main.
    api.revisions.mockResolvedValue([
      { revision: 3, base: "cs_base000000", head: "cs_head000000", created_at: T0 },
      { revision: 2, base: "cs_base000000", head: "cs_two", created_at: T0, summary: "Rebase onto main and fix the parser" },
      { revision: 1, base: "cs_main0", head: "cs_old000000", created_at: T0 },
    ]);
    api.compareTrees.mockResolvedValue({ base: "cs_old000000", head: "cs_head000000", merge_base: null, merge_base_missing: null, behind: 0, changesets: [], changesets_truncated: false, files: [fileDiff({ path: "src/since.ts" })], files_total: 1, files_truncated: false });
    const { u } = await openChange();
    await u.click(await screen.findByRole("button", { name: "Since your review (rev 1)" }));
    expect(api.compareTrees).toHaveBeenCalledWith("acme/web", "cs_old000000", "cs_head000000");
    expect(await screen.findByText("src/since.ts")).toBeInTheDocument();
    // Comments there only on the new side: the server anchors the old side at the merge base.
    expect(screen.getAllByRole("button", { name: /^Comment on line / }).length).toBeGreaterThan(0);
    expect(screen.queryByRole("button", { name: /^Comment on old line / })).toBeNull();
    await u.click(screen.getByRole("button", { name: "All changes" }));
    expect(screen.queryByText("src/since.ts")).toBeNull();

    // One revision: what its push changed, from the head before it, and the base it moved to said.
    await u.click(screen.getByRole("button", { name: "Revisions" }));
    // Each push's head message (GitHub's commits list).
    // ...and that it moved to another base than the push before it.
    expect(screen.getByRole("menuitemcheckbox", { name: /^Revision 2\s*· rebased.*Rebase onto main and fix the parser/ })).toBeInTheDocument();
    await u.click(screen.getByRole("menuitemcheckbox", { name: /^Revision 2/ }));
    expect(api.compareTrees).toHaveBeenLastCalledWith("acme/web", "cs_old000000", "cs_two");
    expect(await screen.findByText(/The base moved between these revisions/)).toBeInTheDocument();
    // Its files can be marked Viewed too (one set for every part of the diff).
    expect(await screen.findByRole("checkbox", { name: "Viewed src/since.ts" })).toBeInTheDocument();
    // Shift-click: the range from it to the latest.
    await u.click(screen.getByRole("button", { name: "Revision 2" }));
    await u.keyboard("{Shift>}");
    await u.click(screen.getByRole("menuitemcheckbox", { name: /^Revision 3/ }));
    await u.keyboard("{/Shift}");
    expect(api.compareTrees).toHaveBeenLastCalledWith("acme/web", "cs_old000000", "cs_head000000");
    expect(screen.getByRole("button", { name: "Revisions 2–3" })).toBeInTheDocument();
    // In the address, to share and reload: a page opened at it opens on those revisions.
    expect(new URLSearchParams(window.location.search).get("revisions")).toBe("2-3");
    cleanup();
    window.history.replaceState(null, "", "/?revisions=2");
    api.compareTrees.mockClear();
    render(
      <MarkStateProvider>
        <CodeChange fullName="acme/web" id="7" />
      </MarkStateProvider>,
    );
    await waitFor(() => expect(api.compareTrees).toHaveBeenCalledWith("acme/web", "cs_old000000", "cs_two"));
    expect(await screen.findByRole("button", { name: "Revision 2" })).toBeInTheDocument();
    window.history.replaceState(null, "", "/");
  });
});

describe("CodeChange: the conversation's timeline", () => {
  it("interleaves pushes and reviews with the comments, and a push shows its changes", async () => {
    const comments = vi.spyOn(viewerBots, "comments").mockResolvedValue([]);
    const sessions = vi.spyOn(viewerBots, "sessions").mockResolvedValue([]);
    api.change.mockResolvedValue(change({ revision: 2 }));
    api.revisions.mockResolvedValue([
      { revision: 2, base: "cs_base000000", head: "cs_head000000", created_at: T0 + 200, by: { name: "grace", agent: false } },
      { revision: 1, base: "cs_base000000", head: "cs_one", created_at: T0 },
    ]);
    api.reviews.mockResolvedValue([review({ reviewer: user("ada"), verdict: "request_changes", revision: 1, created_at: T0 + 100 })]);
    // What else happened, by whom: a label added between the review and the push.
    api.changeEvents.mockResolvedValue([{ seq: 1, kind: "labeled", at: T0 + 150, by: "grace", data: { label: "bug" } }]);
    api.compareTrees.mockResolvedValue({ base: "cs_one", head: "cs_head000000", merge_base: null, merge_base_missing: null, behind: 0, changesets: [], changesets_truncated: false, files: [fileDiff({ path: "src/pushed.ts" })], files_total: 1, files_truncated: false });
    const { u } = await openChange();
    const conv = screen.getByRole("region", { name: "Conversation" });
    // Who pushed it, by name.
    const push = await within(conv).findByText(/pushed revision 2/);
    expect(push.closest("div")).toHaveTextContent(/^grace pushed revision 2/);
    const asked = within(conv).getByText(/requested changes/);
    // The review came before the push, and the label between them.
    expect(asked.compareDocumentPosition(push) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const label = within(conv).getByText(/added the label/);
    expect(label.closest("div")).toHaveTextContent("grace added the label bug");
    expect(asked.compareDocumentPosition(label) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(label.compareDocumentPosition(push) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    await u.click(within(conv).getByRole("button", { name: "Show its changes" }));
    expect(api.compareTrees).toHaveBeenLastCalledWith("acme/web", "cs_one", "cs_head000000");
    expect(await screen.findByText("src/pushed.ts")).toBeInTheDocument();
    comments.mockRestore();
    sessions.mockRestore();
  });
});

describe("CodeChange: behind the default branch", () => {
  it("says how far main moved on and the files both changed, before landing", async () => {
    const side = (over: Partial<Compare>): Compare => ({ base: "", head: "", behind: 0, files: [], merge_base: "cs_base000000", merge_base_missing: null, changesets: [], changesets_truncated: false, files_total: 1, files_truncated: false, ...over });
    // As the server answers: the pull request's own compare is never behind (its base is where it
    // left main); main's side since then holds the newer changesets.
    const landed = (id: string) => ({ id, message: "m", author: { name: "a", email: "a@x", time: T0 }, generation: 1, parents: [], git_commit: null, files_changed: 1 }) as unknown as Compare["changesets"][number];
    api.compare.mockImplementation(
      async (_repo: string, base: string) =>
        (base === "cs_base000000"
          ? side({ base, head: "cs_head000000", behind: 0, files: [fileDiff()] })
          : side({ base, head: "cs_main", behind: 0, changesets: [landed("cs_m1"), landed("cs_m2")], files: [fileDiff(), fileDiff({ path: "README.md" })], files_total: 2 })),
    );
    await openChange();
    expect(await screen.findByText(/has 2 newer changesets; both changed 1 file/)).toBeInTheDocument();
    expect(api.compare).toHaveBeenCalledWith("acme/web", "cs_head000000", "main");
    // A writer brings it up to date (GitHub's Update branch).
    api.updateBranch.mockResolvedValue(change());
    await userEvent.click(screen.getByRole("button", { name: "Update branch" }));
    expect(api.updateBranch).toHaveBeenCalledWith(change().id);
  });
});
