import { act, renderHook } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { useAgents, useAgentsSaid } from "./agents";

let conn: object;
vi.mock("../agents/use-agents", () => ({ useHold: () => {}, useAgentsSnapshot: () => null }));
vi.mock("../agents/use-connection", () => ({ useAgentsConnection: () => conn, useDemoParam: () => false }));

it("agents that can't be read are said to be while they're asked for again, and ones that don't answer aren't waited for", () => {
  vi.useFakeTimers();
  const retry = vi.fn();
  const none = { client: null, services: null, error: null };
  const failed = () => ({ ...none, error: "Couldn't be read", retry });
  conn = none;
  const home = renderHook(() => useAgentsSaid().said);
  // The sidebar and each project have them too, and ask nothing more.
  const row = renderHook(() => useAgents());
  const now = (next: object) => ((conn = next), home.rerender(), row.rerender(), home.result.current);
  const wait = (ms: number) => (act(() => vi.advanceTimersByTime(ms)), home.result.current);
  expect([home.result.current, wait(15_000)]).toEqual(["coming", "lost"]);
  expect([now(failed()), wait(30_000), retry.mock.calls.length]).toEqual(["lost", "lost", 1]);
  expect([now(none), now(failed()), now({ ...none, need: "owner" }), now(none)]).toEqual(["lost", "lost", "here", "coming"]);
  vi.useRealTimers();
});
