import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Can } from "../page";
import { Add } from "./add";
import type { Project } from "./data";

const api = vi.hoisted(() => ({ batch: vi.fn(async () => ({ change: { seq: 7 } })) }));
vi.mock("./approvers", async (all) => ({ ...(await all<typeof import("./approvers")>()), useWaitsFor: () => () => undefined, useWhoCould: () => () => undefined }));
vi.mock("./data", async (all) => ({ ...(await all<typeof import("./data")>()), useApi: () => api, useRequired: () => ({}) }));
vi.mock("./came", () => ({ useCame: () => ({ name: () => "" }) }));
vi.mock("./used", async (all) => ({ ...(await all<typeof import("./used")>()), useServices: () => ({}) }));
vi.mock("../address", async (all) => ({ ...(await all<typeof import("../address")>()), usePageAddress: () => ({ asked: { env: "staging" }, go: () => {} }) }));

it("a pasted .env leaves what's there already unless it's ticked, and is one change", async () => {
  const staging = { slug: "staging", name: "Staging", position: 0 };
  const of = { envs: [staging], mine: [staging], folders: [], opens: () => true, may: () => true, changed: () => {}, secrets: [{ id: "/THERE", key: "THERE", path: "/", cells: { staging: { source: "own", version: 3 } } }] } as unknown as Project;
  const close = vi.fn();
  const show = () => render(<Add of={of} project={{ id: "prj_1", name: "shop", resources: [] } as unknown as WorkspaceProject} can={{ manage: true, change: true } as Can} text={"THERE=example-a\nNEW_ONE=example-b\nNEW_TWO=example-c"} setText={() => {}} close={close} />);
  const two = ["NEW_ONE", "NEW_TWO"].map((key, i) => ({ op: "set", key, value: ["example-b", "example-c"][i], if_version: 0 }));
  const { unmount } = show();
  expect(screen.getByLabelText<HTMLInputElement>("THERE").checked).toBe(false);
  fireEvent.click(screen.getByText("Save 2"));
  await waitFor(() => expect(close).toHaveBeenCalledTimes(1));
  expect(api.batch).toHaveBeenCalledTimes(1);
  expect(api.batch).toHaveBeenLastCalledWith("staging", expect.objectContaining({ ops: two }));
  unmount();

  show();
  fireEvent.click(screen.getByLabelText("THERE"));
  fireEvent.click(screen.getByText("Save 3"));
  await waitFor(() => expect(close).toHaveBeenCalledTimes(2));
  expect(api.batch).toHaveBeenCalledTimes(2);
  // Not over a version nobody saw.
  expect(api.batch).toHaveBeenLastCalledWith("staging", expect.objectContaining({ ops: [{ op: "set", key: "THERE", value: "example-a", if_version: 3 }, ...two] }));
});
