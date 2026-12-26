import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import type { Receipt } from "@/lib/code-api";
import { PreviewNotes, ReceiptNotes } from "./ci-receipt";

const receipt = (over: Partial<Receipt> = {}): Receipt => ({
  repo: "acme/web",
  change: 7,
  id: "chg_1",
  head: "cs_head",
  said: "1 check ran.",
  settled: true,
  checks: [{ name: "test", source: "runner", status: "success", how: "ran", why: null, run: 3, passed: null, ms: 900, files: 12, always_runs: null, audit: false }],
  unknown: [],
  unchecked: 1,
  files: [
    { path: "src/new.ts", state: "unchecked", checked_by: [] },
    { path: "src/a.ts", state: "checked", checked_by: ["test"] },
  ],
  files_total: 2,
  audits: { checked: 0, wrong: 0, one_in: 50, since: null },
  risk: { level: "low", reasons: [] },
  tests: { edited: [], removed: [] },
  second_look: { mode: "ask", looks: [], judged: 0, right: 0, paused: false },
  preview: null,
  ...over,
});

it("names the changed files no check used, and which check used the others", async () => {
  render(<ReceiptNotes receipt={receipt()} />);
  expect(screen.getByText(/1 changed file wasn't checked/)).toBeTruthy();
  expect(screen.getByRole("link", { name: "src/new.ts" }).getAttribute("href")).toBe("/acme/web/blob/cs_head/src/new.ts");
  await userEvent.click(screen.getByRole("button", { name: /Which check used which file/ }));
  expect(screen.getByText("src/a.ts")).toBeTruthy();
});

it("claims nothing about files while a check wasn't followed, or before the checks end", () => {
  const files: Receipt["files"] = [{ path: "src/new.ts", state: "unknown", checked_by: [] }];
  const { rerender, container } = render(<ReceiptNotes receipt={receipt({ unchecked: 0, files, unknown: [{ check: "lint", why: "it ran outside roll" }] })} />);
  expect(screen.getByText(/roll can't say which changed files weren't checked/)).toBeTruthy();
  expect(screen.queryByText(/every code file/)).toBeNull();
  rerender(<ReceiptNotes receipt={receipt({ settled: false })} />);
  expect(container.textContent).toBe("");
});

it("says what its preview showed against main's", () => {
  const preview = { url: null, against: "main", new_errors: 1, errors: [{ service: "web", title: "TypeError: x" }], slower_routes: [{ name: "GET /cart", p50_ms: 900, main_p50_ms: 120 }], replay: { asked: 6, differs: 1, differ: [{ service: "web", method: "GET", path: "/api/items", status: 500, main_status: 200 }] } };
  const { rerender } = render(<PreviewNotes receipt={receipt({ preview })} />);
  expect(screen.getByText(/1 new error, 1 slower route, and 1 different answer in its preview/)).toBeTruthy();
  expect(screen.getByText("GET /cart")).toBeTruthy();
  expect(screen.getByText(/answers 500, was 200/)).toBeTruthy();
  // To somebody who can't write to a public repo: how many, never which.
  rerender(<PreviewNotes receipt={receipt({ preview: { ...preview, errors: [{ service: "web" }], slower_routes: [], replay: { asked: 6, differs: 1, differ: [] } } })} />);
  expect(screen.getByText(/1 new error and 1 different answer in its preview/)).toBeTruthy();
  expect(screen.queryByRole("list")).toBeNull();
  rerender(<PreviewNotes receipt={receipt({ preview: { ...preview, new_errors: 0, errors: [], slower_routes: [], replay: { asked: 6, differs: 0, differ: [] } } })} />);
  expect(screen.getByText(/the same 6 requests: the answers match/)).toBeTruthy();
  expect(screen.getByText(/No new errors and no slower routes/)).toBeTruthy();
});
