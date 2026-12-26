import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { NewSync, Sync, SyncKind } from "@/lib/secrets-api";
import { unfinished } from "@/lib/whose-tab";
import { Here, type Address } from "../address";
import type { Project } from "./data";
import type { Room } from "./several";
import { Sending } from "./sync-form";

const api = vi.hoisted(() => ({ batch: vi.fn(), createSync: vi.fn(), editSync: vi.fn(), previewSync: vi.fn() }));
vi.mock("./approvers", async (all) => ({ ...(await all<typeof import("./approvers")>()), useWaitsFor: () => () => undefined, useWhoCould: () => () => undefined }));
vi.mock("./data", async (all) => ({ ...(await all<typeof import("./data")>()), useApi: () => api }));

const env = { slug: "production", name: "Production", position: 0, kind: "standard" };
const at = (cell: object) => ({ id: "/VERCEL_TOKEN", key: "VERCEL_TOKEN", path: "/", required: false, cells: { production: { version: 3, ...cell } } });
const room = (cell: object) => ({ of: { envs: [env], folders: [], secrets: [at(cell)], resources: [], changed: () => {} } as unknown as Project, project: { id: "prj_1", name: "shop", resources: [] } }) as unknown as Room;
const field = (name: string, placeholder: string) => ({ name, label: name, required: true, placeholder });
const kind: SyncKind = { kind: "vercel", label: "Vercel", values: true, signed: false, certificate: false, fields: [field("project", "shop-web"), field("target", ""), field("token_key", "VERCEL_TOKEN")] };

beforeEach(() => {
  vi.clearAllMocks();
  api.batch.mockResolvedValue({ change: { seq: 1 } });
  api.createSync.mockImplementation(async (s: NewSync) => ({ ...s, id: "syn_2" }));
  api.previewSync.mockResolvedValue({ names: [], missing_credentials: [], unknown_keys: [] });
});

it.each([
  ["one of its own", { source: "own" }],
  ["one that comes from elsewhere", { source: "own", reference: true }],
  ["one it takes from another environment", { source: "base" }],
])("a new token for a second sync leaves %s as it is", async (_, cell) => {
  render(
    <Here value={{ address: { came: true, href: () => "/p", visit: () => {} } as unknown as Address, search: "" }}>
      <Sending room={room(cell)} kind={kind} kinds={[]} back={() => {}} done={() => {}} />
    </Here>,
  );
  const from = screen.queryByLabelText("Its token, from");
  if (from) {
    fireEvent.click(from);
    fireEvent.click(await screen.findByText("A new one"));
  }
  fireEvent.change(screen.getByLabelText("Its token"), { target: { value: "example-second" } });
  expect(screen.getByLabelText("Kept here as")).toHaveProperty("value", "VERCEL_TOKEN_2");
  fireEvent.change(screen.getByLabelText("Kept here as"), { target: { value: "VERCEL_TOKEN" } });
  fireEvent.change(screen.getByLabelText("Project"), { target: { value: "acme-docs" } });
  fireEvent.click(screen.getByText("Start sending"));
  expect(screen.getByRole("alert").textContent).toBe("There's one with that name already");
  expect(api.batch).not.toHaveBeenCalled();
  expect(unfinished()).toBe(true);

  fireEvent.change(screen.getByLabelText("Kept here as"), { target: { value: "VERCEL_TOKEN_2" } });
  fireEvent.click(screen.getByText("Start sending"));
  await waitFor(() => expect(api.createSync).toHaveBeenCalled());
  expect(api.batch.mock.calls[0][1].ops).toEqual([{ op: "set", key: "VERCEL_TOKEN_2", value: "example-second", if_version: 0 }]);
  expect(api.createSync.mock.calls[0][0].target).toMatchObject({ project: "acme-docs", token_key: "VERCEL_TOKEN_2" });
  await waitFor(() => expect(unfinished()).toBe(false));
});

it("changing one leaves it where it is, and keeps what wasn't touched", async () => {
  const sync = { id: "syn_1", environment: "production", path: "/", kind: "vercel", target: { project: "shop-web", target: "production", token_key: "VERCEL_TOKEN" }, keys: ["DATABASE_URL"], prefix: "SHOP_", keep_removed: true } as unknown as Sync;
  api.editSync.mockResolvedValue(sync);
  const done = vi.fn();
  render(
    <Here value={{ address: { came: true, href: () => "/p", visit: () => {} } as unknown as Address, search: "" }}>
      <Sending room={room({ source: "own" })} kind={kind} kinds={[]} editing={sync} back={() => {}} done={done} />
    </Here>,
  );
  for (const where of ["Environment", "Folder"]) expect(screen.queryByLabelText(where)).toBeNull();
  fireEvent.change(screen.getByLabelText("Project"), { target: { value: "acme-docs" } });
  fireEvent.click(screen.getByText("Save and send"));
  await waitFor(() => expect(done).toHaveBeenCalled());
  expect(api.editSync).toHaveBeenCalledWith("syn_1", { target: { project: "acme-docs", target: "production", token_key: "VERCEL_TOKEN" }, keys: ["DATABASE_URL"], prefix: "SHOP_", template: undefined, keep_removed: true });
  for (const other of [api.createSync, api.batch]) expect(other).not.toHaveBeenCalled();
});
