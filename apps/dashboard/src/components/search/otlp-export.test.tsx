import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { ApiError } from "@/lib/roll-api";
import type { SearchCluster, SearchExport } from "@/lib/search-api";
import { OtlpExport } from "./otlp-export";

const api = vi.hoisted(() => ({ export: vi.fn(), setExport: vi.fn(), testExport: vi.fn(), skipExport: vi.fn(), deleteExport: vi.fn(), prometheusUrl: (id: string) => `http://roll.test/v1/search/clusters/${id}/metrics/prometheus` }));
vi.mock("@/lib/search-api", async (orig) => ({ ...(await orig<typeof import("@/lib/search-api")>()), searchApi: api }));

const cluster = { id: "srch_1", name: "logs", flavor: "elasticsearch" } as unknown as SearchCluster;
const stream = { state: "ok" as const, last_success_at: Date.now() - 60_000, last_error: null, last_error_at: null, failures: 0, retry_at: null, records: 120, bytes: 4096, rejected: 0 };
const base: SearchExport = { status: "ok", paused: null, url: "https://otlp.example.com:4318", headers: ["Authorization"], streams: { slowlog: { ...stream }, audit: { ...stream } }, made_by: "operator", created_at: 0, updated_at: 0, test: null };

it("sets a push to a collector, sends a test, shows the failure and skips the batch it refuses", async () => {
  const user = userEvent.setup();
  api.export.mockResolvedValue({ export: null });
  render(<OtlpExport cluster={cluster} />);
  const panel = await screen.findByRole("region", { name: "Export" });
  expect(within(panel).getByText("http://roll.test/v1/search/clusters/srch_1/metrics/prometheus")).toBeInTheDocument();

  // Set: the collector, two streams, a header whose value goes only to the API.
  await user.click(await within(panel).findByRole("button", { name: /Set up push/ }));
  const form = within(panel).getByRole("form", { name: "Set the export" });
  await user.type(within(form).getByLabelText(/Collector URL/), "https://otlp.example.com:4318");
  await user.click(within(form).getByLabelText("Metrics"));
  await user.type(within(form).getByLabelText("Header 1 name"), "Authorization");
  await user.type(within(form).getByLabelText("Header 1 value"), "Bearer k1");
  api.setExport.mockResolvedValue({ export: base });
  api.export.mockResolvedValue({ export: base });
  await user.click(within(form).getByRole("button", { name: "Start pushing" }));
  expect(api.setExport).toHaveBeenCalledWith("srch_1", { url: "https://otlp.example.com:4318", streams: ["slowlog", "audit"], headers: { Authorization: "Bearer k1" } });
  const status = await within(panel).findByLabelText("Export status");
  expect(status).toHaveTextContent("headers Authorization (values hidden)");
  expect(panel).not.toHaveTextContent("Bearer k1");

  // Moving to another host without the headers again is refused by the API: its words show.
  await user.click(within(panel).getByRole("button", { name: /Change/ }));
  const change = within(panel).getByRole("form", { name: "Set the export" });
  const url = within(change).getByLabelText(/Collector URL/);
  await user.clear(url);
  await user.type(url, "https://other.example.com");
  expect(change).toHaveTextContent("This is another collector");
  api.setExport.mockRejectedValueOnce(new ApiError("[headers]: the export's headers were set for another collector", 400));
  await user.click(within(change).getByRole("button", { name: "Save changes" }));
  expect(api.setExport).toHaveBeenLastCalledWith("srch_1", { url: "https://other.example.com", streams: ["slowlog", "audit"] });
  expect(await within(panel).findByRole("alert")).toHaveTextContent("headers were set for another collector");
  await user.click(within(change).getByRole("button", { name: "Cancel" }));

  // Test: the collector refuses, and the slow log's batch is held.
  const failing: SearchExport = {
    ...base,
    status: "failing",
    test: { at: Date.now(), ok: false, error: "the collector answered 400: bad attribute" },
    streams: { ...base.streams, slowlog: { ...stream, state: "error", last_error: "the collector answered 400: bad attribute", last_error_at: Date.now(), failures: 3, retry_at: Date.now() + 90_000 } },
  };
  api.testExport.mockResolvedValue({ queued: true, asked_at: Date.now() });
  api.export.mockResolvedValue({ export: failing });
  await user.click(within(panel).getByRole("button", { name: /Send test/ }));
  expect(api.testExport).toHaveBeenCalledWith("srch_1");
  expect(await within(panel).findByText(/The test failed .*: the collector answered 400/)).toBeInTheDocument();
  expect(within(panel).getByLabelText("Export status")).toHaveTextContent("failing");
  const slow = within(panel).getByRole("listitem", { name: "Slow log" });
  expect(slow).toHaveTextContent("held");
  expect(within(panel).getByRole("listitem", { name: "Audit log" })).not.toHaveTextContent("held");

  // Skip: behind a confirm that says what's dropped.
  await user.click(within(slow).getByRole("button", { name: /Skip held batch/ }));
  const sure = within(slow).getByRole("alertdialog");
  expect(sure).toHaveTextContent("dropped: the collector never gets its records");
  expect(api.skipExport).not.toHaveBeenCalled();
  api.skipExport.mockResolvedValue({ stream: "slowlog", skipped: 12, through: { row: 40 } });
  api.export.mockResolvedValue({ export: base });
  await user.click(within(sure).getByRole("button", { name: "Skip and drop the batch" }));
  expect(api.skipExport).toHaveBeenCalledWith("srch_1", "slowlog");
  expect(await within(panel).findByText("Skipped 12 records of the slow log: the collector never gets them.")).toBeInTheDocument();
  expect(within(panel).getByLabelText("Export status")).toHaveTextContent("ok");
});
