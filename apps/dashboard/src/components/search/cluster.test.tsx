import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import type { SearchCluster, SearchInfo } from "@/lib/search-api";
import { formatTime, now, toLocalInput } from "../redis/shared";
import { SearchClusterPage } from "./cluster";

const navigate = vi.hoisted(() => vi.fn());
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<typeof import("@tanstack/react-router")>()), useNavigate: () => navigate }));
vi.mock("@/components/link", () => ({ Link: ({ href, children }: { href: string; children: ReactNode }) => <a href={href}>{children}</a> }));
vi.mock("../app-shell", () => ({
  AppShell: ({ actions, children }: { actions?: ReactNode; children: ReactNode }) => (
    <div>
      {actions}
      <main>{children}</main>
    </div>
  ),
}));

// The calls these flows make; anything else the settings tab loads (remotes, the audit log) stays pending.
const api = vi.hoisted(() => ({ info: vi.fn(), list: vi.fn(), deleted: vi.fn(), update: vi.fn(), remove: vi.fn(), rotatePassword: vi.fn(), reset: vi.fn() }));
vi.mock("@/lib/search-api", async (orig) => {
  const real = await orig<typeof import("@/lib/search-api")>();
  const searchApi = new Proxy(api, { get: (t, k) => (t as Record<string | symbol, unknown>)[k] ?? (() => new Promise(() => {})) });
  return { ...real, searchApi };
});

const info = {
  version: "9.5.5",
  opensearch_version: "3.9.0",
  region: "eu-central-1",
  history_retention_s: 86_400,
  history_max_s: 7 * 86_400,
  deleted_retention_s: 7 * 86_400,
} as unknown as SearchInfo;

let logs: SearchCluster;
let clusters: SearchCluster[];

beforeEach(() => {
  logs = {
    id: "sc_logs",
    name: "logs",
    host: "logs.search.test",
    region: "eu-central-1",
    flavor: "elasticsearch",
    url: "https://logs.search.test",
    username: "logs",
    status: { state: "asleep" },
    branches: [],
    created_at: 1_764_000_000,
    stored_bytes: 0,
    kept_bytes: 0,
    history_s: null,
    history_window_s: 86_400,
    idle_timeout_s: 900,
    max_in_flight: 64,
    max_body_mb: 100,
    destructive_requires_name: true,
    protected: false,
    ip_allowlist: [],
  } as unknown as SearchCluster;
  clusters = [logs];
  api.info.mockResolvedValue(info);
  api.list.mockImplementation(async () => [...clusters]);
  api.deleted.mockResolvedValue([]);
  window.location.hash = "#settings";
});

afterEach(() => {
  window.location.hash = "";
  vi.clearAllMocks();
});

const page = () =>
  render(
    <MarkStateProvider>
      <SearchClusterPage id="logs" />
    </MarkStateProvider>,
  );

