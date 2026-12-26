// @vitest-environment jsdom
import { createElement } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { ApiError } from "./roll-api";
import { ahead, forgetKnown, forgetScope, sameEyes, Look, Looking, saving, setKnown, useKnown } from "./known";

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))));
beforeEach(forgetKnown);

it("shows what was heard last at once, and nothing of the person before", async () => {
  const first = renderHook(() => useKnown<string>("/v1/a", { read: async () => "maya's" }));
  await settle();
  expect(first.result.current.value).toBe("maya's");
  first.unmount();

  const answers: ((said: string) => void)[] = [];
  const slow = () => new Promise<string>((r) => answers.push(r));
  const again = renderHook(() => useKnown<string>("/v1/a", { read: slow }));
  expect(again.result.current.value).toBe("maya's");
  // Their role changed while it was asking: the late answer isn't for whoever looks now, and it's asked for again at once.
  void again.result.current.again();
  const same = sameEyes();
  expect(same()).toBe(true);
  act(forgetKnown);
  expect(same()).toBe(false);
  answers[0]("maya's, later");
  await settle();
  expect(again.result.current.value).toBeUndefined();
  expect(answers).toHaveLength(2);
  answers[1]("noa's");
  await settle();
  expect(again.result.current.value).toBe("noa's");
});

it("keeps what's about the person when they look at another organisation, and hears it anew", async () => {
  const read = vi.fn(async () => "maya's");
  const { result } = renderHook(() => [useKnown<string>("/v1/invites", { read, person: true }).value, useKnown<string>("/v1/numbers", { read: async () => "acme's" }).value]);
  await settle();
  expect(result.current).toEqual(["maya's", "acme's"]);
  read.mockClear();
  act(forgetScope);
  expect(result.current).toEqual(["maya's", undefined]);
  await settle();
  expect(read).toHaveBeenCalledTimes(1);
  act(forgetKnown);
  expect(result.current).toEqual([undefined, undefined]);
});

it("drops what it knew when the answer is no, and keeps it when nobody answers", async () => {
  let fail: Error | undefined;
  const { result } = renderHook(() =>
    useKnown<string>("/v1/b", {
      read: async () => {
        if (fail) throw fail;
        return "here";
      },
    }),
  );
  await settle();
  fail = new TypeError("no network");
  await act(() => result.current.again());
  expect(result.current).toMatchObject({ value: "here", error: fail });
  fail = new ApiError("not yours any more", 403);
  await act(() => result.current.again());
  expect(result.current.value).toBeUndefined();
});

it("asks nothing for a page nobody looks at, and asks when it opens", async () => {
  const look = new Look(false);
  const read = vi.fn(async () => "here");
  const { result } = renderHook(() => useKnown<string>("/v1/c", { read }), { wrapper: ({ children }) => createElement(Looking, { value: look }, children) });
  await settle();
  expect(read).not.toHaveBeenCalled();
  look.set(true);
  await settle();
  expect(result.current.value).toBe("here");
});

it("asks ahead for two at a time", async () => {
  const read = vi.fn(() => new Promise(() => {}));
  for (const p of ["1", "2", "3", "4"]) ahead("/v1/ahead/" + p, read);
  expect(read).toHaveBeenCalledTimes(2);
});

it("shows a change until the server knows it, whatever is heard in the meantime", async () => {
  let stored = "small";
  const { result } = renderHook(() => useKnown<string>("/v1/d", { read: async () => stored }));
  await settle();
  let saved = () => {};
  act(() => setKnown<string>("/v1/d", () => "big"));
  const change = saving("/v1/d", () => new Promise<void>((r) => (saved = r)));
  // Asked before it's saved, so it's the old one.
  await act(() => result.current.again());
  expect(result.current.value).toBe("big");
  stored = "big, saved";
  saved();
  await change;
  await act(() => result.current.again());
  expect(result.current.value).toBe("big, saved");
});

it("asks again at once for what a change didn't know all of", async () => {
  const read = vi.fn(async () => ["linear, signed in"]);
  const open = () => renderHook(() => useKnown<string[]>("/v1/servers", { every: 15_000, read }));
  const canvas = open();
  await settle();
  canvas.unmount();
  setKnown<string[]>("/v1/servers", (all) => [...all, "tools"], true);
  read.mockResolvedValue(["linear, signed in", "tools, not signed in"]);
  const page = open();
  expect(page.result.current.value).toEqual(["linear, signed in", "tools"]);
  await settle();
  expect(page.result.current.value).toEqual(["linear, signed in", "tools, not signed in"]);
});
