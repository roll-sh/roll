import { renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { loadFirst, loadThen } from "@/lib/early";
import { useWarm } from "./on-demand";

afterEach(() => (vi.useRealTimers(), Reflect.deleteProperty(navigator, "connection")));

it("somebody who saves data gets no code they didn't ask for", async () => {
  vi.useFakeTimers();
  const connection = { saveData: true };
  Object.defineProperty(navigator, "connection", { value: connection, configurable: true });
  const load = vi.fn(async () => {});
  const views = [{ warm: () => void load() }];
  const visit = async () => {
    loadFirst(load);
    loadThen(load);
    renderHook(() => useWarm(views, true));
    await vi.advanceTimersByTimeAsync(10_000);
  };
  await visit();
  expect(load).not.toHaveBeenCalled();
  connection.saveData = false;
  await visit();
  expect(load).toHaveBeenCalledTimes(3);
});

it("the agents' code waits for a project's, and comes as well when that one doesn't", async () => {
  let fail = () => {};
  const agents = vi.fn(async () => {});
  loadFirst(() => new Promise((_, no) => (fail = () => no(new Error("the line dropped")))));
  loadThen(agents);
  await new Promise((r) => setTimeout(r));
  expect(agents).not.toHaveBeenCalled();
  fail();
  await vi.waitFor(() => expect(agents).toHaveBeenCalledOnce());
});
