import { act, fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { expect, it, vi } from "vitest";
import type { Milestone } from "@/lib/code-api";
import { api } from "@/test/api";
import { MilestoneField } from "./milestone-field";
import { MilestonesList } from "./milestones";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));
vi.mock("@/components/link", () => ({ Link: ({ href, children, className }: { href: string; children: ReactNode; className?: string }) => <a href={href} className={className}>{children}</a> }));

const ms = (o: Partial<Milestone>): Milestone => ({
  number: 1, title: "v1", description: "", due_on: null, state: "open", open_issues: 0, closed_issues: 0, open_changes: 0, closed_changes: 0,
  created_at: 0, updated_at: 0, closed_at: null, ...o,
});

/** Milestones (GitHub's): the repo's list shows how far along each is and its writers close one;
 *  an issue's or a pull request's sidebar puts it in one of the open ones. */
it("lists milestones with their progress and puts an item in one", async () => {
  api.milestones.mockResolvedValue([ms({ number: 1, title: "v1", due_on: "2099-01-31", open_issues: 1, closed_issues: 1, closed_changes: 2 }), ms({ number: 2, title: "v2" })]);
  api.updateMilestone.mockResolvedValue(ms({ state: "closed" }));
  render(<MilestonesList repo="acme/web" closed={false} writer />);
  expect(await screen.findByText("v1")).toBeInTheDocument();
  expect(screen.getByRole("progressbar", { name: "v1 progress" })).toHaveAttribute("aria-valuenow", "75");
  expect(screen.getByText("Due by Jan 31, 2099")).toBeInTheDocument();
  await act(async () => void fireEvent.click(screen.getAllByRole("button", { name: "Close" })[0]));
  expect(api.updateMilestone).toHaveBeenCalledWith("acme/web", 1, { state: "closed" });

  const onPick = vi.fn(async () => {});
  render(<MilestoneField repo="acme/web" current={undefined} writer onPick={onPick} />);
  expect(screen.getByText("No milestone")).toBeInTheDocument();
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Choose a milestone" })));
  await act(async () => void fireEvent.click(await screen.findByRole("menuitemradio", { name: /v2/ })));
  expect(onPick).toHaveBeenCalledWith(2);
});
