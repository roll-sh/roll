import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ApiError, api, type Project } from "@/lib/roll-api";
import { OpenCard } from "../open";
import { DatabaseHere, useBranches, useDatabase } from "./data";
import { Backups } from "./backups-place";

vi.mock("@/components/mark-state", () => ({ useMarkBusy: () => {} }));
vi.mock("../address", () => ({ asksFor: () => () => false, usePageAddress: () => ({ asked: {}, go: () => {} }) }));

const DAY = 86_400;
const shop = { id: "prj_1", name: "shop", branches: [{ id: "br_main", name: "main", parent_id: null }], history_retention_s: 7 * DAY } as Project;
function Page() {
  const heard = useDatabase(shop.id);
  const db = useBranches(shop.id, heard.value, heard.again);
  return (
    <OpenCard value={{ card: { ref: shop.id }, can: { change: true }, usedBy: [], project: { id: "p", resources: [] } } as never}>
      <DatabaseHere value={db}>{db && <Backups />}</DatabaseHere>
    </OpenCard>
  );
}

it("shows how far back it went before when a longer time is refused, says why, and tries it again", async () => {
  vi.spyOn(api, "project").mockResolvedValue(shop);
  vi.spyOn(api, "history").mockResolvedValue({ start: null, end: null, retention_s: 7 * DAY });
  const keep = vi.spyOn(api, "keepHistory").mockRejectedValueOnce(new ApiError("the plan keeps 7 days at most", 403));
  render(<Page />);
  const now = () => screen.getByRole("button", { name: "How far back it goes" });
  await waitFor(() => expect(now()).toHaveTextContent("7 days"));
  fireEvent.click(now());
  fireEvent.click(await screen.findByRole("menuitem", { name: "30 days" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Not saved. The plan keeps 7 days at most");
  expect(now()).toHaveTextContent("7 days");

  let done = (_: Project) => {};
  keep.mockReturnValueOnce(new Promise((resolve) => (done = resolve)));
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  // Shown at once, and nothing is wrong any more.
  await waitFor(() => expect(now()).toHaveTextContent("30 days"));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(keep).toHaveBeenLastCalledWith("prj_1", 30 * DAY);
  await act(async () => done({ ...shop, history_retention_s: 30 * DAY }));
});
