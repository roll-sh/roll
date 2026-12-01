import { act, fireEvent, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Machine } from "@/lib/agents-api";
import { notReadyReason, readiness } from "@/lib/agents-setup";
import { resetAgentsSurface } from "@/lib/agents-surface";
import { Launcher } from "./new-agent";
import { ProviderSetup } from "./provider-setup";
import { resetSignIns } from "./sign-in";
import { M1, machine, mirrored, project, provider } from "@/test/agents";
import { agentsHarness, renderAgents } from "@/test/agents-render";

const withProviders = (providers: ReturnType<typeof provider>[], over: Partial<Machine> = {}): Machine => machine({ info: { ...machine().info!, providers }, ...over });
const BARE = withProviders([]);
const LOGGED_OUT = withProviders([provider({ auth: "missing" }), provider({ id: "codex", name: "Codex", auth: "missing" })]);

afterEach(() => {
  resetAgentsSurface();
  resetSignIns();
});

describe("whether an agent can run on a machine", () => {
  it("needs a provider installed and logged in (or not known to be logged out)", () => {
    expect(readiness(machine()).state).toBe("ready");
    expect(readiness(withProviders([provider({ auth: "unknown" })])).state).toBe("ready");
    expect(readiness(BARE).state).toBe("none");
    expect(readiness(withProviders([provider({ installed: false, auth: "missing" })])).state).toBe("none");
    expect(readiness(LOGGED_OUT)).toMatchObject({ state: "login", missing: [expect.objectContaining({ id: "claude" }), expect.objectContaining({ id: "codex" })] });
    expect(readiness(withProviders([provider({ installed: false, checking: true })])).state).toBe("checking");
    expect(readiness(machine({ online: false })).state).toBe("offline");
    expect(readiness(machine({ info: null })).state).toBe("connecting");
    expect(notReadyReason(BARE)).toBe("No agent provider on ada-mbp yet");
    expect(notReadyReason(LOGGED_OUT)).toBe("No provider is logged in on ada-mbp");
  });
});

describe("a machine with no provider", () => {
  it("the launcher shows the steps instead of a composer that can't run", () => {
    const h = agentsHarness({ machines: [LOGGED_OUT], entities: [mirrored("project", project(), 1)] });
    renderAgents(<Launcher onClose={vi.fn()} />, h);
    const login = screen.getByRole("group", { name: "Log in to a provider" });
    expect(within(login).getByRole("button", { name: "Sign in to Codex" })).toBeInTheDocument();
    expect(screen.queryByRole("textbox", { name: "Message" })).not.toBeInTheDocument();
  });
});

describe("signing a provider in from the card", () => {
  it("shows Claude's page and types the pasted code into the login, without a terminal on the canvas", async () => {
    const AUTHORIZE = "https://claude.com/cai/oauth/authorize?code=true&state=s1";
    const h = agentsHarness({ machines: [LOGGED_OUT], reply: (c) => (c.type === "terminal.open" ? { type: "created", id: "trm_login" } : { type: "ok" }) });
    renderAgents(<ProviderSetup machine={LOGGED_OUT} />, h);
    fireEvent.click(screen.getByRole("button", { name: "Sign in to Claude Code" }));
    await screen.findByText(/Starting the sign-in/);
    expect(h.command).toHaveBeenCalledWith(M1, expect.any(String), expect.objectContaining({ type: "terminal.open", command: "claude auth login" }));
    const out = `If the browser didn't open, visit: \x1b]8;;${AUTHORIZE}\x07${AUTHORIZE}\x1b]8;;\x07\r\nPaste code here if prompted > `;
    act(() => h.client.enqueue({ type: "delta", machine: M1, delta: { type: "terminal", terminal: "trm_login", data: btoa(out) } }));
    expect(await screen.findByRole("link", { name: "Open Anthropic sign-in" })).toHaveAttribute("href", AUTHORIZE);
    expect(h.focus).not.toHaveBeenCalled();

    fireEvent.change(screen.getByRole("textbox", { name: "Sign-in code" }), { target: { value: " abc#123 " } });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await vi.waitFor(() => expect(h.command).toHaveBeenCalledWith(M1, expect.any(String), { type: "terminal.input", terminal: "trm_login", data: btoa("abc#123\r") }));

    // The daemon checks its providers once the login exits: Claude is signed in.
    const signedIn = withProviders([provider(), provider({ id: "codex", name: "Codex", auth: "missing" })]);
    act(() => h.client.enqueue({ type: "machine", cursor: 2, machine: signedIn }));
    expect(await screen.findByRole("status")).toHaveTextContent("Signed in.");
  });
});
