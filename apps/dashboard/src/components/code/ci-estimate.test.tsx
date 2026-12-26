import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { api, resetApi } from "@/test/api";
import type { CiEstimate as Estimate } from "@/lib/code-api";
import { CiEstimate } from "./ci-estimate";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));

const estimate = (over: Partial<Estimate>): Estimate => ({
  repo: "acme/web",
  head: "cs_9",
  landings: 200,
  cut_short: false,
  since: 1,
  declares: true,
  checks: [
    { name: "test", known: true, needed: 40, mean_ms: 60_000, always_runs: null, from_run: 3 },
    { name: "e2e", known: true, needed: 200, mean_ms: 60_000, always_runs: "it used the network (1.2.3.4:443)", from_run: 4 },
    { name: "lint", known: false, needed: null, mean_ms: null, always_runs: null, from_run: null },
  ],
  every: { runs: 400, ms: 24_000_000 },
  needed: { runs: 240, ms: 14_400_000 },
  saved_nanos: null,
  ...over,
});

beforeEach(() => resetApi());

it("says what the last landings needed, and which checks it can't answer for", async () => {
  api.ciEstimate.mockResolvedValue(estimate({}));
  render(<CiEstimate repo="acme/web" newest={4} />);
  expect((await screen.findByText(/About 40% less test time/)).textContent).toContain("the last 200 landings needed 240 of their 400 check runs");
  await userEvent.click(screen.getByRole("button", { name: "By check" }));
  expect(screen.getByText(/not known until it passes once/)).toBeTruthy();
  expect(screen.getByText(/Always runs: it used the network/)).toBeTruthy();
});
