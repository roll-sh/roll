import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { AlertRule } from "@/lib/search-alerts";
import type { SearchCluster } from "@/lib/search-api";
import { PerformanceTab } from "./performance";

const api = vi.hoisted(() => ({ metrics: vi.fn(), slowlog: vi.fn(), alerts: vi.fn(), testAlert: vi.fn(), export: vi.fn(async () => ({ export: null })), prometheusUrl: (id: string) => `http://roll.test/v1/search/clusters/${id}/metrics/prometheus` }));
vi.mock("@/lib/search-api", async (orig) => ({ ...(await orig<typeof import("@/lib/search-api")>()), searchApi: api }));

const cluster = { id: "c1", name: "logs", flavor: "elasticsearch" } as unknown as SearchCluster;
const rule = (r: Partial<AlertRule>): AlertRule => ({ id: "r", name: "", metric: "p99_ms", op: ">", threshold: 500, window: "5m", targets: [], state: "ok", since: 0, value: null, evaluated_at: null, created_at: 0, ...r });

it("shows each health alert rule's state, and sends a test to its targets", async () => {
  const user = userEvent.setup();
  api.metrics.mockRejectedValue(new Error("metrics are off"));
  api.slowlog.mockRejectedValue(new Error("slow log is off"));
  api.alerts.mockResolvedValue({
    rules: [
      rule({ id: "r_slow", name: "slow searches", state: "firing", value: 812, targets: [{ type: "webhook", url: "https://hooks.example.com" }, { type: "slack", install: "i1", channel: "#search" }] }),
      rule({ id: "r_errors", metric: "error_rate", op: ">=", threshold: 0.05, state: "maker_lost", reason: "its maker's token was revoked" }),
    ],
  });
  api.testAlert.mockResolvedValue({ queued: ["d1", "d2"] });
  render(<PerformanceTab cluster={cluster} onOpenConsole={vi.fn()} />);

  const alerts = await screen.findByRole("region", { name: "Health alerts" });
  const [slow, errors] = within(alerts).getAllByRole("listitem");
  expect(slow).toHaveTextContent("firing");
  expect(slow).toHaveTextContent("slow searches");
  expect(slow).toHaveTextContent("https://hooks.example.com, slack #search");
  // A rule whose maker lost access isn't evaluated: it says so rather than looking quiet.
  expect(errors).toHaveTextContent("stopped");
  expect(within(errors).getByTitle(/stopped: its maker's token was revoked/)).toBeInTheDocument();

  await user.click(within(slow).getByRole("button", { name: "Send test" }));
  expect(api.testAlert).toHaveBeenCalledWith("c1", "r_slow");
  expect(await within(slow).findByRole("status")).toHaveTextContent("Queued 2 test deliveries");
});
