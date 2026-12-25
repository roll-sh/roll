import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Identity } from "@/lib/secrets-api";
import { NewKey, ServerKey, type Letting } from "./let-in";

const api = vi.hoisted(() => ({ createBootstrap: vi.fn(async () => ({ secret: "example-bootstrap" })), createToken: vi.fn(async () => ({ token: "example-key" })) }));
const copy = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("./data", async (all) => ({ ...(await all<typeof import("./data")>()), useApi: () => api }));
vi.mock("@/lib/clipboard", async (all) => ({ ...(await all<typeof import("@/lib/clipboard")>()), copySecret: copy }));

it("gives the line for one server once: it's gone when that's closed, and never on screen", async () => {
  const at = { project: { id: "prj_1", name: "shop" } } as Parameters<typeof ServerKey>[0]["at"];
  const show = () => render(<ServerKey of={{ id: "idn_1", name: "web" } as Identity} at={at} />);
  const { unmount } = show();
  fireEvent.click(screen.getByText("Make a key for one server"));
  fireEvent.click(await screen.findByText("Copy"));
  await screen.findByText("Copied");
  expect(copy).toHaveBeenCalledWith("ROLL_BOOTSTRAP_TOKEN=example-bootstrap");
  expect(document.body.innerHTML).not.toContain("example-bootstrap");
  unmount();

  show();
  expect(screen.queryByText(/^Cop/)).toBeNull();
  expect(screen.getByText("Make a key for one server")).toBeTruthy();
  expect(api.createBootstrap).toHaveBeenCalledTimes(1);
});

it("a key for one server says from where it works and for how long", async () => {
  api.createBootstrap.mockClear();
  render(<ServerKey of={{ id: "idn_1", name: "web" } as Identity} at={{ project: { id: "prj_1", name: "shop" } } as Letting} />);
  fireEvent.click(screen.getByText("From where and how long"));
  fireEvent.change(screen.getByLabelText("Only from"), { target: { value: "198.51.100.7/32" } });
  fireEvent.click(screen.getByText("Make a key for one server"));
  await screen.findByText(/from 198\.51\.100\.7\/32, within 10 minutes/);
  expect(api.createBootstrap).toHaveBeenCalledWith("idn_1", { minutes: 10, credential_hours: 24, allowed_ips: ["198.51.100.7/32"] });
});

it("a key can be narrowed while it's made: environments, folders, single secrets and addresses", async () => {
  const envs = ["development", "staging"].map((slug) => ({ slug, name: slug[0].toUpperCase() + slug.slice(1) }));
  render(<NewKey called="CI" at={{ project: { id: "prj_1", name: "shop" }, can: { manage: true }, of: { envs, folders: [] }, env: "development", path: "/" } as unknown as Letting} />);
  fireEvent.click(screen.getByText("More"));
  fireEvent.click(screen.getByText("Staging"));
  for (const [name, value] of [["Folders", "payments"], ["Only these secrets", "STRIPE_KEY"], ["Only from", "198.51.100.0/24"]]) fireEvent.change(screen.getByLabelText(name), { target: { value } });
  fireEvent.click(screen.getByText("Make a key for 2 environments"));
  await waitFor(() => expect(api.createToken).toHaveBeenCalledWith({ name: "CI", environments: ["development", "staging"], paths: ["/payments"], only_keys: ["STRIPE_KEY"], actions: ["read", "reveal"], allowed_ips: ["198.51.100.0/24"], ttl_days: 90 }));
});
