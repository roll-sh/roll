/**
 * Leaving a page that holds something: typed and not saved, a file on its way, an open shell. In a
 * browser the page's `beforeunload` brings up a question; Electron shows none and just stays, so
 * the app asks. Reloading, closing a window and leaving a page ask as they happen. Quitting asks
 * once for all windows, before the first one closes, and the daemon stops after the last.
 */
import type { MessageBoxOptions } from "electron";

/** Its first button, Stay, is Enter's and Escape's too. */
export const QUESTION: MessageBoxOptions = {
  type: "warning",
  message: "Leave without saving?",
  detail: "Something here isn’t saved or finished yet. If you leave, it’s lost.",
  buttons: ["Stay", "Leave"],
  defaultId: 0,
  cancelId: 0,
  noLink: true,
};
export const LEAVE = 1;

/** Run in a page: whether it would hold its unload now (`unfinished` in the dashboard's `lib/whose-tab.ts`). */
export const HOLDS = `!window.dispatchEvent(new Event("beforeunload", { cancelable: true }))`;

/** The first of `windows` whose page says it holds something. One that doesn't answer in time counts as not. */
export async function firstHolding<W>(windows: readonly W[], holds: (w: W) => Promise<unknown>, ms = 1000): Promise<W | null> {
  const late = new Promise<false>((r) => setTimeout(r, ms, false));
  const said = await Promise.all(windows.map((w) => Promise.race([holds(w).catch(() => false), late])));
  return windows[said.indexOf(true)] ?? null;
}

type Event = { preventDefault(): void };

export interface LeavingOptions {
  /** Whether everything open may go: asks, if something is unsaved. */
  mayGo(): Promise<"nothing" | "leave" | "stay">;
  /** Stops what runs behind the windows. */
  stop(): Promise<void>;
  /** `app.quit()`. */
  quit(): void;
}

/** One quit, from `before-quit` to the end. */
export class Leaving {
  /** The windows close for good, the main one too (it goes to the tray otherwise). */
  going = false;
  #agreed = false;
  #asking = false;
  #stop: "no" | "stopping" | "done" = "no";
  readonly #o: LeavingOptions;

  constructor(o: LeavingOptions) {
    this.#o = o;
  }

  /** Every window has closed and the app is ending: no new one opens. */
  get gone(): boolean {
    return this.#stop !== "no";
  }

  /** `before-quit`: nothing closes until everybody agreed. */
  beforeQuit(e: Event): void {
    if (this.going) return;
    e.preventDefault();
    if (this.#asking) return;
    this.#asking = true;
    void this.#o
      .mayGo()
      .then((said) => {
        if (said === "stay" || this.going) return;
        this.#agreed = said === "leave";
        this.going = true;
        this.#quitAgain();
      })
      .finally(() => (this.#asking = false));
  }

  /** `will-prevent-unload`: whether the page goes all the same. */
  unload(ask: () => boolean): boolean {
    if (this.#agreed || ask()) return true;
    this.going = false;
    return false;
  }

  /** `will-quit`: every window has closed. */
  willQuit(e: Event): void {
    if (this.#stop === "done") return;
    e.preventDefault();
    if (this.#stop === "stopping") return;
    this.#stop = "stopping";
    void this.#o.stop().finally(() => {
      this.#stop = "done";
      this.#quitAgain();
    });
  }

  /** Quits after an event held the last quit. Electron ignores one until it's done with that event. */
  #quitAgain(): void {
    setTimeout(() => this.#o.quit());
  }

  /** The system ends the app (a signal, as when Linux shuts down): there's nobody to ask. */
  now(): void {
    this.#agreed = this.going = true;
    this.#o.quit();
  }
}
