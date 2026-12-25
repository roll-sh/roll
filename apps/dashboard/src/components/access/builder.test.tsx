import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { describe, expect, it, vi } from "vitest";
import type { Catalog, Rule } from "@/lib/access-api";
import { Builder } from "./builder";

vi.mock("@/lib/workspace-resources", () => ({
  loadInventory: async () => ({ views: new Map(), kinds: new Set() }),
  resourcesByProduct: () => ({ postgres: [{ id: "prj_billing", name: "billing" }, { id: "prj_logs", name: "logs" }], search: [{ id: "cl_1", name: "events" }] }),
}));
vi.mock("@/lib/access-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/access-api")>()),
  accessApi: { searchIndices: async () => [{ index: "logs-2025" }, { index: ".internal" }], encryptionKeys: async () => [{ name: "webhooks" }] },
}));
vi.mock("@/lib/workspace-store", () => ({ useWorkspace: () => ({ projects: [{ id: "prj_shop", name: "shop" }] }) }));
vi.mock("@/lib/mcp-gateway-api", () => ({
  gatewayApi: { upstreams: async () => [{ id: "mcpu_1", name: "tracker", tools: [{ name: "search", listed_as: "tracker__search", action: "read" }, { name: "create_issue", listed_as: "tracker__create_issue", action: "write", resource_arg: "repo" }] }] },
}));

/**
 * The permission builder: ticking a product's resources by name narrows that product's rule to
 * them, and the summary says what the token can do with their names.
 */

const catalog: Catalog = { products: ["postgres", "mcp", "redis", "search", "secrets"], actions: [], presets: [
  { id: "project", name: "This project only", description: "Works in one project.", needs_project: true, rules: [{ product: "*", resources: "project", actions: { read: "allow" } }] },
], routes: [], operator_only: [], api_url: "" };

function Harness({ onRules, start = [{ product: "postgres", resources: "*", actions: { read: "allow" } }] }: { onRules: (r: Rule[]) => void; start?: Rule[] }) {
  const [rules, setRules] = useState<Rule[]>(start);
  return (
    <Builder
      catalog={catalog}
      rules={rules}
      onChange={(r) => {
        setRules(r);
        onRules(r);
      }}
    />
  );
}

describe("the builder", () => {
  it("allows nothing with a project's preset until a project is picked, or every project", async () => {
    const seen: Rule[][] = [];
    render(<Harness onRules={(r) => seen.push(r)} />);
    await userEvent.click(screen.getByRole("button", { name: /This project only/ }));
    expect(seen.at(-1)).toEqual([]);
    await userEvent.selectOptions(screen.getByLabelText("Which project?"), "shop");
    expect(seen.at(-1)).toEqual([{ product: "*", resources: [{ project: "prj_shop" }], actions: { read: "allow" } }]);
    await userEvent.selectOptions(screen.getByLabelText("Where"), "");
    await userEvent.click(screen.getByRole("button", { name: /This project only/ }));
    await userEvent.selectOptions(screen.getByLabelText("Which project?"), "*");
    expect(seen.at(-1)).toEqual([{ product: "*", resources: "*", actions: { read: "allow" } }]);
  });

  it("narrows a product to the resources ticked by name", async () => {
    const seen: Rule[][] = [];
    render(<Harness onRules={(r) => seen.push(r)} />);
    await userEvent.click(screen.getByRole("button", { name: "all" }));
    await userEvent.click(await screen.findByRole("checkbox", { name: /billing/ }));
    await waitFor(() => expect(seen.at(-1)).toEqual([{ product: "postgres", resources: [{ id: "prj_billing" }], actions: { read: "allow" } }]));
    expect(screen.getByText(/Postgres · read · billing/)).toBeTruthy();
    expect(screen.getByText("Anything else is refused.")).toBeTruthy();
    // A product without rules of its own is a pick away.
    expect(screen.queryByRole("button", { name: "Redis read: off" })).toBeNull();
    await userEvent.selectOptions(screen.getByRole("combobox", { name: "Set one product apart" }), "redis");
    await userEvent.click(screen.getByRole("button", { name: "Redis read: off" }));
    await waitFor(() => expect(seen.at(-1)).toContainEqual({ product: "redis", resources: "*", actions: { read: "allow" } }));
  });

  it("narrows search to some indices of a cluster, ticked by name", async () => {
    const seen: Rule[][] = [];
    render(<Harness onRules={(r) => seen.push(r)} start={[{ product: "search", resources: "*", actions: { read: "allow" } }]} />);
    await userEvent.click(screen.getByRole("button", { name: "all" }));
    await userEvent.click(await screen.findByRole("button", { name: /Only some indices of events/ }));
    expect(screen.queryByText(".internal")).toBeNull();
    await userEvent.click(await screen.findByRole("checkbox", { name: "events index logs-2025" }));
    await waitFor(() => expect(seen.at(-1)).toEqual([{ product: "search", resources: [{ id: "cl_1", index: "logs-2025" }], actions: { read: "allow" } }]));
    expect(screen.getByText(/Search · read · events indices logs-2025/)).toBeTruthy();
  });

  it("narrows secrets to one encryption key of a project, so signing needn't be write on the project", async () => {
    const seen: Rule[][] = [];
    render(<Harness onRules={(r) => seen.push(r)} start={[{ product: "secrets", resources: "*", actions: { write: "allow" } }]} />);
    await userEvent.click(screen.getByRole("button", { name: "all" }));
    await userEvent.click(await screen.findByRole("button", { name: /Only some encryption keys of shop/ }));
    await userEvent.click(await screen.findByRole("checkbox", { name: "shop key webhooks" }));
    await waitFor(() => expect(seen.at(-1)).toEqual([{ product: "secrets", resources: [{ id: "prj_shop", index: "webhooks" }], actions: { write: "allow" } }]));
  });

  it("narrows an MCP server to some of its pinned tools", async () => {
    const seen: Rule[][] = [];
    render(<Harness onRules={(r) => seen.push(r)} start={[{ product: "mcp", resources: "*", actions: { read: "allow" } }]} />);
    await userEvent.click(screen.getByRole("button", { name: "all" }));
    await userEvent.click(await screen.findByRole("button", { name: /Only some tools of tracker/ }));
    await userEvent.click(await screen.findByRole("checkbox", { name: "tracker tool search" }));
    await waitFor(() => expect(seen.at(-1)).toEqual([{ product: "mcp", resources: [{ id: "mcpu_1", index: "search" }], actions: { read: "allow" } }]));
    expect(screen.getByText(/MCP servers · read · tracker tools search/)).toBeTruthy();
    // A tool the operator gave a resource argument takes the values it may be called for.
    await userEvent.type(screen.getByLabelText("tracker create_issue repo values"), "acme/site{Enter}");
    await waitFor(() => expect(seen.at(-1)?.[0].resources).toEqual([{ id: "mcpu_1", index: "search" }, { id: "mcpu_1", index: "create_issue:acme/site" }]));
  });
});
