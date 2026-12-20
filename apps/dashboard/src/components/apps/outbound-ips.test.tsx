import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { OutboundIpsSetting } from "./outbound-ips";

const api = vi.hoisted(() => ({ egressIps: vi.fn() }));
vi.mock("@/lib/apps-api", async (orig) => ({ ...(await orig<typeof import("@/lib/apps-api")>()), appsApi: api }));

describe("OutboundIpsSetting", () => {
  it("lists the server's outbound IPs to copy, or says the setting that would name them", async () => {
    api.egressIps.mockResolvedValueOnce({ ips: [], stable: false, source: "node", note: "this node's outbound address isn't configured (ROLL_APPS_EGRESS_IPS)" });
    const { unmount } = render(<OutboundIpsSetting />);
    expect(await screen.findByText(/not configured on this server/)).toHaveTextContent("ROLL_APPS_EGRESS_IPS");
    expect(screen.queryByRole("button", { name: "Copy outbound IPs" })).toBeNull();
    unmount();

    api.egressIps.mockResolvedValueOnce({ ips: [{ address: "203.0.113.7", region: "local", family: "ipv4" }, { address: "2001:db8::7", region: "local", family: "ipv6" }], stable: true, source: "node", note: null });
    render(<OutboundIpsSetting />);
    expect(await screen.findByText("203.0.113.7, 2001:db8::7")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Copy outbound IPs" })).toBeInTheDocument();
    expect(screen.getByText("stable")).toBeInTheDocument();
  });
});
