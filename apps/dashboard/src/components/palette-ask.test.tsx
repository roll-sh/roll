import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

const navigate = vi.hoisted(() => vi.fn());
const bots = vi.hoisted(() => ({ bots: vi.fn(), startSession: vi.fn(), inbox: vi.fn() }));

vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<typeof import("@tanstack/react-router")>()), useNavigate: () => navigate, useLocation: () => "/app" }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => ({ status: "signed_in", handle: "ada" }) }));
vi.mock("@/lib/org-scope", async (orig) => ({ ...(await orig()), useOrgs: () => ({ orgs: [{ name: "acme", display_name: "Acme" }], status: "ready" }) }));
vi.mock("@/lib/accounts-session", async (orig) => ({ ...(await orig()), useSession: () => ({ status: "signed_in" }) }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig()), useWorkspace: () => ({ projects: [], inventory: new Map(), kinds: new Set() }) }));
vi.mock("@/lib/known-envs", () => ({ useKnownEnvs: () => ({}) }));

const { PaletteAsk } = await import("./palette-ask");
const { resetTeammatePanel, teammatePanel } = await import("@/lib/bots-panel");
const { MarkStateProvider } = await import("./mark-state");
const show = (onClose: () => void) => render(<MarkStateProvider><PaletteAsk onClose={onClose} /></MarkStateProvider>);

const row = (handle: string, owner: string) => ({ id: `bot_${handle}`, owner, handle, display_name: handle[0].toUpperCase() + handle.slice(1), avatar: { kind: "generated" }, display: "done", state: "active", estop: false });

beforeEach(() => {
  navigate.mockReset();
  resetTeammatePanel();
  bots.inbox.mockReset().mockResolvedValue([]);
  bots.bots.mockReset().mockImplementation(async (owner: string) => (owner === "acme" ? [row("rev", "acme")] : [row("tidy", "ada")]));
  bots.startSession.mockReset().mockResolvedValue({ id: "bss_9" });
});

describe("⌘K asks a bot", () => {
  it("lists the viewer's bots on @, turns the line into an ask to the one picked, and opens the chat it starts in the teammate panel", async () => {
    const onClose = vi.fn();
    show(onClose);
    const box = screen.getByRole("combobox", { name: "Go to or ask" });
    await userEvent.type(box, "@");
    await waitFor(() => expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual([expect.stringContaining("@tidy"), expect.stringContaining("@rev")]));

    await userEvent.type(box, "re{Enter}");
    const ask = await screen.findByRole("textbox", { name: "Ask @rev" });
    await userEvent.type(ask, "why does clsx(0) drop the zero?{Enter}");

    // Beside the page, not a page of its own.
    await waitFor(() => expect(teammatePanel.get()).toMatchObject({ open: true, view: { kind: "bot", owner: "acme", handle: "rev", session: "bss_9" } }));
    expect(navigate).not.toHaveBeenCalled();
    expect(bots.startSession).toHaveBeenCalledWith("acme", "rev", expect.objectContaining({ subject: { kind: "chat" }, message: "why does clsx(0) drop the zero?" }));
    expect(onClose).toHaveBeenCalled();
  });

  it("asks the bot a line names with what follows its handle, never roll", async () => {
    show(vi.fn());
    const box = screen.getByRole("combobox", { name: "Go to or ask" });
    await waitFor(() => expect(bots.bots).toHaveBeenCalledWith("acme"));
    await userEvent.type(box, "@rev which of the code and the README is right?{Enter}");
    const ask = await screen.findByRole("textbox", { name: "Ask @rev" });
    expect(ask).toHaveValue("which of the code and the README is right?");

    await userEvent.type(ask, "{Enter}");
    await waitFor(() => expect(bots.startSession).toHaveBeenCalledWith("acme", "rev", expect.objectContaining({ message: "which of the code and the README is right?" })));
  });

  it("goes back to the list on Escape, and keeps the line when the bot can't be asked", async () => {
    bots.startSession.mockRejectedValue(new Error("@rev is paused"));
    const onClose = vi.fn();
    show(onClose);
    await userEvent.type(screen.getByRole("combobox", { name: "Go to or ask" }), "@rev{Enter}");
    const ask = await screen.findByRole("textbox", { name: "Ask @rev" });
    await userEvent.type(ask, "look at #8{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent("@rev is paused");
    expect(ask).toHaveValue("look at #8");
    expect(navigate).not.toHaveBeenCalled();

    await userEvent.keyboard("{Escape}");
    expect(await screen.findByRole("combobox", { name: "Go to or ask" })).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });
});
