import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Upstream } from "@/lib/mcp-gateway-api";
import { McpServers } from "./mcp-servers";

const upstream = (name: string, connection: Upstream["connection"]): Upstream => ({
  id: `mcpu_${name}`,
  name,
  origin: `https://mcp.${name}.example`,
  auth: "oauth",
  credential: null,
  oauth: { issuer: `https://auth.${name}.example`, client_id: null, client: null, scopes: null },
  protocol: "2025-11-25",
  reviewed_at: 1,
  reviewed_by: "usr_root",
  created_at: 0,
  created_by: "operator",
  connection,
  tools: [{ name: "search", listed_as: `${name}__search`, action: "read" }],
});
const connected = { state: "connected" as const, why: null, issuer: "https://auth.github.example", scopes: null, expires_at: null, connected_at: 0, refreshed_at: null };

const fake = vi.hoisted(() => ({
  upstreams: vi.fn(),
  upstream: vi.fn(),
  review: vi.fn(),
  curate: vi.fn(),
  limit: vi.fn(),
  setHook: vi.fn(),
  removeHook: vi.fn(),
  setMask: vi.fn(),
  setRecording: vi.fn(),
  recordingsBefore: vi.fn(async () => ({ records: [] as unknown[] })),
  stopRecording: vi.fn(),
  recordings: vi.fn(),
  recording: vi.fn(),
  connect: vi.fn(),
  disconnect: vi.fn(),
  leave: vi.fn(),
  register: vi.fn(),
  projects: vi.fn(),
  services: vi.fn(),
}));
const navigate = vi.hoisted(() => vi.fn());
vi.mock("@tanstack/react-router", async (orig) => ({
  ...(await orig<object>()),
  useNavigate: () => navigate,
  Link: ({ href, children }: { href: string; children: string }) => <a href={href}>{children}</a>,
}));
vi.mock("@/lib/mcp-gateway-api", async (orig) => ({ ...(await orig<typeof import("@/lib/mcp-gateway-api")>()), gatewayApi: fake, browser: { leave: fake.leave } }));
vi.mock("@/lib/workspace-api", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-api")>()), workspaceApi: { projects: fake.projects } }));

beforeEach(() => {
  for (const f of Object.values(fake)) f.mockReset();
  fake.projects.mockResolvedValue([]);
});

describe("the MCP servers panel", () => {
  it("says how a sign-in went once, and connects and disconnects a person's own account", async () => {
    let list = [upstream("github", connected), upstream("linear", null)];
    fake.upstreams.mockImplementation(async () => list);
    fake.connect.mockResolvedValue({ authorize_url: "https://auth.linear.example/authorize?state=s", expires_in: 600 });
    fake.disconnect.mockImplementation(async () => {
      list = [upstream("github", null), upstream("linear", null)];
      return null;
    });
    window.history.replaceState(null, "", "/dashboard/access?mcp_connect=connected&mcp_upstream=github&keep=1");
    render(<McpServers admin={false} />);

    // The landing is said once and taken out of the address; what else was there stays.
    expect(await screen.findByRole("status")).toHaveTextContent("You're connected to github");
    expect(window.location.search).toBe("?keep=1");

    // What a server gives an agent is on its own page.
    const row = (name: string) => screen.getByText(name).closest("li") as HTMLElement;
    expect(within(row("linear")).getByRole("link", { name: "linear" })).toHaveAttribute("href", "/dashboard/open/mcp_upstream/mcpu_linear");

    // Connect asks roll where to go, and the browser goes there.
    await userEvent.click(within(row("linear")).getByRole("button", { name: "Connect" }));
    await waitFor(() => expect(fake.leave).toHaveBeenCalledWith("https://auth.linear.example/authorize?state=s"));
    expect(fake.connect).toHaveBeenCalledWith("mcpu_linear", "/dashboard/access");

    // Leaving is asked first, as on the server's own page.
    const asked = vi.spyOn(window, "confirm").mockReturnValueOnce(false).mockReturnValueOnce(true);
    await userEvent.click(within(row("github")).getByRole("button", { name: "Disconnect" }));
    await waitFor(() => expect(asked).toHaveBeenCalledTimes(1));
    expect(fake.disconnect).not.toHaveBeenCalled();
    await userEvent.click(within(row("github")).getByRole("button", { name: "Disconnect" }));
    await waitFor(() => expect(within(row("github")).getByText("Not connected")).toBeInTheDocument());
    expect(fake.disconnect).toHaveBeenCalledWith("mcpu_github");
  });

  it("registers a project admin's server in their project, its credential sent once, and goes on to its page", async () => {
    const shop = { id: "prj_shop", name: "shop", description: "", icon: null, created_at: 0, role: "admin" as const, resources: [] };
    fake.projects.mockResolvedValue([shop, { ...shop, id: "prj_blog", name: "blog", role: "developer" as const }]);
    let list: Upstream[] = [];
    fake.upstreams.mockImplementation(async () => list);
    const made: Upstream = { ...upstream("docs", undefined), auth: "shared", oauth: null, credential: { header: "Authorization", scheme: "Bearer" }, reviewed_at: null, reviewed_by: null, tools: [], project: "prj_shop" };
    fake.register.mockImplementation(async () => {
      list = [made];
      return made;
    });
    window.history.replaceState(null, "", "/dashboard/access");
    render(<McpServers admin={false} />);

    // Not the operator: only the project they're an admin of is offered, and it's where it goes.
    await userEvent.click(await screen.findByRole("button", { name: "Add a server" }));
    expect((await screen.findByText("Project")).parentElement).toHaveTextContent("shop");
    expect(screen.queryByRole("combobox", { name: /^Project/ })).not.toBeInTheDocument();
    await userEvent.type(screen.getByLabelText(/^Name/), "docs");
    await userEvent.type(screen.getByLabelText(/^URL/), "https://mcp.docs.example/mcp");
    await userEvent.type(screen.getByLabelText(/^Value/), "key-1");
    await userEvent.click(screen.getByRole("button", { name: "Add server" }));
    await waitFor(() =>
      expect(fake.register).toHaveBeenCalledWith({ name: "docs", url: "https://mcp.docs.example/mcp", credential: { header: "Authorization", scheme: "Bearer", value: "key-1" }, project: "prj_shop" }),
    );

    // Nothing is offered before a review, which is there.
    await waitFor(() => expect(navigate).toHaveBeenCalledWith({ href: "/dashboard/open/mcp_upstream/mcpu_docs" }));
  });

  it("registers one of the project's roll apps services as a server, by its id and path, with no URL", async () => {
    const shop = { id: "prj_shop", name: "shop", description: "", icon: null, created_at: 0, role: "admin" as const, resources: [] };
    fake.projects.mockResolvedValue([shop]);
    fake.upstreams.mockResolvedValue([]);
    // The gateway lists the project's web services itself: apps' own list is the operator's.
    fake.services.mockResolvedValue([{ id: "svc_tracker", name: "tracker" }]);
    const made: Upstream = { ...upstream("tracker", undefined), auth: "shared", oauth: null, origin: "apps-service://svc_tracker/production", reviewed_at: null, reviewed_by: null, tools: [], project: "prj_shop" };
    fake.register.mockResolvedValue(made);
    fake.upstream.mockResolvedValue({ ...made, reachable: true, error: null, tools: [], unpinned: [] });
    window.history.replaceState(null, "", "/dashboard/access");
    render(<McpServers admin={false} />);

    await userEvent.click(await screen.findByRole("button", { name: "Add a server" }));
    await userEvent.click(screen.getByRole("radio", { name: /A service in this project/ }));
    expect(fake.services).toHaveBeenCalledWith("prj_shop");
    // No URL and no person's own sign-in for it.
    await waitFor(() => expect(screen.getByRole("combobox", { name: /^Service/ })).toHaveTextContent("tracker"));
    expect(screen.queryByLabelText(/^URL/)).not.toBeInTheDocument();
    expect(screen.queryByRole("radio", { name: /Each person's own sign-in/ })).not.toBeInTheDocument();
    await userEvent.type(screen.getByLabelText(/^Name/), "tracker");
    const path = screen.getByLabelText(/^Path/);
    await userEvent.clear(path);
    await userEvent.type(path, "/v1/mcp");
    await userEvent.type(screen.getByLabelText(/^Value/), "key-1");
    await userEvent.click(screen.getByRole("button", { name: "Add server" }));
    await waitFor(() =>
      expect(fake.register).toHaveBeenCalledWith({ name: "tracker", service: "svc_tracker", path: "/v1/mcp", credential: { header: "Authorization", scheme: "Bearer", value: "key-1" }, project: "prj_shop" }),
    );
  });

  it("says why the project's services didn't load, never that it has none", async () => {
    const shop = { id: "prj_shop", name: "shop", description: "", icon: null, created_at: 0, role: "admin" as const, resources: [] };
    fake.projects.mockResolvedValue([shop]);
    fake.upstreams.mockResolvedValue([]);
    fake.services.mockRejectedValue(new Error("roll apps isn't on this server"));
    window.history.replaceState(null, "", "/dashboard/access");
    render(<McpServers admin={false} />);

    await userEvent.click(await screen.findByRole("button", { name: "Add a server" }));
    await userEvent.click(screen.getByRole("radio", { name: /A service in this project/ }));
    expect(await screen.findByText(/didn't load: roll apps isn't on this server/)).toBeInTheDocument();
    expect(screen.queryByText(/no web service yet/)).not.toBeInTheDocument();
  });

  it("fills the register form from a known server, every field still editable, and sends nothing until Add", async () => {
    fake.upstreams.mockResolvedValue([]);
    fake.register.mockImplementation(async () => ({ ...upstream("gh", null), reviewed_at: null, reviewed_by: null, tools: [] }));
    fake.upstream.mockResolvedValue({ ...upstream("gh", null), reachable: false, error: "not connected", tools: [], unpinned: [] });
    window.history.replaceState(null, "", "/dashboard/access");
    render(<McpServers admin />);

    await userEvent.click(await screen.findByRole("button", { name: "Add a server" }));
    await userEvent.click(screen.getByRole("combobox", { name: /^Start from/ }));
    await userEvent.click(await screen.findByRole("option", { name: "GitHub" }));
    expect(screen.getByLabelText(/^Name/)).toHaveValue("github");
    expect(screen.getByLabelText(/^URL/)).toHaveValue("https://api.githubcopilot.com/mcp/");
    expect(screen.getByRole("radio", { name: /Each person's own sign-in/ })).toBeChecked();
    // GitHub takes no self-registration: the operator's own client's fields are open.
    expect(screen.getByLabelText(/^Client ID/)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "GitHub's MCP docs" })).toHaveAttribute("href", "https://github.com/github/github-mcp-server");
    expect(fake.register).not.toHaveBeenCalled();

    const name = screen.getByLabelText(/^Name/);
    await userEvent.clear(name);
    await userEvent.type(name, "gh");
    await userEvent.type(screen.getByLabelText(/^Client ID/), "Iv1.abc");
    await userEvent.type(screen.getByLabelText(/^Client secret/), "s3cret");
    await userEvent.click(screen.getByRole("button", { name: "Add server" }));
    await waitFor(() =>
      expect(fake.register).toHaveBeenCalledWith({ name: "gh", url: "https://api.githubcopilot.com/mcp/", auth: "oauth", oauth: { client_id: "Iv1.abc", client_secret: "s3cret" } }),
    );
    expect(fake.register).toHaveBeenCalledTimes(1);
  });





});
