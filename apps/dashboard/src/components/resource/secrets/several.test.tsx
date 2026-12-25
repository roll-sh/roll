import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Project, Secret } from "./data";
import { Picked } from "./several";

const row = (path: string) => ({ key: "A", path, type: "shared", source: { kind: "own" }, version: 3, tags: [] });
const api = vi.hoisted(() => ({ secrets: vi.fn(), batch: vi.fn(async () => ({ change: { seq: 7 } })) }));
const confirm = vi.hoisted(() => vi.fn());
const askWhere = vi.hoisted(() => vi.fn());
vi.mock("./approvers", async (all) => ({ ...(await all<typeof import("./approvers")>()), useWaitsFor: () => () => undefined, useWhoCould: () => () => undefined }));
vi.mock("./data", async (all) => ({ ...(await all<typeof import("./data")>()), useApi: () => api }));
vi.mock("./came", () => ({ useCame: () => ({ name: () => "" }) }));
vi.mock("../address", () => ({ usePageAddress: () => ({ asked: {}, go: () => {} }) }));
vi.mock("@/components/secrets/people", () => ({ usePeople: () => ({}) }));
vi.mock("@/components/confirm-dialog", () => ({ confirmAction: confirm }));
vi.mock("./where", async (all) => ({ ...(await all<typeof import("./where")>()), askWhere }));

it("moves nothing onto a secret of the same name before somebody said to replace it", async () => {
  api.secrets.mockImplementation(async (_env: string, path: string) => [row(path)]);
  const secret = (path: string) => ({ id: `${path}/A`.replace("//", "/"), key: "A", path, cells: { staging: { source: "own", version: 3 } } }) as unknown as Secret;
  const staging = { slug: "staging", name: "Staging", position: 0 };
  const of = { envs: [staging], mine: [staging], folders: ["/payments"], secrets: [secret("/"), secret("/payments")], opens: () => true, may: () => true, changed: () => {} } as unknown as Project;
  const clear = vi.fn();
  render(<Picked of={of} project={{ id: "prj_1", name: "shop", description: "", icon: null, created_at: 0, resources: [] }} can={{ manage: true } as Parameters<typeof Picked>[0]["can"]} list={[of.secrets[0]]} clear={clear} />);
  fireEvent.click(screen.getByText("Move"));
  fireEvent.change(screen.getByLabelText("Folder"), { target: { value: "payments" } });

  confirm.mockResolvedValueOnce(false);
  fireEvent.click(screen.getByText("Move 1"));
  await waitFor(() => expect(confirm).toHaveBeenCalledWith(expect.stringContaining("Replace A in payments?"), expect.objectContaining({ action: "Replace and move" })));
  await new Promise((r) => setTimeout(r));
  expect(api.batch).not.toHaveBeenCalled();
  // What was picked is still there to go on with.
  expect(clear).not.toHaveBeenCalled();

  confirm.mockResolvedValueOnce(true);
  fireEvent.click(screen.getByText("Move 1"));
  await waitFor(() => expect(clear).toHaveBeenCalled());
  expect(api.batch).toHaveBeenCalledWith("staging", expect.objectContaining({ ops: [{ op: "move", key: "A", path: "/", to: "/payments", if_version: 3, replace: true }] }));
});

it("deletes several only where that was said, as they were read, and never somebody's own value or one that's kept elsewhere", async () => {
  const at = { source: { kind: "own" }, type: "shared", path: "/", tags: [] };
  api.secrets.mockImplementation(async (env: string) => [{ ...at, key: "A", version: env === "staging" ? 3 : 8 }, { ...at, key: "A", version: 5, type: "personal" }, { ...at, key: "B", version: 4 }, { ...at, key: "C", version: 2, source: { kind: "import" } }, { ...at, key: "NOT_PICKED", version: 1 }]);
  api.batch.mockClear();
  const envs = [
    { slug: "staging", name: "Staging", position: 0 },
    { slug: "production", name: "Production", position: 1, protected: true },
  ];
  const cell = { source: "own", version: 1 };
  const secrets = ["A", "B", "C"].map((key) => ({ id: `/${key}`, key, path: "/", cells: { staging: cell, production: cell } })) as unknown as Secret[];
  const of = { envs, mine: envs, folders: [], secrets, opens: () => true, may: () => true, changed: () => {} } as unknown as Project;
  const clear = vi.fn();
  render(<Picked of={of} project={{ id: "prj_1", name: "shop", description: "", icon: null, created_at: 0, resources: [] }} can={{ manage: true } as Parameters<typeof Picked>[0]["can"]} list={secrets} clear={clear} />);
  const remove = async () => {
    fireEvent.click(screen.getByRole("button", { name: "More for the ones you picked" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Delete" }));
  };

  askWhere.mockResolvedValueOnce(undefined);
  await remove();
  await waitFor(() => expect(askWhere).toHaveBeenCalledOnce());
  await new Promise((r) => setTimeout(r));
  expect(api.batch).not.toHaveBeenCalled();

  askWhere.mockResolvedValueOnce(["staging"]);
  await remove();
  await waitFor(() => expect(clear).toHaveBeenCalled());
  expect(api.batch).toHaveBeenCalledExactlyOnceWith("staging", expect.objectContaining({ ops: [{ op: "delete", key: "A", path: "/", if_version: 3 }, { op: "delete", key: "B", path: "/", if_version: 4 }] }));
});
