import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { SearchCluster } from "@/lib/search-api";
import { EvaluatePanel } from "./evaluate";

const { searchApi } = vi.hoisted(() => ({ searchApi: { indices: vi.fn(), judgmentLists: vi.fn(), deleteJudgmentList: vi.fn() } }));
vi.mock("@/lib/search-api", async (orig) => ({ ...(await orig()), searchApi }));

/** A stored judgment list is deleted from the panel, after asking, and the picker forgets it. */
it("deletes a stored judgment list", async () => {
  searchApi.indices.mockResolvedValue([{ index: "products" }]);
  searchApi.judgmentLists.mockResolvedValueOnce({ lists: [{ name: "q4", index: "products", queries: 20, ratings: 80 }] }).mockResolvedValue({ lists: [] });
  searchApi.deleteJudgmentList.mockResolvedValue({ deleted: "q4" });
  vi.spyOn(window, "confirm").mockReturnValue(true);
  render(<EvaluatePanel cluster={{ id: "cl_1", name: "shop" } as SearchCluster} />);
  const picker = await screen.findByRole("combobox", { name: "Judgment list" });
  fireEvent.change(picker, { target: { value: "q4" } });
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Delete the judgment list q4" })));
  expect(searchApi.deleteJudgmentList).toHaveBeenCalledWith("cl_1", "q4");
  expect(screen.queryByRole("combobox", { name: "Judgment list" })).toBeNull();
});
