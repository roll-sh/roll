import { renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { emptyData, type AgentsData } from "./agents-store";
import { DESKTOP_MARK, sidebarHidden, toggleSidebar } from "./desktop-frame";
import { osMark } from "./desktop-os";
import { useDesktop, type DeepLink, type RollDesktop } from "./desktop";
import { approval, machine, M1, thread } from "@/test/agents";

function dataWith(threads: ReturnType<typeof thread>[], requests: ReturnType<typeof approval>[]): AgentsData {
  const d = emptyData();
  return {
    ...d,
    machines: new Map([[M1, { cursor: 1, machine: M1, value: machine() }]]),
    threads: new Map(threads.map((t, i) => [t.id, { cursor: i + 2, machine: M1, value: t }])),
    requests: new Map(requests.map((r, i) => [r.id, { cursor: i + 10, machine: M1, value: r }])),
  };
}

describe("the desktop app's frame", () => {
  const html = document.documentElement;
  const mark = () => new Function(DESKTOP_MARK)();
  afterEach(() => {
    delete window.rollDesktop;
    for (const k of ["desktop", "window", "sidebar"]) delete html.dataset[k];
    localStorage.clear();
  });

  it("marks the visitor's computer for the download buttons, none on a phone or in the app itself", () => {
    const on = (userAgent: string) => {
      delete html.dataset.os;
      vi.stubGlobal("navigator", { userAgent, maxTouchPoints: 0 });
      new Function(osMark())();
      vi.unstubAllGlobals();
      return html.dataset.os;
    };
    const mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)";
    expect(on(mac)).toBe("mac");
    expect(on("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")).toBe("win");
    expect(on("Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X)")).toBeUndefined();
    window.rollDesktop = {} as RollDesktop;
    expect(on(mac)).toBeUndefined();
  });

  it("marks the document before the first paint, never in a browser, and a hidden sidebar stays hidden", () => {
    mark();
    expect(html.dataset.desktop).toBeUndefined();
    window.rollDesktop = { version: "0.1.0", platform: "darwin", window: "main", setStatus: vi.fn(), notify: vi.fn(), onDeepLink: () => () => {}, openAgents: vi.fn() };
    mark();
    expect({ ...html.dataset }).toEqual({ desktop: "mac", window: "main" });
    toggleSidebar();
    expect(sidebarHidden.get()).toBe(true);
    delete html.dataset.sidebar;
    mark();
    expect(sidebarHidden.get()).toBe(true);
    toggleSidebar();
    expect(sidebarHidden.get()).toBe(false);
  });
});

describe("useDesktop", () => {
  afterEach(() => {
    delete window.rollDesktop;
  });

  it("does nothing in a browser", () => {
    const focus = vi.fn();
    const { unmount } = renderHook(() => useDesktop(dataWith([thread({ status: "running" })], []), focus));
    unmount();
    expect(focus).not.toHaveBeenCalled();
  });

  it("reports the status when it changes and focuses threads from deep links", () => {
    let listener: ((l: DeepLink) => void) | null = null;
    const off = vi.fn();
    const bridge: RollDesktop = {
      version: "0.1.0",
      platform: "darwin",
      window: "agents",
      setStatus: vi.fn(),
      notify: vi.fn(),
      onDeepLink: (l) => {
        listener = l;
        return off;
      },
      openAgents: vi.fn(),
    };
    window.rollDesktop = bridge;
    const focus = vi.fn();
    const t = thread({ status: "waiting" });
    const { rerender, unmount } = renderHook(({ data }) => useDesktop(data, focus), { initialProps: { data: dataWith([t], [approval()]) } });
    expect(bridge.setStatus).toHaveBeenCalledTimes(1);
    const status = vi.mocked(bridge.setStatus).mock.calls[0][0];
    expect(status.pending).toHaveLength(1);
    expect(status.pending[0]).toMatchObject({ thread: t.id, kind: "approval" });
    expect(status.machines).toEqual([{ id: M1, online: machine().online }]);

    // A new snapshot with the same content (a stream frame) sends nothing.
    rerender({ data: dataWith([t], [approval()]) });
    expect(bridge.setStatus).toHaveBeenCalledTimes(1);
    rerender({ data: dataWith([{ ...t, status: "running" }], []) });
    expect(bridge.setStatus).toHaveBeenCalledTimes(2);
    expect(vi.mocked(bridge.setStatus).mock.calls[1][0]).toMatchObject({ running: 1, pending: [] });

    listener!({ kind: "thread", thread: "thr_9" });
    listener!({ kind: "agents" });
    expect(focus).toHaveBeenCalledExactlyOnceWith("t:thr_9");
    unmount();
    expect(off).toHaveBeenCalled();
  });

});
