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

  it("copies with copyText (never cleared) only what's been looked at and holds no credential", () => {
    // Public material and references. Anything holding a token, a key or a value is copySecret's.
    const reviewed = [
      "cas.tsx: c.certificate",
      "cas.tsx: signed.certificate",
      "env-view.tsx: ref",
      "identities.tsx: snippet.text",
      "ssh-cas.tsx: what === \"key\" ? c.public_key : (c.known_hosts ?? \"\")",
      "transit-keys.tsx: all[all.length - 1]?.pem ?? \"\"",
    ];
    const calls = readdirSync(dir)
      .filter((f) => /\.tsx?$/.test(f) && !/\.test\.tsx?$/.test(f))
      .flatMap((f) => [...readFileSync(join(dir, f), "utf8").matchAll(/\bcopyText\(((?:[^()]|\([^()]*\))*)\)/g)].map((m) => `${f}: ${m[1]}`))
      .sort();
    expect(calls, "a credential goes through copySecret; add plain text here once you've checked it holds none").toEqual(reviewed);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("clears a copied value after 90 seconds, once the page has the focus again, unless something else was copied in it since", async () => {
    vi.useFakeTimers();
    let board = "";
    let focused = true;
    const listeners: Record<string, () => void> = {};
    const on = (k: string, f: () => void) => (listeners[k] = f);
    vi.stubGlobal("navigator", { clipboard: { writeText: async (t: string) => void (board = t) } });
    vi.stubGlobal("window", { addEventListener: on, removeEventListener: () => {} });
    vi.stubGlobal("document", { hasFocus: () => focused, visibilityState: "visible", addEventListener: on, removeEventListener: () => {} });
    await copySecret("fake-value-1");
    expect(board).toBe("fake-value-1");
    await vi.advanceTimersByTimeAsync(CLIPBOARD_MS);
    expect(board).toBe("");

    // Pasted elsewhere: the window loses the focus, and the page can't write until it's back.
    await copySecret("fake-value-2");
    focused = false;
    listeners.blur?.();
    await vi.advanceTimersByTimeAsync(CLIPBOARD_MS);
    expect(board).toBe("fake-value-2");
    focused = true;
    listeners.focus();
    await vi.advanceTimersByTimeAsync(0);
    expect(board, "cleared on the way back").toBe("");

    await copySecret("fake-value-3");
    listeners.copy();
    await vi.advanceTimersByTimeAsync(CLIPBOARD_MS);
    expect(board, "a copy in the page since: left alone").toBe("fake-value-3");
  });
});
