import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { Service } from "@/lib/apps-api";
import { ApiError } from "@/lib/roll-api";
import { PromotePanel } from "./promote-project";
import type { Runner } from "./shared";

const api = vi.hoisted(() => ({ services: vi.fn(), promote: vi.fn() }));
vi.mock("@/lib/apps-api", async (orig) => ({ ...(await orig<typeof import("@/lib/apps-api")>()), appsApi: api }));

const T0 = 1_760_000_000_000;
const svc = (id: string, name: string, staging: string | null) =>
  ({ id, name, environments: [{ name: "staging", active: staging ? { id: staging, revision: `${staging}-rev`, created_at: T0 } : null }, { name: "production", active: null }] }) as unknown as Service;
const runner: Runner = { busy: null, error: null, failed: null, ask: null, setError: () => {}, moved: null, setMoved: () => {}, run: async (_k, fn) => fn() } as Runner;

describe("PromotePanel", () => {
  it("promotes every service live in staging, each with its own expect, and says which one failed", async () => {
    // The failing one comes first: the others still go after it.
    api.services.mockResolvedValue([svc("svc_api", "api", "dep_api"), svc("svc_web", "web", "dep_web"), svc("svc_cron", "cron", null)]);
    api.promote.mockImplementation(async (id: string) => {
      if (id === "svc_api") throw new ApiError("production needs 1 approval", 409, "needs_approval");
      return { id: `dep_${id}_prod` };
    });
    render(<PromotePanel project="prj_1" projectName="shop" runner={runner} />);
    await userEvent.click(screen.getByRole("button", { name: "Show what goes" }));
    expect(await screen.findByText(/Left alone, nothing live in staging: cron/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Promote 2 services to production" }));
    await waitFor(() => expect(api.promote).toHaveBeenCalledTimes(2));
    expect(api.promote).toHaveBeenCalledWith("svc_api", "production", "staging", "dep_api");
    expect(api.promote).toHaveBeenCalledWith("svc_web", "production", "staging", "dep_web");
    const row = (name: string) => screen.getByTitle(name).closest("li") as HTMLElement;
    expect(await within(row("api")).findByText("production needs 1 approval")).toBeInTheDocument();
    expect(within(row("web")).getByText("promoted")).toBeInTheDocument();
    expect(within(row("api")).queryByText("promoted")).not.toBeInTheDocument();
    // Done: no second press sends them again.
    expect(screen.queryByRole("button", { name: /^Promote \d/ })).not.toBeInTheDocument();
  });
});
