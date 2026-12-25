import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import { DISCONNECTED, memoryLinear, type LinearApi, type LinearStatus } from "@/lib/linear-api";
import { memoryLookup } from "@/lib/lookup-api";
import { macClick } from "@/test/mac-click";
import { agentsHarness, fakeServices, renderAgents } from "@/test/agents-render";
import { LinearSettingsSection } from "./linear-settings";

const CONNECTED: LinearStatus = {
  ...DISCONNECTED,
  connected: true,
  connection: {
    kind: "oauth",
    workspace: { id: "org_1", name: "Acme", url_key: "acme", url: "https://linear.app/acme" },
    user: { id: "usr_roll", name: "roll" },
    agent: true,
    scopes: ["read", "write"],
    status: "ok",
    error: null,
    expires_at: null,
    created_at: Date.now() - 86_400_000,
    created_by: "acme",
    settings: { repos: { ENG: "roll" } },
    webhook: { mode: "app", url: "https://roll.example/v1/code/linear/webhook", status: "ok", secret_hint: null, last_delivery_at: Date.now() - 60_000, rejected_at: null, rejected_why: null },
  },
  deliveries: [
    { id: "ldl_1", at: Date.now() - 600_000, delivery: "d1", type: "Issue", action: "update", summary: "ENG-1 moved to In Progress", result: "ignored", events: 0 },
    { id: "ldl_2", at: Date.now() - 60_000, delivery: "d2", type: "AgentSessionEvent", action: "created", summary: "ENG-2: Ada assigned roll", result: "recorded", events: 1 },
  ],
};

type Spied = { [K in keyof LinearApi]: Mock<LinearApi[K]> };

/** `memoryLinear` with every call a spy. */
function spied(initial: LinearStatus, teams = [{ id: "t1", key: "ENG", name: "Engineering" }, { id: "t2", key: "WEB", name: "Web" }]): Spied {
  const api = memoryLinear(initial, teams);
  return Object.fromEntries(Object.entries(api).map(([k, f]) => [k, vi.fn(f)])) as unknown as Spied;
}

function show(linear: LinearApi) {
  const lookup = memoryLookup({ "code/repos": ["roll", "web", "infra"].map((r) => ({ id: r, label: r, key: `acme/${r}`, icon: "repo" })) });
  const h = agentsHarness({ ctx: { services: fakeServices({ linear, lookup }) } });
  return { ...h, ...renderAgents(<LinearSettingsSection />, h) };
}

beforeEach(() => window.history.replaceState(null, "", "/dashboard/agents/settings/owner"));

describe("the Linear settings", () => {
  it("refused by Linear for a day: since when, and a way to connect again", async () => {
    const away = { ...CONNECTED.connection!, error: "roll can't reach Linear right now" };
    const { unmount } = show(spied({ ...CONNECTED, app: { ...CONNECTED.app, oauth: true }, connection: { ...away, refused_since: Date.now() - 90_000_000 } }));
    expect(await screen.findByText(/^Linear hasn't accepted roll's sign-in since .+ Connect again if it stays like this\.$/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Connect again" })).toBeEnabled();
    unmount();
    show(spied({ ...CONNECTED, connection: away }));
    expect(await screen.findByText("roll can't reach Linear right now. It stays connected and tries again by itself.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Connect again" })).toBeNull();
  });

  it("not connected: offers roll's app and an API key, and connects with the key", async () => {
    const linear = spied(DISCONNECTED);
    show(linear);
    expect(await screen.findByRole("button", { name: "Connect Linear" })).toBeEnabled();
    await userEvent.type(screen.getByLabelText("Linear API key"), "lin_api_0123456789{Enter}");
    await waitFor(() => expect(linear.putKey).toHaveBeenCalledWith("acme", "lin_api_0123456789"));
    // Connected with a key: the webhook is the owner's to make, so the secret field shows.
    expect(await screen.findByText("API key · as Ada Lovelace")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /Acme/ })).toBeInTheDocument();
    expect(screen.getByText("Needs its secret")).toBeInTheDocument();
    expect(screen.getByLabelText("Webhook signing secret")).toBeInTheDocument();
  });

  it("Connect Linear asks roll for Linear's authorize URL, coming back to these settings", async () => {
    const linear = spied(DISCONNECTED);
    linear.connectOAuth.mockResolvedValue("/dashboard/agents/settings/owner");
    show(linear);
    await userEvent.click(await screen.findByRole("button", { name: "Connect Linear" }));
    await waitFor(() => expect(linear.connectOAuth).toHaveBeenCalledWith("acme", "/dashboard/agents/settings/owner"));
  });

  it("connected: the workspace, the webhook, team repos and the deliveries, newest first", async () => {
    const linear = spied(CONNECTED);
    show(linear);
    expect(await screen.findByRole("link", { name: /Acme/ })).toHaveAttribute("href", "https://linear.app/acme");
    expect(screen.getByText("roll app (agent) · as roll")).toBeInTheDocument();
    expect(screen.getByText("Receiving")).toBeInTheDocument();
    expect(screen.getByText("https://roll.example/v1/code/linear/webhook")).toBeInTheDocument();
    // roll's app signs with the server's secret: nothing to paste.
    expect(screen.queryByLabelText("Webhook signing secret")).toBeNull();

    const rows = within(screen.getByRole("list", { name: "Recent deliveries" })).getAllByRole("listitem");
    expect(rows).toHaveLength(2);
    expect(rows[0]).toHaveTextContent("ENG-2: Ada assigned roll");
    expect(rows[0]).toHaveTextContent("AgentSessionEvent.created");
    expect(rows[0]).toHaveTextContent("recorded");
    expect(rows[1]).toHaveTextContent("ENG-1 moved to In Progress");

    // Teams come from Linear; a repo for one is picked from the owner's repos and saved with the rest.
    const web = await screen.findByRole("button", { name: "WEB repo" });
    expect(screen.getByRole("button", { name: "ENG repo" })).toHaveTextContent("roll");
    macClick(web);
    macClick(await within(await screen.findByRole("listbox", { name: "WEB repo" })).findByRole("option", { name: /web/ }));
    await waitFor(() => expect(linear.putSettings).toHaveBeenLastCalledWith("acme", { repos: { ENG: "roll", WEB: "web" } }));
    macClick(screen.getByRole("button", { name: "Default repo" }));
    macClick(await within(await screen.findByRole("listbox", { name: "Default repo" })).findByRole("option", { name: /roll/ }));
    await waitFor(() => expect(linear.putSettings).toHaveBeenLastCalledWith("acme", { repos: { ENG: "roll", WEB: "web" }, default_repo: "roll" }));
    // Clearing a team's repo unmaps it.
    macClick(screen.getByRole("button", { name: "Clear eng repo" }));
    await waitFor(() => expect(linear.putSettings).toHaveBeenLastCalledWith("acme", { repos: { WEB: "web" }, default_repo: "roll" }));
  });

});
