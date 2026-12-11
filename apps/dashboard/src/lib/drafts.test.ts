// @vitest-environment jsdom
import { act, renderHook } from "@testing-library/react";
import { expect, it } from "vitest";
import { useDraft } from "./drafts";

/** A service's variables pasted, then a look at its Logs: back on Variables, the paste is still there. */
it("keeps what was typed through a remount, by its key", () => {
  const first = renderHook(() => useDraft("variables:svc_1:production:pasted", () => ""));
  act(() => first.result.current[1]("DATABASE_URL=postgres://…\nREDIS_URL=redis://…"));
  first.unmount();
  const again = renderHook(() => useDraft("variables:svc_1:production:pasted", () => ""));
  expect(again.result.current[0]).toBe("DATABASE_URL=postgres://…\nREDIS_URL=redis://…");
  // Another environment's draft is its own.
  const staging = renderHook(() => useDraft("variables:svc_1:staging:pasted", () => ""));
  expect(staging.result.current[0]).toBe("");
});
