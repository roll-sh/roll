import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import type { LookTest, Receipt, SecondLook } from "@/lib/code-api";
import { api, resetApi } from "@/test/api";
import { SecondLookNotes } from "./ci-look";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));

beforeEach(() => resetApi());

const test = (over: Partial<LookTest>): LookTest => ({ path: "a.test.ts", check: "test", command: "vitest a.test.ts", checks: "An empty cart costs nothing.", content: "expect(total([])).toBe(0)", state: "found", why: null, output: "exit 86", before: 4, after: 5, right: null, ...over });
const look = (over: Partial<SecondLook>): SecondLook => ({ id: "look_1", what: "new_tests", state: "done", changeset: "cs_1", asked_by: "ada", created_at: 1, finished_at: 2, error: null, result: null, ...over });
const receipt = (over: Partial<Receipt> = {}): Receipt => ({
  repo: "acme/web",
  change: 7,
  id: "chg_1",
  head: "cs_1",
  said: "",
  settled: true,
  checks: [],
  unknown: [],
  unchecked: 0,
  files: [{ path: "src/a.ts", state: "checked", checked_by: ["test"] }],
  files_total: 1,
  audits: { checked: 0, wrong: 0, one_in: 50, since: null },
  risk: { level: "medium", reasons: ["it removes 1 test file"] },
  tests: { edited: ["src/a.test.ts"], removed: ["src/b.test.ts"] },
  second_look: { mode: "ask", looks: [], judged: 0, right: 0, paused: false },
  preview: null,
  ...over,
});

it("says the risk and why, and asks for a second look only for a writer", async () => {
  api.secondLook.mockResolvedValue(look({ state: "running" }));
  const changed = vi.fn();
  const { rerender } = render(<SecondLookNotes receipt={receipt()} writer onChanged={changed} />);
  expect(screen.getByText(/it removes 1 test file/)).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Run the old tests" }));
  expect(api.secondLook).toHaveBeenCalledWith("chg_1", "old_tests");
  expect(changed).toHaveBeenCalled();
  rerender(<SecondLookNotes receipt={receipt()} writer={false} onChanged={changed} />);
  expect(screen.queryByRole("button", { name: "Look for bugs" })).toBeNull();
});

it("shows a finding with the test that proves it, and takes a person's word on it", async () => {
  api.judgeLook.mockResolvedValue(look({}));
  const tests = [test({ path: "z.test.ts", state: "unusable" }), test({ why: "An empty cart now throws." })];
  const r = receipt({ second_look: { mode: "ask", judged: 0, right: 0, paused: false, looks: [look({ result: { said: "A test roll wrote fails after this change.", found: true, tests } })] } });
  render(<SecondLookNotes receipt={r} writer onChanged={() => {}} />);
  expect(screen.getByText("An empty cart now throws.")).toBeTruthy();
  expect(screen.getByRole("link", { name: "#5" }).getAttribute("href")).toBe("/acme/web/ci/5");
  await userEvent.click(screen.getByRole("button", { name: "Wrong" }));
  // Its place among all the tests, not among the findings.
  expect(api.judgeLook).toHaveBeenCalledWith("chg_1", "look_1", 1, false);
});
