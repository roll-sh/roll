import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { Member, WorkspaceEvent } from "@/lib/workspace-api";
import { MemberHistory } from "./member-history";

const { workspace } = vi.hoisted(() => ({ workspace: { events: vi.fn() } }));
vi.mock("@/lib/workspace-api", async (orig) => ({ ...(await orig()), workspaceApi: workspace }));

// 25 people added one after another, seqs 1–25, as the feed answers them (forward from `after`).
const feed: WorkspaceEvent[] = Array.from({ length: 25 }, (_, i) => ({ seq: i + 1, at: Date.now(), kind: "member.added", data: { actor: "usr_ada", user: `usr_${i + 1}`, handle: `p${i + 1}`, role: "viewer" } }));
workspace.events.mockImplementation(async (_p: string, q: { after?: number; limit?: number; latest?: boolean }) =>
  q.latest ? { events: [], next: 25 } : { events: feed.filter((e) => e.seq > (q.after ?? 0)).slice(0, q.limit ?? 100), next: 0 },
);

/** A project's history reads newest first, and Older reads the page before it, ending at the first. */
it("shows the newest changes first and reads older ones on request", async () => {
  render(<MemberHistory project="prj_1" members={[{ user: "usr_ada", handle: "ada" } as Member]} changed={0} />);
  const list = await screen.findByRole("list");
  const rows = () => within(list).getAllByRole("listitem").map((li) => li.textContent);
  expect(rows()[0]).toMatch(/^ada added p25 as viewer/);
  expect(rows()).toHaveLength(20);
  await userEvent.click(screen.getByRole("button", { name: "Older" }));
  await screen.findByText(/ada added p1 as viewer/);
  expect(rows()).toHaveLength(25);
  expect(rows()[24]).toMatch(/^ada added p1 as viewer/);
  expect(screen.queryByRole("button", { name: "Older" })).not.toBeInTheDocument();
});
