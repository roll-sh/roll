import { beforeEach, describe, expect, it, vi } from "vitest";
import { firstHolding, HOLDS, LEAVE, Leaving, QUESTION } from "./leave.ts";

const event = () => ({ preventDefault: vi.fn() });
const settled = () => new Promise((r) => setTimeout(r, 20));

describe("leaving a page that holds something", () => {
  it("stays unless somebody says Leave", () => {
    expect(QUESTION.buttons![LEAVE]).toBe("Leave");
    expect(QUESTION.buttons![QUESTION.defaultId!]).toBe("Stay");
    expect(QUESTION.buttons![QUESTION.cancelId!]).toBe("Stay");
  });

  it("finds the window that holds something, and doesn't wait for one that never answers", async () => {
    const says: Record<string, () => Promise<unknown>> = { clean: async () => false, hung: () => new Promise(() => {}), gone: () => Promise.reject(new Error("gone")), dirty: async () => true };
    const ask = (...names: string[]) => firstHolding(names, (n) => says[n]!(), 20);
    expect(await ask("clean", "hung", "gone", "dirty")).toBe("dirty");
    expect(await ask("clean", "hung", "gone")).toBeNull();
    expect(await ask()).toBeNull();
  });

  it("asks a page the way the browser does, without unloading it", () => {
    const page = new EventTarget();
    const holds = () => new Function("window", `return ${HOLDS}`)(page) as boolean;
    expect(holds()).toBe(false);
    page.addEventListener("beforeunload", (e) => e.preventDefault());
    expect(holds()).toBe(true);
  });
});

describe("quitting", () => {
  let said: "nothing" | "leave" | "stay";
  let did: string[];
  let leaving: Leaving;
  /** What Electron does on `app.quit()` with one window whose page holds its unload while `dirty`. */
  let dirty: boolean;
  const ask = vi.fn(() => false);
  function quit(): void {
    const before = event();
    leaving.beforeQuit(before);
    if (before.preventDefault.mock.calls.length) return;
    if (dirty && !leaving.unload(ask)) return void did.push("window stays");
    dirty = false;
    if (!did.includes("windows closed")) did.push("windows closed");
    const will = event();
    leaving.willQuit(will);
    if (!will.preventDefault.mock.calls.length) did.push("quit");
  }
  beforeEach(() => {
    did = [];
    said = "nothing";
    dirty = false;
    ask.mockReset().mockReturnValue(false);
    leaving = new Leaving({
      mayGo: async () => (did.push("asked"), said),
      stop: async () => void did.push("daemon stopped"),
      quit,
    });
  });

  it("asks before the first window closes and stops the daemon after the last", async () => {
    said = "leave";
    dirty = true;
    quit();
    quit();
    await settled();
    expect(did).toEqual(["asked", "windows closed", "daemon stopped", "quit"]);
    expect(ask).not.toHaveBeenCalled();
    expect(leaving.gone).toBe(true);
  });

  it("leaves everything as it was on Stay, and the next quit works", async () => {
    said = "stay";
    dirty = true;
    quit();
    await settled();
    expect(did).toEqual(["asked"]);
    expect(leaving.going).toBe(false);
    expect(leaving.gone).toBe(false);
    said = "leave";
    quit();
    await settled();
    expect(did.slice(1)).toEqual(["asked", "windows closed", "daemon stopped", "quit"]);
  });

  it("asks for a page that holds on only as it closes, and Stay ends that quit", async () => {
    dirty = true;
    quit();
    await settled();
    expect(did).toEqual(["asked", "window stays"]);
    expect(ask).toHaveBeenCalledOnce();
    expect(leaving.going).toBe(false);
  });

  it("asks nobody when the system ends the app", async () => {
    dirty = true;
    leaving.now();
    await settled();
    expect(did).toEqual(["windows closed", "daemon stopped", "quit"]);
    expect(ask).not.toHaveBeenCalled();
  });

  it("quits with no daemon to wait for, though Electron ignores a quit during a quit", async () => {
    let busy = false;
    const app = {
      quit() {
        if (busy) return;
        busy = true;
        // Electron goes on once what the event's listeners promised has run.
        setTimeout(() => (busy = false));
        quit();
      },
    };
    leaving = new Leaving({ mayGo: async () => said, stop: async () => {}, quit: () => app.quit() });
    app.quit();
    await vi.waitFor(() => expect(did).toEqual(["windows closed", "quit"]), 200);
  });
});
