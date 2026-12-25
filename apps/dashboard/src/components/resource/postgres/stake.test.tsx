import { act, renderHook } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type * as Api from "@/lib/roll-api";
import { api, type Branch, type Project } from "@/lib/roll-api";
import { momentAt } from "../trace";
import { useBranches } from "./data";

const { ask, answer } = vi.hoisted(() => ({ ask: vi.fn(), answer: vi.fn() }));
vi.mock("@/lib/roll-api", async (orig) => ({ ...(await orig<typeof Api>()), callQuiet: answer }));
vi.mock("@/components/confirm-dialog", () => ({ confirmAction: ask }));
vi.mock("@/components/mark-state", () => ({ useMarkBusy: () => {} }));
vi.mock("../address", () => ({ asksFor: () => () => false, usePageAddress: () => ({ asked: {}, go: () => {} }) }));

const now = Math.floor(Date.now() / 1000);
const branch = (name: string, connections: number, more = {}) => ({ id: `br_${name}`, name, parent_id: null, endpoint: { id: `ep_${name}`, state: "running", connections }, ...more }) as Branch;
const main = branch("main", 3);
const dev = branch("dev", 0, { parent_id: "br_main" });
const db = { id: "prj_1", name: "shop", branches: [main, dev] } as Project;

it("says what's lost with a branch, who uses it and who is cut off, and asks for main's name", async () => {
  answer.mockImplementation(async (path: string) => {
    if (path.includes("/numbers")) return { from: now - 3600, to: now, step_s: 60, awake: Array(60).fill(1), series: { rows_changed: Array(60).fill(2), pooled_clients: Array(60).fill(0) } };
    if (path.endsWith("/environments")) return [{ name: "staging", active: null, data: { branches: [{ kind: "postgres", ref: "prj_1", branch: "br_dev" }] } }];
    return { name: "web" };
  });
  vi.spyOn(api, "history").mockResolvedValue({ start: now - 60, end: now, retention_s: 86_400 });
  const gone = [vi.spyOn(api, "restore"), vi.spyOn(api, "reset"), vi.spyOn(api, "deleteBranch")];
  ask.mockResolvedValue(false);
  const { result } = renderHook(() => useBranches("prj_1", db, async () => {}, { usedBy: [{ name: "web" }, { name: "jobs" }], services: ["svc_web"] }));

  await act(() => result.current!.restore(main, now - 600));
  expect(ask).toHaveBeenLastCalledWith(
    `Restore main to ${momentAt(now - 600)}? Everything written in the last 10 minutes is taken back, whoever wrote it: about 1,200 rows. web and jobs use it. 3 connections are closed. What it holds now is kept as a branch, and its connection string stays the same.`,
    { action: "Restore main", danger: true, word: "main" },
  );
  await act(() => result.current!.remove(dev));
  expect(ask).toHaveBeenLastCalledWith("Delete dev? Everything written on dev itself goes with it: about 120 rows. web's staging uses it. That can't be undone.");

  // Nobody counted: no number, and never a none.
  answer.mockRejectedValue(new Error("The server didn't answer"));
  await act(() => result.current!.reset(dev));
  expect(ask).toHaveBeenLastCalledWith("Reset dev to main? Everything written on dev itself is gone. Whoever is connected is cut off. Its connection string stays the same.", { danger: true });
  for (const never of gone) expect(never).not.toHaveBeenCalled();
});
