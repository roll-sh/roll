import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { previewsApi } from "@/lib/previews-api";
import { BranchSql } from "./preview-sql";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, previewsApi: { ...real.previewsApi, query: vi.fn() } };
});

/** The data sheet's SQL console runs what's typed on the preview's branch and shows its rows,
 * and says when the answer was cut. */
it("runs on the preview's branch and shows its rows", async () => {
  vi.mocked(previewsApi.query).mockResolvedValue({
    results: [{ columns: ["email"], rows: [["user-1@example.invalid"], [null]], affected: 2 }],
    took_ms: 7,
    cut: true,
  });
  render(
    <MarkStateProvider>
      <BranchSql previewId="pv_1" resource="postgres:prj_db" name="shop" />
    </MarkStateProvider>,
  );
  const box = screen.getByRole("textbox", { name: "SQL" });
  await userEvent.clear(box);
  await userEvent.type(box, "select email from users");
  await userEvent.click(screen.getByRole("button", { name: /Run/ }));
  expect(previewsApi.query).toHaveBeenCalledWith("pv_1", "postgres:prj_db", "select email from users");
  expect(await screen.findByTitle("user-1@example.invalid")).toBeInTheDocument();
  expect(screen.getByText("null")).toBeInTheDocument();
  expect(screen.getByText(/Cut short/)).toBeInTheDocument();
});
