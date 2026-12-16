import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/roll-api";
import { PrivateNetworkPanel } from "./private-network";
import type { Runner } from "./shared";

const api = vi.hoisted(() => ({ privateNetwork: vi.fn(), setPrivateNetwork: vi.fn(), deletePrivateNetwork: vi.fn() }));
vi.mock("@/lib/apps-api", async (orig) => ({ ...(await orig<typeof import("@/lib/apps-api")>()), appsApi: api }));

const runner: Runner = { busy: null, error: null, failed: null, ask: null, setError: () => {}, moved: null, setMoved: () => {}, run: async (_k, fn) => fn() } as Runner;

describe("PrivateNetworkPanel", () => {
  it("refuses what the API would (a value for the secret, a route past the tunnel) and saves what it takes", async () => {
    api.privateNetwork.mockRejectedValue(new ApiError("no private network", 404));
    api.setPrivateNetwork.mockImplementation(async (_s, _e, body) => ({ kind: "wireguard", ...body, status: "waiting for a deploy" }));
    render(<PrivateNetworkPanel service="svc_1" env="production" runner={runner} />);
    await userEvent.click(await screen.findByRole("button", { name: "Set it up" }));

    const secret = screen.getByLabelText(/WireGuard config/);
    const routes = screen.getByLabelText(/Routes/);
    const save = screen.getByRole("button", { name: "Save" });
    // The config itself, another environment's secret, a name with no dot, a name as a
    // WireGuard target, a loopback address and a port used twice: none of them is sent.
    await userEvent.click(secret);
    await userEvent.paste("[Interface]\nPrivateKey = aaaa");
    expect(screen.getByText(/never the value itself/)).toBeInTheDocument();
    expect(secret).toHaveValue("");
    await userEvent.type(secret, "roll://staging/WG");
    expect(screen.getByText(/its own environment's secret/)).toBeInTheDocument();
    await userEvent.clear(secret);
    await userEvent.type(secret, "roll://production/WG");
    await userEvent.type(routes, "db=10.0.3.4:5432\napi.acme.corp=api.internal.acme:443\nlo.acme.corp=127.0.0.1:80\nDB.acme.corp=10.0.3.4:5432\nreplica.acme.corp=10.0.3.5:5432");
    expect(screen.getByRole("list", { name: "What to fix" }).textContent).toMatch(/db: a name is a DNS name.*not a name.*not a loopback.*two routes go to port 5432/);
    expect(save).toBeDisabled();
    expect(api.setPrivateNetwork).not.toHaveBeenCalled();

    await userEvent.clear(routes);
    await userEvent.type(routes, "DB.acme.corp=10.0.3.4:5432\ncache.acme.corp=[[fd00::1]:6379");
    await userEvent.click(save);
    await waitFor(() => expect(api.setPrivateNetwork).toHaveBeenCalled());
    expect(api.setPrivateNetwork).toHaveBeenCalledWith("svc_1", "production", {
      kind: "wireguard",
      secret: "roll://production/WG",
      routes: [
        { name: "db.acme.corp", target: "10.0.3.4:5432" },
        { name: "cache.acme.corp", target: "[fd00::1]:6379" },
      ],
    });
    // What comes back is shown: the reference and the routes, never a config.
    expect(await screen.findByText("waiting for a deploy")).toBeInTheDocument();
    expect(screen.getByText("roll://production/WG")).toBeInTheDocument();
  });
});
