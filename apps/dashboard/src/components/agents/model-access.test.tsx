/**
 * The sign-in step of model access (docs/code/gateway.md, "One click"): only what the gateway's
 * host reports. A host that reports no subscription sign-ins takes an API key; one that does shows
 * its subscriptions. A key, and a pasted callback address, are sealed to the host before they're
 * sent, and leave their field first.
 */
import { fireEvent, screen, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { Command, GatewayInfo, Machine, Reply } from "@/lib/agents-api";
import { machine, machineConfig, provider, SEAL_KEY } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents } from "@/test/agents-render";
import { macClick } from "@/test/mac-click";
import { GatewaySignIn } from "./model-access";

const gateway = (over: Partial<GatewayInfo> = {}): GatewayInfo => ({ settings: { enabled: true, port: 8790 }, keys: [], clients: [], run: { state: "running", addresses: ["127.0.0.1:8790"], since: 1 }, ...over });
const host = (info: GatewayInfo): Machine =>
  machine({ id: "mch_gw", name: "model-access", info: { hostname: "model-access", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", providers: [provider()], settings: machineConfig({}, { gateway: info }), seal_key: SEAL_KEY } });

describe("signing in on the gateway", () => {
  it("takes an API key, sealed to the host, when the host reports no sign-ins", async () => {
    const sent: Command[] = [];
    const gw = host(gateway());
    const h = agentsHarness({ machines: [gw], reply: (c) => (sent.push(c), { type: "ok" }), ctx: { services: fakeServices() } });
    renderAgents(<GatewaySignIn host={gw} lead />, h);
    expect(screen.queryByRole("button", { name: /Claude|ChatGPT/ })).toBeNull();
    const field = screen.getByLabelText("Anthropic API key");
    fireEvent.change(field, { target: { value: "sk-ant-typed-here" } });
    macClick(screen.getByRole("button", { name: /Add key/ }));
    expect(field).toHaveValue("");
    await waitFor(() => expect(sent.map((c) => c.type)).toEqual(["gateway.configure", "gateway.key"]));
    expect(sent[0]).toMatchObject({ settings: { upstreams: [{ id: "anthropic", kind: "anthropic" }] } });
    expect(JSON.stringify(sent)).not.toContain("sk-ant-typed-here");
  });

  it("shows the subscriptions the host reports, and seals the pasted address before finishing", async () => {
    const sent: Record<string, unknown>[] = [];
    const gw = host(gateway({ signins: ["claude", "codex"] }));
    const reply = (c: Command): Reply => {
      const x = c as unknown as Record<string, unknown>;
      sent.push(x);
      if (x.type === "gateway.signin.start") return { type: "gateway_signin", id: "gsi_1", provider: "claude", flow: "browser", url: "https://example.com/sign-in", expires_at: Date.now() + 60_000 } as Reply;
      if (x.type === "gateway.signin.finish") return { type: "gateway_signin_status", id: "gsi_1", state: "done" } as Reply;
      return { type: "ok" };
    };
    const h = agentsHarness({ machines: [gw], reply, ctx: { services: fakeServices() } });
    renderAgents(<GatewaySignIn host={gw} lead />, h);
    expect(screen.queryByLabelText("Anthropic API key")).toBeNull();
    expect(screen.getByRole("button", { name: /ChatGPT/ })).toBeInTheDocument();
    macClick(screen.getByRole("button", { name: /Claude/ }));
    const pasted = await screen.findByLabelText("The address your browser landed on");
    fireEvent.change(pasted, { target: { value: "http://localhost:54545/callback?code=one-time-code" } });
    macClick(screen.getByRole("button", { name: "Add it" }));
    expect(await screen.findByText(/Signed in/)).toBeInTheDocument();
    expect(sent.map((c) => c.type)).toEqual(["gateway.signin.start", "gateway.signin.finish"]);
    expect(sent[0]).toMatchObject({ provider: "claude" });
    expect(sent[1]).toMatchObject({ id: "gsi_1", sealed: expect.anything() });
    expect(JSON.stringify(sent)).not.toContain("one-time-code");
  });
});
