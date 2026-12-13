import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { previewsApi, type Preview } from "@/lib/previews-api";
import { Logs } from "./preview-logs";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, previewsApi: { ...real.previewsApi, logs: vi.fn(), keptLogs: vi.fn() } };
});

/** A preview whose service failed to start: nothing runs, so its logs are read once. */
const preview = { id: "pv_1", state: "failed", services: [{ name: "web", state: "failed" }] } as unknown as Preview;

/** The Logs tab lists what the preview keeps by head and attempt, newest first, and shows a
 * kept start's output after its container is gone. */
it("picks a kept attempt and shows its output", async () => {
  const at = Date.now();
  vi.mocked(previewsApi.logs).mockResolvedValue({
    service: "web",
    lines: [],
    kept: [
      { head: "cs_new", attempt: 2, what: "service:web", at, ok: false, cut: false, chars: 40 },
      { head: "cs_new", attempt: 1, what: "release", at: at - 1000, ok: true, cut: false, chars: 10 },
      { head: "cs_old", attempt: 1, what: "service:web", at: at - 60_000, ok: true, cut: false, chars: 10 },
    ],
  });
  vi.mocked(previewsApi.keptLogs).mockResolvedValue({
    kept: { head: "cs_new", attempt: 2, what: "service:web", at, ok: false, cut: false, chars: 40 },
    lines: ["Error: listen EADDRINUSE :3000"],
  });
  render(<Logs preview={preview} />);
  expect(await screen.findByText("No output yet.")).toBeInTheDocument();
  const picker = screen.getByRole("combobox", { name: "Output" });
  const options = [...picker.querySelectorAll("option")].map((o) => o.textContent);
  expect(options).toEqual(["Now", "attempt 2 · web's start · failed", "attempt 1 · release", "attempt 1 · web's start"]);
  await userEvent.selectOptions(picker, "attempt 2 · web's start · failed");
  expect(previewsApi.keptLogs).toHaveBeenCalledWith("pv_1", expect.objectContaining({ head: "cs_new", attempt: 2, what: "service:web" }));
  expect(await screen.findByText("Error: listen EADDRINUSE :3000")).toBeInTheDocument();
});