it("lets only the networks listed reach the cluster, saved as typed with their descriptions, and shows a refusal", async () => {
  const user = userEvent.setup();
  api.update.mockImplementation(async (_id: string, patch: { ip_allowlist: { cidr: string; description?: string }[] }) => {
    if (patch.ip_allowlist.some((r) => r.cidr === "not-a-network")) throw new Error("ip_allowlist: not-a-network isn't an address or a CIDR");
    logs = { ...logs, ip_allowlist: patch.ip_allowlist.map((r) => ({ ...r, cidr: r.cidr.includes("/") ? r.cidr : `${r.cidr}/32` })) };
    clusters = [logs];
    return logs;
  });
  page();

  const panel = (await screen.findByRole("heading", { name: "Network access" })).closest("section") as HTMLElement;
  expect(panel).toHaveTextContent("Any address with valid credentials reaches the cluster's endpoint");
  const save = within(panel).getByRole("button", { name: "Save" });
  expect(save).toBeDisabled();

  const box = within(panel).getByRole("textbox", { name: "Allowed networks, one per line" });
  await user.click(box);
  await user.paste("not-a-network");
  await user.click(save);
  expect(await screen.findByText(/isn't an address or a CIDR/)).toBeInTheDocument();
  expect(panel).toHaveTextContent("Any address with valid credentials");

  await user.clear(box);
  await user.paste("203.0.113.7 my laptop\n10.0.0.0/8");
  await user.click(save);
  expect(api.update).toHaveBeenLastCalledWith("sc_logs", { ip_allowlist: [{ cidr: "203.0.113.7", description: "my laptop" }, { cidr: "10.0.0.0/8" }] });
  expect(await within(panel).findByText(/Only these 2 networks reach the cluster's endpoint/)).toBeInTheDocument();
  // What the API kept, canonical, is what the box shows now.
  expect(box).toHaveValue("203.0.113.7/32 my laptop\n10.0.0.0/8");
  expect(save).toBeDisabled();
});

it("deletes a cluster only once its name is typed, then goes to the Search page, where it can be restored", async () => {
  const user = userEvent.setup();
  api.remove.mockImplementation(async () => {
    clusters = [];
    return { deleted: "sc_logs", name: "logs" };
  });
  page();

  const panel = (await screen.findByRole("heading", { name: "Delete cluster" })).closest("section") as HTMLElement;
  expect(panel).toHaveTextContent("so it can be restored from the Search page");
  await user.click(within(panel).getByRole("button", { name: "Delete logs" }));
  const confirm = within(panel).getByRole("button", { name: "Delete cluster" });
  expect(confirm).toBeDisabled();
  await user.click(within(panel).getByRole("textbox"));
  await user.paste("log");
  expect(confirm).toBeDisabled();
  expect(api.remove).not.toHaveBeenCalled();

  await user.paste("s");
  await user.click(confirm);
  expect(api.remove).toHaveBeenCalledWith("sc_logs");
  await vi.waitFor(() => expect(navigate).toHaveBeenCalledWith({ href: "/dashboard/search" }));
});

it("rotates the password after a second click and shows the new one once, never the old", async () => {
  const user = userEvent.setup();
  const NEW = "pw-new-rotated-41c2";
  api.rotatePassword.mockImplementation(async () => ({ ...logs, password: NEW }));
  page();

  const panel = (await screen.findByRole("heading", { name: "Password" })).closest("section") as HTMLElement;
  await user.click(within(panel).getByRole("button", { name: "Rotate password" }));
  expect(api.rotatePassword).not.toHaveBeenCalled();
  await user.click(within(panel).getByRole("button", { name: "Rotate now" }));
  expect(api.rotatePassword).toHaveBeenCalledWith("sc_logs");

  const once = (await screen.findByRole("heading", { name: "New password for logs" })).closest("section") as HTMLElement;
  expect(once).toHaveTextContent("shown once");
  expect(once).not.toHaveTextContent(NEW);
  await user.click(within(once).getAllByRole("button", { name: "Reveal" })[0]);
  expect(once).toHaveTextContent(NEW);
  await user.click(within(once).getByRole("button", { name: "I've saved it" }));
  expect(document.body).not.toHaveTextContent(NEW);
});

it("restores the cluster to a moment inside its history once its name is typed, keeping an undo copy it can go back to", async () => {
  const user = userEvent.setup();
  const undo = { id: "sc_undo", name: "logs-undo-7f3a", expires_at: now() + 86_400 };
  api.reset.mockImplementation(async (_id: string, to: { at?: number; from?: string }) => ({ ...logs, reset: "applied", ...(to.at ? { undo } : {}) }));
  page();

  await user.click(await screen.findByRole("button", { name: "Restore to a moment" }));
  const dialog = await screen.findByRole("dialog", { name: "Restore logs to a moment" });
  expect(dialog).toHaveTextContent("kept in an undo copy");
  const moment = within(dialog).getByLabelText(/^Moment/);
  const name = within(dialog).getByRole("textbox");
  const restore = within(dialog).getByRole("button", { name: "Restore" });

  // Two days back is before the day of history it keeps: refused even with the name typed.
  fireEvent.change(moment, { target: { value: toLocalInput(now() - 2 * 86_400) } });
  expect(dialog).toHaveTextContent("Pick a moment inside the window");
  await user.click(name);
  await user.paste("logs");
  expect(restore).toBeDisabled();

  const at = now() - 3600;
  fireEvent.change(moment, { target: { value: toLocalInput(at) } });
  expect(dialog).not.toHaveTextContent("Pick a moment inside the window");
  await user.clear(name);
  await user.paste("log");
  expect(restore).toBeDisabled();
  await user.paste("s");
  await user.click(restore);
  expect(api.reset).toHaveBeenCalledTimes(1);
  expect(api.reset).toHaveBeenCalledWith("sc_logs", { at });

  const note = (await screen.findByRole("heading", { name: `Restored to ${formatTime(at)}` })).closest("section") as HTMLElement;
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(note).toHaveTextContent(`What was written after that is in logs-undo-7f3a until ${formatTime(undo.expires_at)}.`);
  expect(within(note).getByRole("link", { name: "logs-undo-7f3a" })).toHaveAttribute("href", "/dashboard/search/sc_undo");

  // Undoing puts back the copy's data, behind the name again.
  await user.click(within(note).getByRole("button", { name: "Undo" }));
  const back = within(note).getByRole("button", { name: "Undo restore" });
  expect(back).toBeDisabled();
  await user.click(within(note).getByRole("textbox"));
  await user.paste("logs");
  await user.click(back);
  expect(api.reset).toHaveBeenLastCalledWith("sc_logs", { from: "sc_undo" });
  expect(await within(note).findByText(/logs is back to the data in/)).toBeInTheDocument();
});
