import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import type { DomainPolicy, NetworkPolicy } from "@/lib/accounts-api";

/** What the server has. Somebody else changes it while the page is open. */
const server = vi.hoisted(() => ({ networks: { on: false, networks: [] as string[] }, domains: { domains: [] as string[], open: false, beta: false } }));
vi.mock("@/lib/accounts-api", async (orig) => {
  const real = await orig<typeof import("@/lib/accounts-api")>();
  return {
    ...real,
    accountsApi: {
      ...real.accountsApi,
      networkPolicy: async () => server.networks,
      setNetworkPolicy: async (p: NetworkPolicy) => (server.networks = p),
      domainPolicy: async () => server.domains,
      setDomainPolicy: async (p: DomainPolicy) => (server.domains = { beta: false, ...p }),
    },
  };
});
const { Networks } = await import("./account");
const { WhoCanSignIn } = await import("./people");

beforeEach(() => vi.spyOn(window, "confirm").mockReturnValue(true));

/** A network somebody took out since the page was opened stays out, and Undo takes back only what I did. */
it("saves only my change to the allowed networks", async () => {
  server.networks = { on: false, networks: ["10.0.0.0/8", "192.0.2.0/24"] };
  render(<Networks />);
  const box = await screen.findByRole("textbox");
  server.networks = { on: false, networks: ["10.0.0.0/8"] };
  await userEvent.type(box, "\n203.0.113.0/24");
  await userEvent.click(screen.getByRole("button", { name: "Save the list" }));
  await screen.findByText(/^Saved/);
  expect(server.networks.networks).toEqual(["10.0.0.0/8", "203.0.113.0/24"]);
  server.networks = { on: false, networks: [...server.networks.networks, "198.51.100.0/24"] };
  await userEvent.click(screen.getByRole("button", { name: "Undo" }));
  await vi.waitFor(() => expect(server.networks.networks).toEqual(["10.0.0.0/8", "198.51.100.0/24"]));
});

it("turns the networks on without what's typed and not saved", async () => {
  server.networks = { on: false, networks: ["10.0.0.0/8"] };
  render(<Networks />);
  await userEvent.type(await screen.findByRole("textbox"), "\n203.0.113.0/24");
  await userEvent.click(screen.getByRole("checkbox"));
  await vi.waitFor(() => expect(server.networks).toEqual({ on: true, networks: ["10.0.0.0/8"] }));
  expect(screen.getByRole("textbox")).toHaveValue("10.0.0.0/8\n203.0.113.0/24");
});

it("saves only my change to who can sign in", async () => {
  const policy = { domains: ["roll.sh", "old.test"], open: true, beta: false };
  render(<WhoCanSignIn policy={policy} users={[]} mine="ada@roll.sh" onSaved={() => {}} />);
  server.domains = { domains: ["roll.sh"], open: false, beta: false };
  const box = screen.getByRole("textbox");
  await userEvent.type(box, ", new.test");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  await vi.waitFor(() => expect(server.domains).toEqual({ domains: ["roll.sh", "new.test"], open: false, beta: false }));
});
