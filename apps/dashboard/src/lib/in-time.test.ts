import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { forRead, inTime, looks, NoAnswer } from "./in-time";

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

/** A server that answers after `ms`, or never, and hears when its connection is given up. */
const asks = (method: string, ms?: number, lost = vi.fn()) =>
  forRead(method, (signal) => {
    signal?.addEventListener("abort", lost);
    return new Promise<string>((done, fail) => {
      if (ms !== undefined) setTimeout(done, ms, "here");
      signal?.addEventListener("abort", () => fail(signal.reason));
    });
  });

it("gives up a read nobody answers, and its connection", async () => {
  const lost = vi.fn();
  const read = inTime(() => asks("GET", undefined, lost));
  const said = expect(read).rejects.toThrow("It didn't answer in 15 seconds.");
  await vi.advanceTimersByTimeAsync(14_900);
  expect(lost).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(200);
  await said;
  expect(lost).toHaveBeenCalledOnce();
});

it("leaves alone what is answered, what goes on with its answer, a query, and what nobody reads", async () => {
  const lost = vi.fn();
  const all = Promise.all([
    inTime(() => asks("GET", 14_000, lost)),
    inTime(async () => (await asks("GET", 9000, lost)) + (await asks("GET", 9000, lost))),
    inTime(() => asks("POST", 20_000, lost)),
    inTime(() => asks("GET", 40_000, lost), true),
    asks("GET", 50_000, lost),
  ]);
  await vi.advanceTimersByTimeAsync(50_000);
  await expect(all).resolves.toEqual(["here", "herehere", "here", "here", "here"]);
  expect(lost).not.toHaveBeenCalled();
});

it("waits for a change as long as it takes, and looks again when its answer is lost", async () => {
  const lost = vi.fn();
  const slow = asks("POST", 3_600_000, lost);
  await vi.advanceTimersByTimeAsync(3_600_000);
  await expect(slow).resolves.toBe("here");
  expect(lost).not.toHaveBeenCalled();

  const look = vi.fn();
  looks.add(look);
  const cut = () => Promise.reject(new TypeError("Failed to fetch"));
  const gone = forRead("DELETE", cut).catch((e: unknown) => e);
  expect(await gone).toBeInstanceOf(NoAnswer);
  expect(((await gone) as Error).message).toBe("The answer didn't come back. It may have gone through.");
  await vi.advanceTimersByTimeAsync(1);
  expect(look).toHaveBeenCalledOnce();
  looks.delete(look);

  // Nothing went through that only reads, and roll's own no is what it says.
  await expect(forRead("GET", cut)).rejects.toThrow("Failed to fetch");
  await expect(forRead("POST", () => Promise.reject(Object.assign(new Error("its machine is gone"), { status: 502 })))).rejects.toThrow("its machine is gone");
});
