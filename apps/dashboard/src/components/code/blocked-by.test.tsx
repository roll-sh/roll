import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { WorkRef } from "@/lib/code-api";
import { BlockedByField } from "./blocked-by";

const login: WorkRef = { id: "wk_1", number: 3, title: "Sign-in page", state: "open" };
const { reads, writes } = vi.hoisted(() => ({ reads: { blockers: vi.fn() }, writes: { setBlockers: vi.fn() } }));
vi.mock("@/components/owner/follow", () => ({ quiet: async () => reads }));
vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), codeApi: writes }));

/** An issue's blockers: read for everyone, added by number and taken off by a writer, the whole
 *  list sent; a cycle roll refuses is said and the list stays. */
it("adds and removes what an issue waits on, saying a refused cycle", async () => {
  reads.blockers.mockResolvedValue({ blocked_by: [login] });
  render(<BlockedByField work="wk_9" number={9} repo="rollhq/web" canEdit />);
  expect(await screen.findByRole("link", { name: /Sign-in page/ })).toHaveAttribute("href", "/rollhq/web/work/3");
  writes.setBlockers.mockRejectedValueOnce(new Error("#7 already waits for this issue"));
  fireEvent.change(screen.getByRole("textbox", { name: "An issue it waits on, by number" }), { target: { value: "#7" } });
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Add" })));
  expect(writes.setBlockers).toHaveBeenLastCalledWith("wk_9", ["wk_1", 7]);
  expect(screen.getByRole("alert")).toHaveTextContent("already waits");
  writes.setBlockers.mockResolvedValueOnce({ blocked_by: [] });
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "It doesn't wait on #3 any more" })));
  expect(writes.setBlockers).toHaveBeenLastCalledWith("wk_9", []);
  expect(screen.getByText("Nothing")).toBeTruthy();
});
