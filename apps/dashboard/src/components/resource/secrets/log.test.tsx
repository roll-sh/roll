import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { Log } from "./log";

const asked = vi.hoisted(() => ({ now: {} as Record<string, string> }));
const read = vi.hoisted(() => vi.fn());
vi.mock("../address", async (all) => ({ ...(await all<typeof import("../address")>()), usePageAddress: () => ({ asked: asked.now, go: () => {} }) }));
vi.mock("./data", async (all) => ({ ...(await all<typeof import("./data")>()), read }));
vi.mock("./who", () => ({ useSomebody: () => (id: string) => ({ is: "person", name: id }) }));
vi.mock("./used", () => ({ useServices: () => ({ value: [] }) }));

const line = (id: number, action: string, key: string) => ({ id, at: Date.now() - (1000 - id) * 1000, actor: "usr_1", action, environment: "production", path: "/", keys: [key], summary: "", ip: null });
const show = (lines: ReturnType<typeof line>[]) => {
  read.mockImplementation(async (path: string) => (path.includes("/verify") ? {} : lines));
  render(<Log {...({ of: { envs: [], secrets: [], changed() {} }, project: { id: `prj_${lines.length}`, name: "shop" }, can: {} } as unknown as Parameters<typeof Log>[0])} />);
};

it("who saw values is found among all the lines", async () => {
  asked.now = { show: "seen" };
  show([line(3, "secrets.write", "CHANGED"), line(2, "secrets.reveal", "OPENED"), line(1, "project.backup", "KEPT")]);
  await screen.findByText("OPENED");
  expect(screen.queryByText("CHANGED")).toBeNull();
  for (const [path] of read.mock.calls) expect(path).not.toContain("action=");
});

it("says how far it looked while there's more before", async () => {
  asked.now = { show: "seen" };
  show(Array.from({ length: 500 }, (_, i) => line(500 - i, "secrets.write", "CHANGED")));
  await screen.findByText("Nothing like that in the last 500 lines");
  expect(screen.getByText("Show older")).toBeTruthy();
  expect(screen.queryByText("Nothing like that happened")).toBeNull();
});
