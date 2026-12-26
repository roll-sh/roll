import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import type { ActionsOnRoll } from "@/lib/code-api";
import { api, resetApi } from "@/test/api";
import { GithubActions } from "./github-actions";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));

const state = (on: boolean): ActionsOnRoll => ({
  available: true,
  unavailable_because: null,
  organisations: [
    { installation_id: 42, account: "acme", organisation: true, on, problem: null },
    { installation_id: 43, account: "ada", organisation: false, on: false, problem: null },
  ],
  sizes: [{ label: "roll", vcpus: 2, memory_gb: 8, nanos_per_minute: 1_200_000, running: 3, starting: 1 }],
  vcpu_limit: null,
  refused_because: null,
  waits_for_room: false,
  cache_bytes: 0,
  cache_limit_bytes: 100_000_000_000,
});

beforeEach(() => resetApi());

it("turns an organisation's jobs on with one switch, then says what a minute costs", async () => {
  api.ciActions.mockResolvedValue(state(false));
  api.setCiActions.mockResolvedValue(state(true));
  render(<GithubActions owner="acme" />);
  // A personal account has no switch: GitHub wouldn't take it.
  expect(await screen.findAllByRole("switch")).toHaveLength(1);
  expect(screen.queryByText("$0.0012")).toBeNull();
  await userEvent.setup().click(screen.getByRole("switch", { name: "GitHub Actions of acme on roll" }));
  expect(api.setCiActions).toHaveBeenCalledWith("acme", true, 42);
  expect(await screen.findByText("$0.0012")).toBeInTheDocument();
  expect(screen.getByRole("switch")).toBeChecked();
});
