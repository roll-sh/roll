import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CLIPBOARD_MS, copySecret } from "./clipboard";

const dir = join(__dirname, "../components/secrets");

describe("roll secrets' pages copy only through lib/clipboard", () => {
  it("no component writes to the clipboard itself, so every copied value is cleared", () => {
    const direct = readdirSync(dir)
      .filter((f) => /\.tsx?$/.test(f) && !/\.test\.tsx?$/.test(f))
      .filter((f) => /clipboard\??\.writeText/.test(readFileSync(join(dir, f), "utf8")));
    expect(direct, "use copySecret (a value) or copyText (not a value) from @/lib/clipboard").toEqual([]);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("clears a copied value after 90 seconds, unless something else may have been copied since", async () => {
    vi.useFakeTimers();
    let board = "";
    const listeners: Record<string, () => void> = {};
    const on = (k: string, f: () => void) => (listeners[k] = f);
    vi.stubGlobal("navigator", { clipboard: { writeText: async (t: string) => void (board = t) } });
    vi.stubGlobal("window", { addEventListener: on, removeEventListener: () => {} });
    vi.stubGlobal("document", { hasFocus: () => true, addEventListener: on, removeEventListener: () => {} });
    await copySecret("fake-value-1");
    expect(board).toBe("fake-value-1");
    await vi.advanceTimersByTimeAsync(CLIPBOARD_MS);
    expect(board).toBe("");
    await copySecret("fake-value-2");
    listeners.copy();
    await vi.advanceTimersByTimeAsync(CLIPBOARD_MS);
    expect(board, "a copy in the page since: left alone").toBe("fake-value-2");
  });
});
