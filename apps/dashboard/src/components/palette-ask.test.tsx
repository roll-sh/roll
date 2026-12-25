import { createMemoryHistory } from "@tanstack/react-router";
import { bindAgentsHistory } from "@/lib/agents-surface";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

const navigate = vi.hoisted(() => vi.fn());
const bots = vi.hoisted(() => ({ bots: vi.fn(), say: vi.fn(), inbox: vi.fn() }));

vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<typeof import("@tanstack/react-router")>()), useNavigate: () => navigate, useLocation: () => "/dashboard" }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => ({ status: "signed_in", handle: "ada" }) }));
vi.mock("@/lib/org-scope", async (orig) => ({ ...(await orig()), useOrgs: () => ({ orgs: [{ name: "acme", display_name: "Acme" }], scope: "personal", status: "ready" }) }));
vi.mock("@/lib/accounts-session", async (orig) => ({ ...(await orig()), useSession: () => ({ status: "signed_in", user: { admin: false } }) }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig()), useWorkspace: () => ({ projects: [], inventory: stock, kinds: new Set(), off }) }));
vi.mock("@/lib/known-envs", () => ({ useKnownEnvs: () => ({}) }));
const compose = vi.hoisted(() => vi.fn());
const off = vi.hoisted(() => new Set<string>());
const stock = vi.hoisted(() => new Map<string, object>());
vi.mock("@/lib/agents-compose", async (orig) => ({ ...(await orig()), composeGoal: compose }));
vi.mock("./agents/use-connection", async (orig) => ({ ...(await orig()), useShownOwner: () => ({ owner: "ada" }) }));

const { PaletteAsk } = await import("./palette-ask");
const { resetTeammatePanel, teammatePanel } = await import("@/lib/bots-panel");
const { MarkStateProvider } = await import("./mark-state");
const show = (onClose: () => void) => render(<MarkStateProvider><PaletteAsk onClose={onClose} /></MarkStateProvider>);

const row = (handle: string, owner: string) => ({ id: `bot_${handle}`, owner, handle, display_name: handle[0].toUpperCase() + handle.slice(1), avatar: { kind: "generated" }, display: "done", state: "active", estop: false });

beforeEach(() => {
  navigate.mockReset();
  off.clear();
  resetTeammatePanel();
  bots.inbox.mockReset().mockResolvedValue([]);
  bots.bots.mockReset().mockImplementation(async (owner: string) => (owner === "acme" ? [row("rev", "acme")] : [row("tidy", "ada")]));
  bots.say.mockReset().mockResolvedValue({ id: "btn_1", session: "bss_9", state: "queued" });
});

/** What matches no place is said so, and Enter sends it to the agents as a goal (their prompt bar):
 *  never a scripted answer (the palette's "Ask roll" had answered from the landing page's demo). */
it("says no place matches and sends the line to the agents", async () => {
  const history = createMemoryHistory({ initialEntries: ["/dashboard"] });
  bindAgentsHistory(history);
  const onClose = vi.fn();
  show(onClose);
  const box = screen.getByRole("combobox", { name: "Go to or ask" });
  await userEvent.type(box, "why is checkout slow");
  expect(await screen.findByText(/No place matches/)).toBeInTheDocument();
  expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual([expect.stringContaining("Ask the agents")]);
  await userEvent.keyboard("{Enter}");
  expect(history.location.href).toBe("/dashboard/agents");
  expect(compose).toHaveBeenCalledWith("ada", "why is checkout slow");
  expect(onClose).toHaveBeenCalled();
  expect(screen.queryByText(/on track for/)).toBeNull();
});

it("only goes places on a roll without agents", async () => {
  off.add("repo");
  show(vi.fn());
  const box = screen.getByRole("combobox", { name: "Go to" });
  await userEvent.type(box, "agent");
  expect(await screen.findByText("No place matches “agent”.")).toBeInTheDocument();
  expect(screen.queryAllByRole("option")).toEqual([]);
  await userEvent.clear(box);
  await userEvent.type(box, "audit");
  expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual([expect.stringContaining("Everything they did")]);
});

it("lists every one of a kind when it's opened with one, what's down first, and asks nobody", async () => {
  for (const [ref, state] of [["b-cache", "online"], ["a-cache", "idle"], ["c-cache", "failed"]]) stock.set(`redis:${ref}`, { kind: "redis", ref, name: ref, state, stateLabel: "Failed" });
  stock.set("postgres:db", { kind: "postgres", ref: "db", name: "cache-db", state: "online" });
  const onClose = vi.fn();
  render(<MarkStateProvider><PaletteAsk kind="redis" onClose={onClose} /></MarkStateProvider>);
  const names = () => screen.getAllByRole("option").map((o) => o.textContent);
  const box = screen.getByRole("combobox", { name: "Find in Redis" });
  expect(names()).toEqual(["c-cacheFailed · Not in a project", "a-cacheNot in a project", "b-cacheNot in a project"]);
  await userEvent.type(box, "b-c{Enter}");
  expect(navigate).toHaveBeenCalledWith({ href: "/dashboard/open/redis/b-cache" });
  // Nothing of that name: no agent is asked. Without the kind it's the whole ⌘K again.
  await userEvent.type(box, "zz");
  expect(screen.queryAllByRole("option")).toEqual([]);
  await userEvent.clear(box);
  await userEvent.keyboard("{Backspace}");
  expect(await screen.findByRole("combobox", { name: "Go to or ask" })).toHaveFocus();
  stock.clear();
});

describe("⌘K asks a bot", () => {
  it("lists the viewer's bots on @, turns the line into an ask to the one picked, and opens the viewer's chat with it in the teammate panel", async () => {
    const onClose = vi.fn();
    show(onClose);
    const box = screen.getByRole("combobox", { name: "Go to or ask" });
    await userEvent.type(box, "@");
    await waitFor(() => expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual([expect.stringContaining("@tidy"), expect.stringContaining("@rev")]));

    await userEvent.type(box, "re{Enter}");
    const ask = await screen.findByRole("textbox", { name: "Ask @rev" });
    await userEvent.type(ask, "why does clsx(0) drop the zero?{Enter}");

    // Beside the page, not a page of its own.
    await waitFor(() => expect(teammatePanel.get()).toMatchObject({ open: true, view: { kind: "bot", owner: "acme", handle: "rev" } }));
    expect(navigate).not.toHaveBeenCalled();
    expect(bots.say).toHaveBeenCalledWith("acme", "rev", expect.objectContaining({ message: "why does clsx(0) drop the zero?" }));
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
    await waitFor(() => expect(bots.say).toHaveBeenCalledWith("acme", "rev", expect.objectContaining({ message: "which of the code and the README is right?" })));
  });

  it("goes back to the list on Escape, and keeps the line when the bot can't be asked", async () => {
    bots.say.mockRejectedValue(new Error("@rev is paused"));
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
