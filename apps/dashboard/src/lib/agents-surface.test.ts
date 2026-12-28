import { createMemoryHistory } from "@tanstack/react-router";
import { describe, expect, it, vi } from "vitest";
import { isNewAgentKey, newAgentHint } from "./agents-surface";

it("a reload opens the page it was on: the view kept in the history is read as this module loads", async () => {
  const view = { kind: "needs" } as const;
  const history = createMemoryHistory({ initialEntries: ["/dashboard/agents"] });
  history.push("/dashboard/agents/needs?demo", { agentsView: view });
  vi.resetModules();
  vi.doMock("./browser-history", () => ({ browserHistory: history }));
  const { agentsSurface } = await import("./agents-surface");
  expect(agentsSurface.get()).toMatchObject({ open: true, view, page: view });
  vi.doUnmock("./browser-history");
});

it("a conversation reloaded still closes to the page it was opened from; one opened from elsewhere doesn't", async () => {
  const history = createMemoryHistory({ initialEntries: ["/dashboard/agents/needs"] });
  const load = async () => {
    vi.resetModules();
    vi.doMock("./browser-history", () => ({ browserHistory: history }));
    return import("./agents-surface");
  };
  (await load()).setAgentsView({ kind: "thread", thread: "th_1" });
  const reloaded = await load();
  expect(reloaded.agentsSurface.get()).toMatchObject({ view: { thread: "th_1" }, page: { kind: "needs" } });
  expect(reloaded.openedFromPage()).toBe(true);
  history.push("/dashboard");
  reloaded.setAgentsView({ kind: "thread", thread: "th_1" });
  expect((await load()).openedFromPage()).toBe(false);
  vi.doUnmock("./browser-history");
});

describe("the new-agent shortcut", () => {
  it("is ⌘N on a Mac and Ctrl+Shift+O elsewhere, where Ctrl+N is the browser's new window", () => {
    expect(newAgentHint("MacIntel")).toBe("⌘N");
    expect(newAgentHint("iPhone")).toBe("⌘N");
    expect(newAgentHint("Win32")).toBe("Ctrl+Shift+O");
    expect(newAgentHint("Linux x86_64")).toBe("Ctrl+Shift+O");
    // The hint shown off a Mac is a binding that works there.
    expect(isNewAgentKey({ key: "O", ctrlKey: true, shiftKey: true, metaKey: false, altKey: false } as KeyboardEvent)).toBe(true);
  });
});
