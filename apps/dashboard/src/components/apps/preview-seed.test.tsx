import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { Environment } from "@/lib/apps-api";
import { ApiError } from "@/lib/roll-api";
import { PreviewSeedCard } from "./preview-seed";

const api = vi.hoisted(() => ({ seedAgain: vi.fn() }));
vi.mock("@/lib/apps-api", async (orig) => ({ ...(await orig<typeof import("@/lib/apps-api")>()), appsApi: api }));

const env = (over: Partial<Environment>) =>
  ({ name: "pv-42", state: "running", url: null, active: null, latest: null, needs_deploy: false, ephemeral: true, service: "svc_1", branch: null, instances: [], domains: [], port: null, created_at: 0, ...over }) as Environment;

describe("PreviewSeedCard", () => {
  it("runs a failed seed again, and says why the server refused", async () => {
    const why = "its seed doesn't run: a linked database was left out at the deployment's cap (db: the node's preview databases were at their cap)";
    api.seedAgain.mockRejectedValueOnce(new ApiError(why, 409)).mockResolvedValueOnce({ seed: "due", now: true });
    const changed = vi.fn();
    render(<PreviewSeedCard service="svc_1" env={env({ preview_seed: { status: "failed", job: "job_1", error: "failed (exit 1)" } })} onChanged={changed} />);
    expect(screen.getByText("failed (exit 1)")).toBeInTheDocument();
    const again = screen.getByRole("button", { name: /run seed again/i });
    await userEvent.click(again);
    expect(await screen.findByRole("alert")).toHaveTextContent(why);
    expect(changed).not.toHaveBeenCalled();
    await userEvent.click(again);
    expect(await screen.findByRole("status")).toHaveTextContent("it runs now");
    expect(api.seedAgain).toHaveBeenCalledWith("svc_1", "pv-42");
    expect(changed).toHaveBeenCalledOnce();
  });
});
