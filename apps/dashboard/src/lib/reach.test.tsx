import { act, renderHook } from "@testing-library/react";
import { expect, it } from "vitest";
import { reaching, useUnreachableSince } from "./reach";

it("rolld unreachable is noted on a failed connection and cleared by the next answer", async () => {
  const { result } = renderHook(() => useUnreachableSince());
  expect(result.current).toBeNull();

  await act(() => reaching(Promise.reject(new TypeError("Failed to fetch"))).catch(() => {}));
  expect(result.current).toEqual(expect.any(Number));

  // An answer at all (even an error status) means it's back.
  await act(() => reaching(Promise.resolve(new Response("{}", { status: 500 }))));
  expect(result.current).toBeNull();
});
