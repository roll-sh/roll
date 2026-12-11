import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { ReviewRequest } from "@/lib/code-api";
import { ReviewStatusView } from "./review";

const req = (reviewer: string, current: boolean, done: boolean): ReviewRequest => ({ reviewer, head: current ? "cs_2" : "cs_1", current, required: reviewer === "@bob", requested_at: 1, done_at: done ? 2 : null });

/** A reviewer asked only about an older revision is listed apart, with a ↻ to ask again about this
 *  one (GitHub's re-request); one already asked about this revision isn't. */
it("offers to ask a reviewer of an older revision again", () => {
  const ask = vi.fn();
  render(
    <ReviewStatusView
      summary={{ state: "pending", approvals: 0, required: 1 } as never}
      status={null}
      requests={[req("@bob", false, true), req("@ana", false, false), req("@ana", true, false)]}
      onAskAgain={ask}
    />,
  );
  expect(screen.getByText("Asked about an older revision")).toBeTruthy();
  expect(screen.queryByRole("button", { name: /Ask @ana again/ })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Ask @bob again about this revision" }));
  expect(ask).toHaveBeenCalledWith("@bob", true);
});
