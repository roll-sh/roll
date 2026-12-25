import { fireEvent, render, screen } from "@testing-library/react";
import { createRef } from "react";
import { expect, it, vi } from "vitest";
import type { Project } from "./data";
import { List } from "./list";

vi.mock("../address", async (all) => ({ ...(await all<typeof import("../address")>()), usePageAddress: () => ({ asked: {}, go: () => {} }) }));
vi.mock("./came", async (all) => ({ ...(await all<typeof import("./came")>()), useCame: () => ({ name: () => "", mark: () => null }) }));
vi.mock("./who", async (all) => ({ ...(await all<typeof import("./who")>()), useWho: () => (id: string) => id }));
vi.mock("./used", async (all) => ({ ...(await all<typeof import("./used")>()), useServices: () => ({ value: [] }) }));

const envs = [{ slug: "production", name: "Production" }];
const cells = { production: { source: "own", version: 1, updated_at: 1, fp: "a" } };
const show = (over: object) => {
  const of = { envs, mine: envs, opens: () => true, may: () => true, health: {}, grids: {}, secrets: [{ id: "/TOP", key: "TOP", path: "/", cells }], folders: ["/payments"], look: (f: string) => (f === "/" ? "open" : undefined), half: true, open: vi.fn(), ...over } as unknown as Project;
  render(<List room={{ of, project: { id: "prj_1", name: "shop", description: "", icon: null, created_at: 0, resources: [] }, can: { manage: true } as never }} find={createRef()} pick={() => {}} escape={{ current: null }} />);
  return of;
};

it("a folder that wasn't read is read when it's opened, isn't called empty, and can't be deleted", async () => {
  const of = show({});
  expect(screen.queryByText("Empty")).toBeNull();
  expect(of.open).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText("payments"));
  expect(of.open).toHaveBeenCalledWith("/payments");
  expect(screen.queryByText("Empty")).toBeNull();
  fireEvent.click(screen.getByLabelText("More for payments"));
  expect(await screen.findByText("Approval and sharing")).toBeTruthy();
  expect(screen.queryByText("Delete it and what's in it")).toBeNull();
});
